"""Own a native ``serve`` process tree for the sent startup tests.

Moved from ``evals/rust_port`` (``harness.isolated_env``,
``processes.owned_process``, ``sent_http.native_sent``) when that package
was retired, unchanged except that the Windows job bindings it borrowed from
the frozen package's ``codex_doorbell`` are declared here: the same calls
with the same arguments, so a test's process ownership is what it was.
"""
from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import queue
import secrets
import signal
import socket
import subprocess
import threading
import time

# winbase.h; the subprocess module does not export it.
_CREATE_SUSPENDED = 0x00000004


def _windows_bindings():
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateJobObjectW.argtypes = (ctypes.c_void_p, wintypes.LPCWSTR)
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    kernel32.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    kernel32.AssignProcessToJobObject.restype = wintypes.BOOL
    kernel32.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    kernel32.TerminateJobObject.restype = wintypes.BOOL
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    kernel32.CloseHandle.restype = wintypes.BOOL
    ntdll = ctypes.WinDLL("ntdll")
    ntdll.NtResumeProcess.argtypes = (wintypes.HANDLE,)
    ntdll.NtResumeProcess.restype = ctypes.c_long
    return kernel32, ntdll


class _Job:
    """A Windows Job Object holding the child and everything it starts; it
    allows no breakaway. No kill-on-close: ``terminate`` ends the tree."""

    def __init__(self, kernel32, handle):
        self._kernel32 = kernel32
        self._handle = handle

    def terminate(self) -> bool:
        return bool(self._kernel32.TerminateJobObject(self._handle, 1))

    def close(self) -> None:
        self._kernel32.CloseHandle(self._handle)


def _windows_job():
    kernel32, ntdll = _windows_bindings()
    handle = kernel32.CreateJobObjectW(None, None)
    if not handle:
        raise OSError("Windows subprocess job ownership unavailable")
    return (kernel32, ntdll), _Job(kernel32, handle)


def _windows_adopt(bindings, job, process):
    kernel32, ntdll = bindings
    handle = int(process._handle)
    if not kernel32.AssignProcessToJobObject(job._handle, handle):
        # Still suspended: it has not had an opportunity to create descendants.
        raise OSError("Windows subprocess job assignment unavailable")
    if ntdll.NtResumeProcess(handle) < 0:
        raise OSError("Windows owned subprocess resume failed")


def _windows_active(job):
    import ctypes
    from ctypes import wintypes

    # SDK layout and information class 1:
    # https://learn.microsoft.com/windows/win32/api/winnt/ns-winnt-jobobject_basic_accounting_information
    class Accounting(ctypes.Structure):
        _fields_ = [(name, ctypes.c_longlong) for name in (
            "TotalUserTime", "TotalKernelTime", "ThisPeriodTotalUserTime", "ThisPeriodTotalKernelTime")]
        _fields_ += [(name, wintypes.DWORD) for name in (
            "TotalPageFaultCount", "TotalProcesses", "ActiveProcesses", "TotalTerminatedProcesses")]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    query = kernel.QueryInformationJobObject
    query.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD,
                      ctypes.POINTER(wintypes.DWORD))
    query.restype = wintypes.BOOL
    value = Accounting()
    if not query(job._handle, 1, ctypes.byref(value), ctypes.sizeof(value), None):
        raise OSError("Windows owned subprocess accounting unavailable")
    return value.ActiveProcesses


def _posix_active(group):
    import psutil
    for process in psutil.process_iter(["pid", "status"]):
        try:
            if os.getpgid(process.pid) == group and process.status() != psutil.STATUS_ZOMBIE:
                return True
        except (ProcessLookupError, psutil.NoSuchProcess):
            continue
    return False


def _windows_membership_api():
    import ctypes
    from ctypes import wintypes
    kernel32, _ = _windows_bindings()
    signatures = {
        "OpenProcess": ((wintypes.DWORD, wintypes.BOOL, wintypes.DWORD), wintypes.HANDLE),
        "GetProcessId": ((wintypes.HANDLE,), wintypes.DWORD),
        "IsProcessInJob": ((wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL)), wintypes.BOOL),
        "GetExitCodeProcess": ((wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)), wintypes.BOOL),
        "WaitForSingleObject": ((wintypes.HANDLE, wintypes.DWORD), wintypes.DWORD),
    }
    for name, (arguments, result) in signatures.items():
        function = getattr(kernel32, name)
        function.argtypes, function.restype = arguments, result
    return kernel32


