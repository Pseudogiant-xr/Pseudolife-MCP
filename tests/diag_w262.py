"""Throwaway diagnostic plugin (issue #2477): time and sample every child process."""
import json, os, subprocess, sys, threading, time

LOG = os.environ["DIAG_LOG"]
T0 = time.monotonic()
lock = threading.Lock()
quiet = threading.local()
current = ["?"]


def emit(**row):
    with lock, open(LOG, "a", encoding="utf-8") as out:
        out.write(json.dumps({"t": round(time.monotonic() - T0, 2), **row}) + "\n")


def tool(argv, timeout=40):
    quiet.on = True
    try:
        return subprocess.run(argv, capture_output=True, text=True, errors="replace", timeout=timeout).stdout
    except Exception as error:  # diagnostics never fail the test
        return repr(error)
    finally:
        quiet.on = False


def tree(root):
    rows = {}
    for line in tool(["ps", "-axo", "pid=,ppid=,etime=,time=,%cpu=,command="]).splitlines():
        parts = line.split(None, 5)
        if len(parts) == 6:
            rows[int(parts[0])] = (int(parts[1]), line[:260])
    keep, frontier = [root], [root]
    while frontier:
        parent = frontier.pop()
        for pid, (ppid, _) in rows.items():
            if ppid == parent:
                keep.append(pid)
                frontier.append(pid)
    leaves = [p for p in keep if p in rows and not any(rows[q][0] == p for q in keep if q in rows)]
    return [rows[p][1] for p in keep if p in rows], leaves


def watch(proc, test):
    for due in (3, 12, 40):
        while time.monotonic() - proc._diag_start < due:
            if proc.returncode is not None:
                return
            time.sleep(0.1)
        listing, leaves = tree(proc.pid)
        row = {"slow_after": due, "pid": proc.pid, "test": test, "tree": listing}
        if sys.platform == "darwin" and leaves:
            text = tool(["sudo", "-n", "sample", str(leaves[0]), "2", "-mayDie"])
            row["sample"] = text[:9000]
        emit(**row)


original_init = subprocess.Popen.__init__
original_exit = subprocess.Popen._handle_exitstatus


def init(self, args, *rest, **kwargs):
    self._diag_quiet = getattr(quiet, "on", False)
    self._diag_start = time.monotonic()
    self._diag_args = [str(a)[-110:] for a in args][:12] if isinstance(args, (list, tuple)) else str(args)[-110:]
    original_init(self, args, *rest, **kwargs)
    if not self._diag_quiet and "antigravity" in current[0]:
        threading.Thread(target=watch, args=(self, current[0]), daemon=True).start()


def handle(self, sts, *rest, **kwargs):
    original_exit(self, sts, *rest, **kwargs)
    if not getattr(self, "_diag_quiet", True):
        took = time.monotonic() - self._diag_start
        if took > 1 or "antigravity" in current[0]:
            emit(test=current[0], took=round(took, 2), rc=self.returncode, argv=self._diag_args)


subprocess.Popen.__init__ = init
subprocess.Popen._handle_exitstatus = handle


def pytest_runtest_logstart(nodeid, location):
    current[0] = nodeid.rsplit("::", 1)[-1]
