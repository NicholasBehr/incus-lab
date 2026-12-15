#!/usr/bin/env python3
"""Append-only history deletion acceptance on the disposable marked host."""
import json
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import time


def run(*args, good=True, **kwargs):
    result = subprocess.run(list(map(str, args)), text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, **kwargs)
    assert (result.returncode == 0) == good, result.stdout
    return result.stdout


def main():
    assert Path('/etc/incus-backup-synthetic-host-lab').is_file()
    assert run('hostname', '-s').strip() == 'backup-guests-lab'
    backup = Path(sys.argv[1])
    marker = Path('/var/lib/incus-backup/journals/.lifecycle')
    assert not marker.exists()
    repository = 'ssh://borg@10.78.0.3/./repo'
    ssh = ' -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts'
    os.environ.update(BORG_REPO=repository, BORG_PASSCOMMAND='cat /root/borg-passphrase',
                      BORG_RSH='ssh -i /root/borg-backup-key' + ssh,
                      BORG_BASE_DIR='/var/cache/incus-backup/borg')
    # CLI removal must select the generated host configuration and append-only
    # credential automatically, not rely on this test process's Borg environment.
    configured = {k: v for k, v in os.environ.items() if not k.startswith('BORG_')}

    def inventory():
        return {a['name']: a['id'] for a in json.loads(run('borg', 'list', '--json'))['archives']}

    def catalog():
        return json.loads(run(backup, 'history', '--json'))

    def segments():
        output = run('incus', '--force-local', 'exec', 'borg-server', '--project', 'test', '--',
                     'sh', '-ec', 'find /home/borg/repo/data -type f -exec sha256sum {} +')
        return {line.split(maxsplit=1)[1]: line.split()[0] for line in output.splitlines()}

    def terminal(service, yes, before_confirm=None):
        master, slave = pty.openpty()
        child = subprocess.Popen([str(backup), 'remove', service],
                                 stdin=slave, stdout=slave, stderr=slave, env=configured)
        os.close(slave)
        output, answered = b'', False
        deadline = time.monotonic() + 300
        while time.monotonic() < deadline:
            ready, _, _ = select.select([master], [], [], 1)
            if ready:
                try:
                    data = os.read(master, 65536)
                except OSError:
                    break
                if not data:
                    break
                output += data
                if b'[y/N]' in output and not answered:
                    if before_confirm:
                        before_confirm()
                    os.write(master, b'yes\n' if yes else b'no\n')
                    answered = True
            if child.poll() is not None and not ready:
                break
        if child.poll() is None:
            child.kill()
        code = child.wait()
        os.close(master)
        print(output.decode(errors='replace'), flush=True)
        return code, output.decode(errors='replace')

    points = catalog()
    vm = 'hostlab-restore-virtual-machine'
    selected = [p for p in points if p['manifest']['instance'] == vm]
    assert selected and not json.loads(run('incus', '--force-local', 'list', vm, '--project', 'prod', '--format', 'json'))
    vm_images = {p['manifest']['recovery_metadata']['image_archive'] for p in selected}
    before = inventory()
    old_segments = segments()
    run(backup, 'remove', 'test', vm, '--yes-data-loss', good=False, env=configured)
    run(backup, 'remove', 'default', vm, '--yes-data-loss', good=False, env=configured)
    run(backup, 'remove', vm, good=False, env=configured)
    code, output = terminal(vm, False)
    assert code != 0 and 'declined' in output and inventory() == before and not marker.exists()
    # Drift during the prompt leaves the existing durable marker and no deletion.
    with tempfile.TemporaryDirectory(prefix='history-removal-') as directory:
        Path(directory, 'payload').write_text('synthetic approval drift')
        def drift():
            run('borg', 'create', repository + '::manual-approval-drift', 'payload', cwd=directory)
        code, output = terminal(vm, True, drift)
    assert code != 0 and 'changed after approval' in output and marker.exists()
    record = json.loads(marker.read_text())
    assert record['details']['service'] == vm and record['details']['archives'] == before
    assert set(before).issubset(inventory())
    assert 'lifecycle' in run(backup, 'prune', '--yes', good=False)
    assert 'lifecycle' in run(backup, 'remove', vm, '--yes-data-loss', good=False, env=configured)
    run('flock', '--exclusive', '/var/lib/incus-backup/journals/.lock',
        'borg', 'delete', repository + '::manual-approval-drift')
    assert inventory() == before
    run(backup, 'resolve-lifecycle', record['id'])
    code, output = terminal(vm, True)
    assert code == 0 and not marker.exists()
    expected = {name: identity for name, identity in before.items()
                if name not in vm_images and name not in {p['archive'] for p in selected}}
    assert inventory() == expected
    assert 'no Borg recovery points' in run(backup, 'remove', vm, '--yes-data-loss', good=False, env=configured)
    print('PASS: removed VM history and exclusive image forgotten with append-only credentials; decline, scope, drift and inspected failure cleanup verified', flush=True)

    # A live service keeps its data and has future captures enabled. Its image
    # remains referenced by hostlab-db and the removed container's history.
    app = 'hostlab-app'
    app_point = next(p for p in catalog() if p['manifest']['instance'] == app)
    checkpoint = app_point['archive'] + '.checkpoint'
    with tempfile.TemporaryDirectory(prefix='history-checkpoint-') as directory:
        Path(directory, 'manifest.json').write_text(json.dumps(app_point['manifest']))
        run('borg', 'create', repository + '::' + checkpoint, 'manifest.json', cwd=directory)
    run(backup, 'remove', app, '--yes-data-loss', good=False, env=configured)
    assert not marker.exists(), 'incomplete metadata must be refused before lifecycle mutation'
    run(backup, 'with-lock', '--', 'borg', 'delete', repository + '::' + checkpoint)
    image = next(p for p in catalog() if p['manifest']['instance'] == app)['manifest']['recovery_metadata']['image_archive']
    status = run('incus', '--force-local', 'list', app, '--project', 'prod', '--format', 'json')
    payload = run('incus', '--force-local', 'exec', app, '--project', 'prod', '--', 'cat', '/persist/marker')
    run(backup, 'remove', app, '--yes-data-loss', env=configured)
    assert image in inventory() and not any(p['manifest']['instance'] == app for p in catalog())
    assert json.loads(status)[0]['status'] == 'Running'
    assert json.loads(run('incus', '--force-local', 'list', app, '--project', 'prod', '--format', 'json'))[0]['status'] == 'Running'
    assert run('incus', '--force-local', 'exec', app, '--project', 'prod', '--', 'cat', '/persist/marker') == payload
    run('systemctl', 'start', 'backup-guests-service@hostlab-app.service')
    assert any(p['manifest']['instance'] == app for p in catalog())
    assert not marker.exists()
    current_segments = segments()
    assert all(current_segments.get(path) == checksum for path, checksum in old_segments.items())
    print('PASS: live guest, data, shared image and other service histories preserved; future capture succeeds; committed append-only segments unchanged', flush=True)
    run(backup, 'compact')
    current_segments = segments()
    assert all(current_segments.get(path) == checksum for path, checksum in old_segments.items())
    os.environ['BORG_RSH'] = 'ssh -i /root/borg-hostlab-key' + ssh
    retained = inventory()
    run(backup, 'compact')
    assert inventory() == retained
    compacted = segments()
    assert any(compacted.get(path) != checksum for path, checksum in old_segments.items())
    run(backup, 'verify')
    assert not marker.exists()
    print('PASS: append-only compaction cannot reclaim committed segments; separate full-access compaction reclaims deleted data and preserves retained history', flush=True)


if __name__ == '__main__':
    main()