def _windows_owned_alive(job, pid):
    import ctypes
    from ctypes import wintypes
    kernel = _windows_membership_api()
    # PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE: query this exact Job
    # and check process signaling without inheriting the temporary handle.
    handle = kernel.OpenProcess(0x1000 | 0x100000, False, pid)
    if not handle:
        return False
    valid = False
    try:
        member, exit_code = wintypes.BOOL(), wintypes.DWORD()
        valid = bool(kernel.GetProcessId(handle) == pid
                     and kernel.IsProcessInJob(handle, job._handle, ctypes.byref(member)) and member.value
                     and kernel.GetExitCodeProcess(handle, ctypes.byref(exit_code)) and exit_code.value == 259
                     and kernel.WaitForSingleObject(handle, 0) == 258)
        # A terminated process can itself return 259; only an unsignaled process
        # handle proves liveness. All native query failures refuse membership.
    finally:
        if not kernel.CloseHandle(handle):
            valid = False
    return valid


def _posix_owned_alive(group, pid):
    import psutil
    try:
        if os.getpgid(pid) != group:
            return False
        os.kill(pid, 0)
        return (psutil.Process(pid).status() not in (psutil.STATUS_ZOMBIE, psutil.STATUS_DEAD)
                and os.getpgid(pid) == group)
    except (OSError, psutil.NoSuchProcess, psutil.AccessDenied):
        return False


@contextmanager
def owned_process(command, *, cwd, env, stdin=subprocess.DEVNULL,
                  stdout=subprocess.PIPE, stderr=subprocess.PIPE):
    """Yield Popen; successful exit proves its owned tree has stopped.

    Windows jobs do not permit breakaway. POSIX ownership covers the new process
    group; candidates deliberately creating another session are unsupported.
    Ownership failures raise instead of falling back to a racy descendant walk.
    """
    process = None
    job = None
    ownership_open = False
    options = {}
    if os.name == "nt":
        bindings, job = _windows_job()
        options["creationflags"] = subprocess.CREATE_NO_WINDOW | _CREATE_SUSPENDED
    elif os.name == "posix":
        options["start_new_session"] = True
    else:
        raise OSError("subprocess tree ownership unsupported on this platform")
    try:
        process = subprocess.Popen(command, cwd=cwd, env=env, stdin=stdin,
                                   stdout=stdout, stderr=stderr, **options)
        process.owned_cleanup = {"process_stopped": False, "subtree_stopped": False}
        if job is not None:
            _windows_adopt(bindings, job, process)
        ownership_open = True

        def owns_runtime_pid(pid):
            # No coercion: booleans, strings and overflowing Windows DWORDs
            # cannot identify a different process through native truncation.
            maximum_pid = 0xFFFFFFFF if job is not None else 0x7FFFFFFF
            if not ownership_open or type(pid) is not int or not 0 < pid <= maximum_pid:
                return False
            try:
                return (_windows_owned_alive(job, pid) if job is not None
                        else _posix_owned_alive(process.pid, pid))
            except (OSError, AttributeError, OverflowError, ValueError):
                return False

        process.owns_runtime_pid = owns_runtime_pid
        yield process
    finally:
        ownership_open = False
        try:
            if process is not None:
                if job is not None:
                    if not job.terminate():
                        raise OSError("Windows owned subprocess termination failed")
                else:
                    try:
                        os.killpg(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                # Also covers a suspended child whose job assignment failed.
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=5)
                deadline = time.monotonic() + 5
                while (_windows_active(job) if job is not None else _posix_active(process.pid)):
                    if time.monotonic() >= deadline:
                        raise OSError("owned subprocess subtree did not stop")
                    time.sleep(0.01)
                process.owned_cleanup.update(process_stopped=True, subtree_stopped=True)
                for stream in (process.stdin, process.stdout, process.stderr):
                    if stream is not None:
                        stream.close()
        finally:
            if process is not None and os.name == "nt" and process.returncode is not None:
                # A retained Popen must not retain the terminated kernel object.
                process._handle.Close()
            if job is not None:
                job.close()


