import json
import os
import select
import signal
import subprocess
import sys
import time

CHILD_CODE = r"""
import json, os, signal, sys, time

ckpt = sys.argv[1]
got = []

def on_sigterm(signum, _frame):
    got.append(signum)

signal.signal(signal.SIGTERM, on_sigterm)
print("READY", flush=True)

deadline = time.monotonic() + 20.0
while not got and time.monotonic() < deadline:
    time.sleep(0.05)

if not got:
    sys.exit(2)

payload = json.dumps(
    {"pid": os.getpid(), "signal": "SIGTERM", "checkpoint_ok": True},
    separators=(",", ":"),
)
fd = os.open(ckpt, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
try:
    os.write(fd, payload.encode("utf-8"))
    os.fsync(fd)
finally:
    os.close(fd)

print("HANDLED", flush=True)
sys.exit(0)
"""


def proc_state(pid):
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8") as handle:
            raw = handle.read()
        idx = raw.rfind(")")
        if idx < 0:
            return ""
        rest = raw[idx + 2 :].split()
        return rest[0] if rest else ""
    except OSError:
        return ""


def wait_for_ready(child, timeout_s=5.0):
    deadline = time.monotonic() + timeout_s
    buf = b""
    fd = child.stdout.fileno()
    while time.monotonic() < deadline:
        remaining = max(0.0, deadline - time.monotonic())
        ready, _, _ = select.select([fd], [], [], min(0.1, remaining))
        if ready:
            chunk = os.read(fd, 1024)
            if not chunk:
                break
            buf += chunk
            if b"READY\n" in buf:
                return True
        if child.poll() is not None:
            break
    return b"READY\n" in buf


def main():
    started = time.monotonic()
    ckpt_path = f"/tmp/uc_g2_ckpt_{os.getpid()}_{time.monotonic_ns()}.json"
    child = None
    stopped_state = ""
    stayed_stopped = False
    sigterm_queued_ms = 0
    sigterm_received = False
    checkpoint_written = False
    checkpoint_cleaned = False
    exit_code = -1

    try:
        child = subprocess.Popen(
            [sys.executable, "-u", "-c", CHILD_CODE, ckpt_path],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        child_pid = child.pid
        if wait_for_ready(child, 5.0):
            os.kill(child_pid, signal.SIGSTOP)
            stop_deadline = time.monotonic() + 3.0
            while time.monotonic() < stop_deadline:
                state = proc_state(child_pid)
                if state in ("T", "t"):
                    stopped_state = state
                    break
                time.sleep(0.05)

            if stopped_state in ("T", "t") and not os.path.exists(ckpt_path):
                t0 = time.monotonic()
                os.kill(child_pid, signal.SIGTERM)
                stayed_stopped = True
                for _ in range(20):
                    time.sleep(0.1)
                    if (
                        child.poll() is not None
                        or proc_state(child_pid) not in ("T", "t")
                        or os.path.exists(ckpt_path)
                    ):
                        stayed_stopped = False
                        break
                sigterm_queued_ms = int((time.monotonic() - t0) * 1000)

                os.kill(child_pid, signal.SIGCONT)
                try:
                    exit_code = child.wait(timeout=10.0)
                except subprocess.TimeoutExpired:
                    exit_code = -1
                rest = b""
                if child.stdout is not None:
                    rest = child.stdout.read() or b""
                sigterm_received = b"HANDLED" in rest

                if os.path.exists(ckpt_path):
                    try:
                        with open(ckpt_path, "r", encoding="utf-8") as handle:
                            data = json.load(handle)
                        checkpoint_written = (
                            data.get("pid") == child_pid
                            and data.get("signal") == "SIGTERM"
                            and data.get("checkpoint_ok") is True
                        )
                    except (OSError, ValueError, TypeError):
                        checkpoint_written = False
        else:
            child_pid = child.pid
    except OSError:
        child_pid = child.pid if child is not None else 0
    finally:
        if child is not None and child.poll() is None:
            try:
                os.kill(child.pid, signal.SIGCONT)
            except OSError:
                pass
            try:
                os.kill(child.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                child.wait(timeout=2.0)
            except (OSError, subprocess.TimeoutExpired):
                pass
        if child is not None:
            for stream in (child.stdout, child.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except OSError:
                        pass
        try:
            if os.path.exists(ckpt_path):
                os.remove(ckpt_path)
        except OSError:
            pass
        checkpoint_cleaned = not os.path.exists(ckpt_path)

    elapsed_ms = int((time.monotonic() - started) * 1000)
    print(
        json.dumps(
            {
                "child_pid": child_pid,
                "stopped_state": stopped_state,
                "stayed_stopped_after_sigterm": stayed_stopped,
                "sigterm_queued_ms": sigterm_queued_ms,
                "sigterm_received_after_sigcont": sigterm_received,
                "checkpoint_written": checkpoint_written,
                "checkpoint_cleaned": checkpoint_cleaned,
                "exit_code": exit_code,
                "elapsed_ms": elapsed_ms,
            },
            separators=(",", ":"),
        ),
        flush=True,
    )


main()
