"""One preloaded Borg interpreter per client. Never open a repo in the parent."""
import os
import select
import socket
import stat
import subprocess
import sys


def submit(path, args):
    # The child gets the caller's actual streams and staging directory. No
    # filenames, credentials or repository responses pass through a daemon.
    with socket.socket(socket.AF_UNIX) as channel:
        channel.connect(path)
        cwd = os.open(".", os.O_DIRECTORY)
        try:
            socket.send_fds(channel, [b"!"], [0, 1, 2, cwd])
        finally:
            os.close(cwd)
        channel.sendall(b"\0".join(map(os.fsencode, args)))
        channel.shutdown(socket.SHUT_WR)
        result = channel.recv(1)
        if len(result) != 1:
            raise SystemExit("Borg worker exited without a result")
        raise SystemExit(result[0])


def execute(channel, listener, scripts):
    import runpy
    from borg.archiver import main

    listener.close()
    marker, fds, _, _ = socket.recv_fds(channel, 1, 4)
    if marker != b"!" or len(fds) != 4:
        raise SystemExit("Invalid Borg worker request")
    with channel.makefile("rb") as source:
        mode, *args = map(os.fsdecode, source.read().split(b"\0"))
    channel.close()
    for target, fd in enumerate(fds[:3]):
        os.dup2(fd, target)
        os.close(fd)
    # Python caches seekability on the original streams. Rebuild them after
    # dup2, especially when a redirected log file is replaced with a pipe.
    sys.stdin = sys.__stdin__ = open(0, "r", closefd=False)
    sys.stdout = sys.__stdout__ = open(1, "w", closefd=False)
    sys.stderr = sys.__stderr__ = open(2, "w", buffering=1, closefd=False)
    os.fchdir(fds[3])
    os.close(fds[3])
    sys.argv = ["borg", *args]
    if mode == "create":
        from borg_manifest import install_writer
        install_writer()
        main()
    elif mode == "native":
        main()
    else:
        runpy.run_path(scripts[mode], run_name="__main__")


def serve(path, read, remove):
    # Import before fork, while single-threaded. Each child alone owns all
    # Borg state including the key, cache, manifest, locks and adapter hooks.
    import borg.archiver  # noqa: F401

    listener = socket.socket(socket.AF_UNIX)
    listener.bind(path)
    listener.listen(1)
    print("ready", flush=True)
    while True:
        readable, _, _ = select.select([0, listener], [], [])
        if 0 in readable:  # Rust dropped the client or exited unexpectedly.
            return
        channel, _ = listener.accept()
        pid = os.fork()
        if pid == 0:
            execute(channel, listener, {"read": read, "remove": remove})
            return
        with channel:
            _, status = os.waitpid(pid, 0)
            code = os.waitstatus_to_exitcode(status)
            try:
                channel.sendall(bytes([code if code >= 0 else 128 - code]))
            except BrokenPipeError:
                return


def close_connections(directory):
    # The directory belongs to this one client. ControlPersist is only a
    # backstop if the worker itself is killed. Never consult user ssh config.
    for entry in os.scandir(directory):
        try:
            if entry.name == "worker" or not stat.S_ISSOCK(entry.stat(follow_symlinks=False).st_mode):
                continue
            result = subprocess.run(
                ["ssh", "-F", "/dev/null", "-S", entry.path, "-O", "exit", "localhost"],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=5)
            if result.returncode and os.path.exists(entry.path):
                print("Could not close SSH master", file=sys.stderr)
        except FileNotFoundError:
            # An idle master may have exited during directory enumeration.
            continue


if __name__ == "__main__":
    if sys.argv[1] == "serve":
        owner = os.getpid()
        directory = os.path.dirname(sys.argv[2])
        try:
            serve(*sys.argv[2:])
        finally:
            # Forked Borg children must leave the master's socket alone.
            if os.getpid() == owner:
                close_connections(directory)
    else:
        submit(sys.argv[1], sys.argv[2:])