def isolated_env(home: Path) -> dict[str, str]:
    """Allow only process runtime variables; fixture home replaces all settings."""
    home.mkdir(parents=True, exist_ok=True)
    names = ("PATH", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "LANG", "LC_ALL")
    env = {name: os.environ[name] for name in names if name in os.environ}
    env.update({"HOME": str(home), "USERPROFILE": str(home),
                "USERNAME": "fixture", "USER": "fixture", "LOGNAME": "fixture",
                "APPDATA": str(home / "appdata"), "LOCALAPPDATA": str(home / "local"),
                "XDG_CONFIG_HOME": str(home / "config"), "CODEX_HOME": str(home / "codex"),
                "TMP": str(home), "TEMP": str(home), "TMPDIR": str(home),
                "PSEUDOLIFE_MCP_DATA_DIR": str(home / "bank"),
                "PSEUDOLIFE_MCP_CONFIG": str(home / "fixture.yaml"),
                "PSEUDOLIFE_MCP_STORAGE": "files", "CUDA_VISIBLE_DEVICES": "-1",
                "HF_HUB_OFFLINE": "1", "HF_HOME": str(home / "huggingface"),
                "TORCH_HOME": str(home / "torch"), "TORCHINDUCTOR_CACHE_DIR": str(home / "inductor"),
                "PYTHONIOENCODING": "utf-8",
                "OMP_NUM_THREADS": "1", "MKL_NUM_THREADS": "1"})
    return env


def free_port() -> int:
    with socket.socket() as handle:
        handle.bind(("127.0.0.1", 0))
        return handle.getsockname()[1]


@contextmanager
def native_sent(prefix, private, dsn, *, configuration="{}", token=None, tokens=None):
    """Start the candidate's maintainer-testing ``serve`` on a free loopback
    port and yield ``(base_url, process)`` once it printed its own readiness
    (nonce, port and an owned pid); its whole tree is stopped on the way out."""
    private = Path(private)
    private.mkdir(parents=True, exist_ok=True)
    config = private / "config.yaml"
    config.write_text(configuration, encoding="utf-8")
    nonce, port = secrets.token_hex(32), free_port()
    env = isolated_env(private / "home")
    env.update(PSEUDOLIFE_MCP_DATABASE_URL=dsn, PSEUDOLIFE_MCP_CONFIG=str(config),
               PSEUDOLIFE_MCP_HOST="127.0.0.1", PSEUDOLIFE_MCP_PORT=str(port),
               PSEUDOLIFE_BASELINE_NONCE=nonce,
               # `serve` refuses unless asked for the maintainer-testing candidate.
               PSEUDOLIFE_STDIO_SENT_CANDIDATE="1")
    if token is not None:
        env["PSEUDOLIFE_MCP_TOKEN"] = token
    if tokens is not None:
        env["PSEUDOLIFE_MCP_TOKENS"] = tokens
    with owned_process([*prefix, "serve"], cwd=Path.cwd(), env=env,
                       stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                       stderr=subprocess.PIPE) as process:
        lines = queue.Queue()
        threading.Thread(target=lambda: lines.put(process.stdout.readline()), daemon=True).start()
        try:
            ready = json.loads(lines.get(timeout=20))
        except (ValueError, queue.Empty):
            raise RuntimeError("native sent affirmative readiness missing") from None
        if (not isinstance(ready, dict) or ready.get("candidate") != "rust-maintainer-sent"
                or ready.get("ready") is not True or ready.get("nonce") != nonce
                or ready.get("port") != port or not process.owns_runtime_pid(ready.get("pid"))):
            raise RuntimeError("native sent readiness identity mismatch")
        yield f"http://127.0.0.1:{port}", process
    if process.owned_cleanup != {"process_stopped": True, "subtree_stopped": True}:
        raise RuntimeError("native sent process cleanup failed")
