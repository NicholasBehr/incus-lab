"""Sample Borg protocol counters. Never put paths or credentials in job telemetry."""
import json
import os
import re
import secrets
import sys
import threading
import time


SERVICE = os.environ.get("INCUS_BACKUP_SERVICE", "")
if not re.fullmatch(r"[a-zA-Z0-9_.-]{1,64}", SERVICE):
    SERVICE = ""
PREFIX = SERVICE + "  " if SERVICE else ""


def open_job():
    match = re.fullmatch(r"/run/backup-jobs/([a-f0-9]{16})", os.getenv("BACKUP_PROGRESS_DIR", ""))
    if not match or not SERVICE:
        return None
    fd = None
    try:
        for name in ("/run/backup-jobs", match[1]):
            child = os.open(name, os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            if fd is not None:
                os.close(fd)
            fd = child
            info = os.fstat(fd)
            if info.st_uid != 0 or info.st_mode & 0o022:
                raise PermissionError
        return fd
    except OSError:
        if fd is not None:
            os.close(fd)
        return None


def amount(value):
    if value < 1000:
        return f"{value} B"
    if value < 100_000:
        return f"{value / 1000:.1f} kB"
    return f"{value / 1e6:,.1f} MB"


class Progress:
    """Each phase has its own cumulative record, even in a long-lived reader."""
    def __init__(self, repository, phase, *, label=None, source=None, quiet=False,
                 counters=False, transfer=False):
        self.repository = repository
        self.phase = phase
        self.label = label or phase
        self.source = source
        self.incremental = self.stats = None
        self.work = (0, 0, "", time.monotonic())
        self.previous_work = None
        self.quiet = quiet
        self.counters = counters
        self.transfer = transfer
        self.interval = 15 if sys.stderr.isatty() else 60
        self.stop = threading.Event()
        self.lock = threading.Lock()
        self.job = open_job()
        self.name = f"borg-{os.getpid()}-{secrets.token_hex(6)}.json"
        self.started = self.last = self.last_print = time.monotonic()
        self.initial = self.previous = self.traffic()
        self.moved = self.started

    def set_work(self, done, total, unit):
        # Repository scan and archive scan have different units and rates.
        started = self.work[3] if self.work[2] == unit else time.monotonic()
        self.work = (done, total, unit, started)

    def traffic(self):
        return getattr(self.repository, "tx_bytes", 0), getattr(self.repository, "rx_bytes", 0)

    def publish(self, record):
        temp = self.name + ".tmp"
        try:
            fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=self.job)
            with os.fdopen(fd, "w") as output:
                json.dump(record, output)
            os.replace(temp, self.name, src_dir_fd=self.job, dst_dir_fd=self.job)
        except OSError:
            # Lost telemetry must not abort an archive commit or recovery.
            os.close(self.job)
            self.job = None
            print("backup: live transfer display unavailable", file=sys.stderr)

    def report(self, *, final=False, heartbeat=False):
        with self.lock:
            now = time.monotonic()
            elapsed = now - self.started
            tx, rx = self.traffic()
            sent, received = tx - self.initial[0], rx - self.initial[1]
            start, baseline = (self.started, self.initial) if final else (self.last, self.previous)
            duration = max(now - start, 0.001)
            up = int((tx - baseline[0]) / duration)
            down = int((rx - baseline[1]) / duration)
            done, total, unit, started = self.work
            work = (done, unit, getattr(self.stats, "osize", 0),
                    getattr(self.source, "read", 0), getattr(self.source, "reused", 0),
                    getattr(self.incremental, "reused", 0))
            if self.previous != (tx, rx) or self.previous_work != work:
                self.moved = now
            self.previous_work = work
            self.previous, self.last = (tx, rx), now
            if self.job is not None:
                self.publish(dict(
                    service=SERVICE, phase=self.phase, finished=final,
                    elapsed_ms=int(elapsed * 1000), updated_ms=time.time_ns() // 1_000_000,
                    uploaded=sent, downloaded=received, upload_bps=up, download_bps=down,
                    idle_ms=int((now - self.moved) * 1000),
                    processed=getattr(self.stats, "osize", 0),
                    hashed=getattr(self.source, "read", 0), reused=getattr(self.source, "reused", 0),
                    remote_read=getattr(self.incremental, "read", 0),
                    remote_reused=getattr(self.incremental, "reused", 0),
                    hash_ms=getattr(self.source, "hash_ns", 0) // 1_000_000,
                    work_ms=max(0, int((now - started) * 1000)),
                    done=done, total=total, unit=unit))
            if heartbeat and now - self.last_print < self.interval:
                return
            if self.quiet and elapsed < self.interval:
                return
            self.last_print = now
            line = f"backup: {PREFIX}{self.label}  {elapsed:.0f}s elapsed"
            if self.source:
                line += f"  {self.source.read / 1e6:,.1f} MB hashed  {self.source.reused / 1e6:,.1f} MB reused"
            if self.counters and hasattr(self.repository, "rx_bytes"):
                print(f"rx {received}", flush=True)
            if self.transfer and (not hasattr(self.repository, "rx_bytes") or not (heartbeat or final)):
                return
            if hasattr(self.repository, "rx_bytes") and (elapsed >= 0.01 or final):
                if self.transfer:
                    if self.phase.startswith("upload"):
                        line += f"  {amount(sent)} sent  {amount(up)}/s"
                    else:
                        line += f"  {amount(received)} received  {amount(down)}/s"
                else:
                    line += f"  {received / 1e6:,.1f} MB received  {down / 1e6:.1f} MB/s"
                if final:
                    line += " average"
            # For create and disk extraction Rust routes stdout to its stderr
            # and captures Borg's own diagnostics separately for error handling.
            print(line, file=sys.stdout if self.transfer else sys.stderr, flush=True)

    def heartbeat(self):
        while not self.stop.wait(1 if self.job is not None else self.interval):
            self.report(heartbeat=True)

    def __enter__(self):
        self.report()
        self.thread = threading.Thread(target=self.heartbeat, daemon=True)
        self.thread.start()
        return self

    def __exit__(self, exc_type, exc, tb):
        self.stop.set()
        self.thread.join()
        try:
            self.report(final=True)
        finally:
            if self.job is not None:
                os.close(self.job)
