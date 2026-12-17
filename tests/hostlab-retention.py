#!/usr/bin/env python3
"""Real Borg/ZFS retention reconciliation; disposable marked host only."""
import copy
import json
import os
from pathlib import Path
import shutil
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
    package = Path(sys.argv[1])
    references = run('nix-store', '-qR', package).splitlines()
    os.environ['PATH'] = ':'.join([str(Path(p) / 'bin') for p in references
                                  if (Path(p) / 'bin').is_dir()] + [os.environ['PATH']])
    backup = next(Path(p) / 'bin/backup-guests' for p in references
                  if Path(p).name.endswith('-backup-guests-0.1.0'))
    deploy = package / 'bin/deploy-guest'
    marker = Path('/var/lib/incus-backup/journals/.lifecycle')
    assert not marker.exists()
    work = Path(tempfile.mkdtemp(prefix='retention-fixture-', dir='/var/tmp'))
    repo = f'ssh://borg@10.78.0.3/./{work.name}'
    os.environ.update(BORG_REPO='ssh://borg@10.78.0.3/./repo',
                      BORG_PASSCOMMAND='cat /root/borg-passphrase',
                      BORG_RSH='ssh -i /root/borg-hostlab-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts',
                      BORG_BASE_DIR='/var/cache/incus-backup/borg')
    original = json.loads(run(backup, 'history', '--json'))[0]['manifest']
    os.environ['BORG_REPO'] = repo
    run('borg', 'init', '--encryption=repokey')
    # Pruning uses the same append-only SSH authorization as scheduled maintenance.
    os.environ['BORG_RSH'] = os.environ['BORG_RSH'].replace('borg-hostlab-key', 'borg-backup-key')

    def locked(*args, **kwargs):
        return run(backup, 'with-lock', '--', *args, **kwargs)

    def incus(*args, project='prod'):
        return locked('incus', '--force-local', '--project', project, *args)

    def query(path, project='prod'):
        return json.loads(run('incus', '--force-local', 'query', f'/1.0/{path}?project={project}&recursion=1'))

    name = 'prune-fixture'
    roles = [('persist', 'fast'), ('persist-data', 'bulk')]
    for role, pool in roles:
        assert not any(v['name'].startswith(name + '-') for v in query(f'storage-pools/{pool}/volumes/custom'))
        incus('storage', 'volume', 'create', pool, f'{name}-{role}', 'size=64MiB')
    layout = {role: {'pool': pool, 'size': '64MiB'} for role, pool in roles}
    for index in range(1, 5):
        point = f'pre-upgrade-{index}'
        backup_point = f'backup-guests-retention-{index}'
        record = {'schema': 1, 'point': point, 'project': 'prod', 'instance': name,
                  'source': {'uuid': 'synthetic-retention-uuid', 'generation': 'synthetic-generation',
                             'image': original['recovery_metadata']['root_image'], 'revision': 'a' * 40},
                  'volumes': layout, 'backup': backup_point}
        if index < 4:
            manifest = copy.deepcopy(original)
            manifest.update(instance=name, recovery_point=backup_point)
            for volume in manifest['volumes']:
                role = volume['mount'].lstrip('/')
                volume.update(source=f'{name}-{role}', pool=layout[role]['pool'], snapshot=backup_point)
            (work / 'manifest.json').write_text(json.dumps(manifest))
            archive = f'backup-guests-lab--prod--{name}--{backup_point}'
            locked('borg', 'create', '--timestamp', f'2020-01-01T00:00:0{index}',
                   f'{repo}::{archive}', 'manifest.json', cwd=work)
        for role, pool in roles:
            volume = f'{name}-{role}'
            incus('storage', 'volume', 'snapshot', 'create', '--no-expiry', pool, volume, point)
            path = f'/1.0/storage-pools/{pool}/volumes/custom/{volume}/snapshots/{point}?project=prod'
            current = json.loads(run('incus', '--force-local', 'query', path))
            locked('incus', '--force-local', 'query', '--request', 'PUT', '--wait', path,
                   '--data', json.dumps({'description': json.dumps(record), 'config': current['config'],
                                         'expires_at': '0001-01-01T00:00:00Z'}))
    # Copy history onto an unattached retained volume; capture never includes it.
    retained = f'{name}-persist-data-retained-history'
    incus('storage', 'volume', 'copy', f'bulk/{name}-persist-data', f'bulk/{retained}')
    borg_retained = f'{name}-r123-persist-data'
    incus('storage', 'volume', 'copy', f'bulk/{name}-persist-data', f'bulk/{borg_retained}')
    clone = f'{name}-persist-retained-clone'
    incus('storage', 'volume', 'copy', f'fast/{name}-persist/pre-upgrade-2', f'fast/{clone}')
    origin = run('zfs', 'get', '-H', '-o', 'value', 'origin', f'fast/custom/prod_{clone}').strip()
    assert origin.endswith('@snapshot-pre-upgrade-2'), origin
    held = f'fast/custom/prod_{name}-persist@snapshot-pre-upgrade-4'
    locked('zfs', 'hold', 'fixture-review', held)
    incus('storage', 'volume', 'snapshot', 'create', 'fast', f'{name}-persist', 'manual-review')
    incus('storage', 'volume', 'create', 'fast', f'{name}-persist', 'size=64MiB', project='test')
    incus('storage', 'volume', 'snapshot', 'create', 'fast', f'{name}-persist', 'manual-test', project='test')

    def snapshots(pool, volume):
        return {s['name'].rsplit('/', 1)[-1] for s in query(f'storage-pools/{pool}/volumes/custom/{volume}/snapshots')}

    before = snapshots('bulk', f'{name}-persist-data')
    listing = run(deploy, 'recover', 'prod', name, '--list')
    assert 'local snapshots; incomplete or detached' in listing and 'Borg' in listing
    assert listing.count('pre-upgrade-2 |') == 1, listing
    preview = run(backup, 'prune', '--plan')
    assert 'would prune local snapshot' in preview and 'ZFS dependencies' in preview
    assert 'pre-upgrade-2' in preview and snapshots('bulk', f'{name}-persist-data') == before
    assert len(json.loads(run('borg', 'list', '--json'))['archives']) == 3
    output = run(backup, 'prune', '--yes')
    assert 'pruned local snapshot' in output and not marker.exists()
    assert snapshots('bulk', f'{name}-persist-data') == {'pre-upgrade-1', 'pre-upgrade-3'}
    assert snapshots('bulk', retained) == {'pre-upgrade-1', 'pre-upgrade-3'}
    assert snapshots('bulk', borg_retained) == {'pre-upgrade-1', 'pre-upgrade-3'}
    assert snapshots('fast', f'{name}-persist') == {'pre-upgrade-1', 'pre-upgrade-2', 'pre-upgrade-3', 'pre-upgrade-4', 'manual-review'}
    assert len(json.loads(run('borg', 'list', '--json'))['archives']) == 2
    print('PASS: native Borg preview/commit removes expired snapshots from both roles and detached copies; holds, clones, manual and test snapshots survive', flush=True)

    # A deletion failure preserves the existing durable operation marker.
    locked('zfs', 'release', 'fixture-review', held)
    incus('storage', 'volume', 'delete', 'fast', clone)
    previous_path = os.environ['PATH']
    endpoint = work / 'api'
    with subprocess.Popen([sys.executable, Path(__file__).with_name('incus-fixture.py'),
                           endpoint, 'delete']) as fixture:
        try:
            for _ in range(100):
                if endpoint.is_socket():
                    break
                time.sleep(0.05)
            assert endpoint.is_socket()
            failure = run('unshare', '--mount', '--propagation', 'private', 'sh', '-ec',
                          'mount --bind "$1" /var/lib/incus/unix.socket; exec "$2" prune --yes',
                          'sh', endpoint, backup, good=False)
            assert marker.exists() and 'resolve-lifecycle' in failure
            assert 'resolve-lifecycle' in run(backup, 'prune', '--yes', good=False)
        finally:
            fixture.terminate()
    run(backup, 'resolve-lifecycle', json.loads(marker.read_text())['id'])
    # Exercise the scheduled runner with the same native tools and Incus
    # dependencies declared by the module, using this synthetic repository.
    dropin = Path('/run/systemd/system/backup-guests-maintain.service.d/retention-fixture.conf')
    assert not dropin.exists()
    dropin.parent.mkdir(parents=True, exist_ok=True)
    dropin.write_text('[Unit]\nRequires=incus.service\nAfter=incus.service\nRequiresMountsFor=/var/lib/incus\n'
                      '[Service]\nExecStart=\nExecStart=' + str(backup) + ' prune --yes\n'
                      'Environment="BORG_REPO=' + repo + '"\n'
                      'Environment="PATH=' + previous_path + '"\n')
    run('systemctl', 'daemon-reload')
    run('systemctl', 'start', 'backup-guests-maintain.service')
    assert run('systemctl', 'show', 'backup-guests-maintain.service', '-p', 'Result', '--value').strip() == 'success'
    dropin.unlink()
    if not any(dropin.parent.iterdir()):
        dropin.parent.rmdir()
    run('systemctl', 'daemon-reload')
    assert snapshots('fast', f'{name}-persist') == {'pre-upgrade-1', 'pre-upgrade-3', 'manual-review'}
    assert not marker.exists()
    print('PASS: failed prune blocks maintenance; inspected reconciliation and scheduled retry complete cleanup without force', flush=True)
    for pool, volume in [('bulk', retained), ('bulk', borg_retained), *[(pool, f'{name}-{role}') for role, pool in roles]]:
        incus('storage', 'volume', 'delete', pool, volume)
    incus('storage', 'volume', 'delete', 'fast', f'{name}-persist', project='test')
    for project in ['prod', 'test']:
        for pool in ['fast', 'bulk']:
            assert not any(v['name'].startswith(name + '-') for v in query(f'storage-pools/{pool}/volumes/custom', project))
    # Historical retention must not depend on any live guest or local volume.
    archives = json.loads(run('borg', 'list', '--json'))['archives']
    retained_names = {archive['name'] for archive in archives}
    assert len(retained_names) == 2
    run(backup, 'prune', '--yes')
    assert {archive['name'] for archive in json.loads(run('borg', 'list', '--json'))['archives']} == retained_names
    assert not marker.exists()
    print('PASS: removed service retains its policy-selected Borg history with no remaining local resources', flush=True)
    shutil.rmtree(work)
    print('PASS: fixture volumes, snapshots, clone, holds, temporary files and lifecycle marker removed; synthetic Borg repository remains only inside disposable lab', flush=True)


if __name__ == '__main__':
    main()
