#!/usr/bin/env python3
"""Synthetic guest state and filesystem semantics probe, run inside test guests."""
import fcntl
import mmap
import os
from pathlib import Path
import sqlite3
import sys
import time

mode = sys.argv[1]
primary = Path('/persist')
secondary = Path('/persist-data')
assert primary.is_mount() and secondary.is_mount()
if mode == 'seed':
    started = time.monotonic()
    database = sqlite3.connect(secondary / 'records.sqlite')
    database.execute('pragma journal_mode=WAL')
    database.execute('create table records (id integer primary key, value text not null)')
    database.executemany('insert into records values (?, ?)', [(i, f'committed-{i}') for i in range(1000)])
    database.commit()
    database.execute('pragma wal_checkpoint(TRUNCATE)')
    database.close()
    payload = primary / 'metadata'
    payload.write_bytes(b'preserved metadata\n')
    os.chmod(payload, 0o640)
    os.chown(payload, 1234, 1234)
    os.setxattr(payload, 'user.backup-test', b'preserved-xattr')
    os.utime(payload, (1700000000, 1700000000))
    os.link(payload, primary / 'metadata-link')
    with open(secondary / 'sparse', 'wb') as handle:
        handle.seek(4 * 1024 * 1024)
        handle.write(b'end')
        handle.flush()
        os.fsync(handle.fileno())
    (primary / 'identity').write_text('synthetic-test-identity\n')
    (primary / 'external-link').symlink_to('/data/excluded-sentinel')
    Path('/data/excluded-sentinel').write_text('EXTERNAL-MUST-NOT-BE-ARCHIVED\n')
    Path('/root/root-excluded-sentinel').write_text('ROOT-MUST-NOT-BE-ARCHIVED\n')
    with open(secondary / 'mapped', 'w+b') as handle:
        handle.truncate(4096)
        with mmap.mmap(handle.fileno(), 4096) as mapped:
            mapped[:8] = b'durable!'
            mapped.flush()
        os.fsync(handle.fileno())
    with open(primary / 'lock', 'w') as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        child = os.fork()
        if child == 0:
            with open(primary / 'lock', 'r') as contender:
                try:
                    fcntl.flock(contender, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    os._exit(0)
                os._exit(1)
        _, status = os.waitpid(child, 0)
        assert os.waitstatus_to_exitcode(status) == 0
    for path in (primary, secondary):
        fd = os.open(path, os.O_DIRECTORY)
        os.fsync(fd)
        os.close(fd)
    print(f'seed, locking, mmap and fsync completed in {time.monotonic() - started:.3f}s')
elif mode == 'verify':
    database = sqlite3.connect(secondary / 'records.sqlite')
    assert database.execute('pragma integrity_check').fetchone() == ('ok',)
    assert database.execute('select count(*) from records').fetchone() == (1000,)
    assert database.execute('select value from records where id=999').fetchone() == ('committed-999',)
    database.close()
    payload = primary / 'metadata'
    assert payload.read_bytes() == b'preserved metadata\n'
    assert payload.stat().st_uid == 1234 and payload.stat().st_gid == 1234
    assert payload.stat().st_mode & 0o777 == 0o640
    assert payload.stat().st_mtime_ns == 1700000000 * 10**9
    assert payload.stat().st_ino == (primary / 'metadata-link').stat().st_ino
    sparse = secondary / 'sparse'
    assert sparse.stat().st_size == 4 * 1024 * 1024 + 3
    assert sparse.stat().st_blocks * 512 < sparse.stat().st_size
    with sparse.open('rb') as handle:
        handle.seek(-3, os.SEEK_END)
        assert handle.read() == b'end'
    assert os.getxattr(payload, 'user.backup-test') == b'preserved-xattr'
    assert (primary / 'identity').read_text() == 'synthetic-test-identity\n'
    assert os.readlink(primary / 'external-link') == '/data/excluded-sentinel'
    assert (secondary / 'mapped').read_bytes()[:8] == b'durable!'
    print('SQLite records, ownership, xattr, identity, symlink and mmap data verified')
else:
    raise SystemExit('expected seed or verify')
