"""Linux subreaper for one Borg command or one persistent Borg worker."""
import os
import select
import signal
import subprocess
import sys
import time


def stop_tree(leader):
    # Children cannot have their PIDs recycled until we reap them. Once the
    # group leader exits, its surviving descendants (including a background
    # SSH control master) are adopted by this subreaper.
    deadline = time.monotonic() + 5
    if leader.poll() is None:
        try:
            os.killpg(leader.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    while leader.poll() is None:
        if time.monotonic() >= deadline:
            leader.kill()
            leader.wait()
            break
        time.sleep(0.05)
    notified = set()
    while True:
        try:
            if os.waitpid(-1, os.WNOHANG)[0]:
                continue
        except ChildProcessError:
            return
        # Signal only our own unreaped children. Repeat after adoption of
        # deeper descendants. Never target a possibly recycled process group.
        with open(f"/proc/self/task/{os.getpid()}/children") as children:
            pids = children.read().split()
        sig = signal.SIGKILL if time.monotonic() >= deadline else signal.SIGTERM
        for pid in pids:
            if (pid, sig) in notified:
                continue
            notified.add((pid, sig))
            try:
                os.kill(int(pid), sig)
            except ProcessLookupError:
                pass
        time.sleep(0.05)


def supervise():
    parent = int(sys.argv[1])
    if os.getppid() != parent:
        return 1
    owner = os.pidfd_open(parent)
    if os.getppid() != parent:
        return 1
    interrupted = False

    def cancel(*_):
        nonlocal interrupted
        interrupted = True

    for sig in (signal.SIGINT, signal.SIGHUP, signal.SIGTERM):
        signal.signal(sig, cancel)
    if interrupted:
        return 1
    # close_fds keeps the journal lock in this supervisor only. Do not pass
    # it to Borg, credential commands or SSH.
    child = subprocess.Popen(sys.argv[2:], process_group=0, close_fds=True)
    try:
        # The supervisor must not keep a pipe alive after the command exits.
        os.close(0)
        os.close(1)
        job = os.pidfd_open(child.pid)
        while not interrupted:
            readable, _, _ = select.select([owner, job], [], [], 0.25)
            if owner in readable:
                break
            if job in readable:
                code = child.wait()
                return code if code >= 0 else 128 - code
        return 1
    finally:
        stop_tree(child)


if __name__ == "__main__":
    sys.exit(supervise())
