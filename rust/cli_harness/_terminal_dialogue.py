"""A scripted conversation with the native client in a real terminal.

``talk`` starts the command on a pseudoterminal (POSIX) or in a hidden console
of its own (Windows, through ``_windows_pair_console.py``) and plays steps:

* ``{"expect": text, "times": n}``: wait until ``text`` was printed n times (1);
* ``{"send": line}``: type the line and Enter;
* ``{"set": {...}}``: merge into the fixture's state file, as the browser or
  another window would change the bank;
* ``{"called": action}``: wait until the fixture recorded that call;
* ``{"interrupt": true}``: Ctrl-C; ``{"end": true}``: end of input (POSIX).

``readonly`` gives the command its input without the right to write to it.
It returns ``{"exit_code", "screen"}`` once the command has ended.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import time

DEADLINE = 25.0


def merge(path: Path, change: dict) -> None:
    state = json.loads(path.read_text(encoding="utf-8"))
    state.update(change)
    fresh = path.with_suffix(".test")
    fresh.write_text(json.dumps(state), encoding="utf-8")
    for attempt in range(100):
        try:
            os.replace(fresh, path)
            return
        except PermissionError:  # Windows: the fixture has it open to read
            if attempt == 99:
                raise
            time.sleep(0.02)


def play(steps, state: Path, *, screen, send, interrupt, end, alive) -> None:
    """Every step; ``screen()`` is all text so far, with no line breaks."""
    for step in steps:
        limit = time.monotonic() + DEADLINE
        if "set" in step:
            merge(state, step["set"])
        elif "send" in step:
            send(step["send"])
        elif "interrupt" in step:
            interrupt()
        elif "end" in step:
            end()
        else:
            def met():
                if "called" in step:
                    calls = json.loads(state.read_text(encoding="utf-8"))["calls"]
                    return any(call[0] == step["called"] for call in calls)
                return screen().count(step["expect"]) >= step.get("times", 1)
            while not met():
                assert alive(), f"ended before {step}: {screen()}"
                assert time.monotonic() < limit, f"never came: {step}: {screen()}"
                time.sleep(0.02)


def talk(command, env, steps, state: Path, folder: Path, readonly: bool = False) -> dict:
    return (_windows if os.name == "nt" else _posix)(command, env, steps, state, folder, readonly)


def _posix(command, env, steps, state, _folder, readonly):
    import pty
    import signal
    import threading
    master, slave = pty.openpty()
    text = bytearray()

    def drain():
        while True:
            try:
                chunk = os.read(master, 65536)
            except OSError:
                return
            if not chunk:
                return
            text.extend(chunk)

    stdin = os.open(os.ttyname(slave), os.O_RDONLY | os.O_NOCTTY) if readonly else os.dup(slave)
    process = subprocess.Popen(command, stdin=stdin, stdout=slave, stderr=slave, env=env)
    os.close(stdin)
    os.close(slave)
    reader = threading.Thread(target=drain, daemon=True)
    reader.start()

    def screen():
        return text.decode("utf-8", "replace").replace("\r\n", "\n")

    try:
        play(steps, state, screen=lambda: screen().replace("\n", ""),
             send=lambda line: os.write(master, line.encode() + b"\n"),
             interrupt=lambda: process.send_signal(signal.SIGINT),
             end=lambda: os.write(master, b"\x04"),
             alive=lambda: process.poll() is None)
        code = process.wait(timeout=DEADLINE)
        reader.join(timeout=5)
        return {"exit_code": code, "screen": screen()}
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=10)
        os.close(master)


def _windows(command, env, steps, state, folder, readonly):
    script = folder / "dialogue.json"
    script.write_text(json.dumps({"steps": steps, "state": str(state), "readonly": readonly}), encoding="utf-8")
    result = folder / "dialogue-result.json"
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = subprocess.SW_HIDE
    # Keep the test runner and every existing console out of the signal target.
    subprocess.run(
        [sys._base_executable, str(Path(__file__).with_name("_windows_pair_console.py")),
         str(result), str(script), "dialogue", *command],
        env=env, startupinfo=startup, creationflags=subprocess.CREATE_NEW_CONSOLE,
        timeout=DEADLINE * (len(steps) + 1), check=True)
    observation = json.loads(result.read_text(encoding="utf-8"))
    assert "error" not in observation, observation
    return observation
