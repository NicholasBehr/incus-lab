#!/usr/bin/env python3
"""Production restore CLI against real, disposable Incus/ZFS/Borg infrastructure.

Run only inside backup-lab after hostlab-setup.sh. Failed resources are retained
for inspection; discard the task-owned outer VM after exporting logs.
"""
import io
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time


def run(*args, good=True, **kwargs):
    result = subprocess.run(list(map(str, args)), text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, **kwargs)
    assert (result.returncode == 0) == good, result.stdout
    return result.stdout


def main():
    assert Path('/etc/incus-backup-synthetic-host-lab').is_file()
    assert run('hostname', '-s').strip() == 'incus-backup-lab'
    package, container, vm, probe = map(Path, sys.argv[1:])
    executable = package / 'bin/.service-deploy-wrapped'
    wrapper = (package / 'bin/service-deploy').read_text()
    os.environ['PATH'] = re.search(r"export PATH='([^']+)'", wrapper)[1] + ':' + os.environ['PATH']
    assert executable.is_file()
    config = Path('/etc/service-deployment.json')
    marker = Path('/var/lib/incus-backup/journals/.lifecycle')
    assert not config.exists() and not marker.exists()
    work = Path(tempfile.mkdtemp(prefix='service-restore-live-', dir='/var/tmp'))
    work.chmod(0o755)
    account = 'restore-fixture'
    home, repo = work / 'home', work / 'repo'
    home.mkdir()
    run('useradd', '--system', '--home-dir', home, account)
    for kind, instance_type in [('restore-container', 'container'), ('restore-vm', 'virtual-machine')]:
        definition = repo / 'guests' / kind / 'deployment.nix'
        definition.parent.mkdir(parents=True)
        definition.write_text('''{
          schema = 1; instance_type = "%s"; profile = "default";
          root_size = "4GiB"; volumes = { persist = { pool = "fast"; size = "512MiB"; }; persist-data = { pool = "fast"; size = "512MiB"; }; };
          nesting = false; cpu = "1"; memory = "512MiB";
          health = [ [ "/bin/sh" "-ec" "test -f /persist/.incus-service-volume && test -f /persist-data/.incus-service-volume && test -s /persist/identity" ] ];
        }''' % instance_type)
    run('git', 'init', repo)
    run('git', '-C', repo, 'add', '.')
    run('git', '-C', repo, '-c', 'commit.gpgsign=false', '-c', 'user.name=Fixture',
        '-c', 'user.email=restore@invalid', 'commit', '-m', 'Synthetic recovery declarations')
    revision = run('git', '-C', repo, 'rev-parse', 'HEAD').strip()
    run('chown', '-R', account, repo, home)
    config.write_text(json.dumps({'repository': 'synthetic/restore', 'checkout': str(repo),
                                  'fetch_user': account}))
    os.environ.update(BORG_REPO=f'ssh://borg@10.78.0.3/./restore-cli-{work.name}',
                      BORG_PASSCOMMAND='cat /root/borg-passphrase',
                      BORG_RSH='ssh -i /root/borg-hostlab-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts',
                      BORG_BASE_DIR='/var/cache/incus-backup/borg')
    # A new format gets a fresh synthetic repository; do not mix historical captures.
    run('borg', 'init', '--encryption=repokey')
    for fixture in ['hostlab-restore-container', 'hostlab-restore-virtual-machine']:
        dropin = Path(f'/run/systemd/system/incus-backup-service@{fixture}.service.d/restore-repository.conf')
        dropin.parent.mkdir(parents=True, exist_ok=True)
        dropin.write_text('[Service]\nEnvironment="BORG_REPO=' + os.environ['BORG_REPO'] + '"\n')
    run('systemctl', 'daemon-reload')
    incus_binary, backup_binary = shutil.which('incus'), shutil.which('incus-backup')
    assert incus_binary and backup_binary

    def incus(*args, **kwargs):
        return run(incus_binary, '--force-local', '--project', 'prod', *args, **kwargs)

    def query(path):
        return json.loads(run(incus_binary, '--force-local', 'query', f'/1.0/{path}{"&" if "?" in path else "?"}project=prod'))

    def locked(*args):
        return run(backup_binary, 'with-lock', '--', *args)

    def mutate(*args):
        return locked(incus_binary, '--force-local', '--project', 'prod', *args)

    def resolve():
        record = json.loads(marker.read_text())
        run(backup_binary, 'resolve-lifecycle', record['id'])

    def terminal(args, answer=True, before_confirm=None):
        master, slave = pty.openpty()
        child = subprocess.Popen([str(executable), *args], stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        output, sent = b'', set()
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
                for prompt in [b'Select service: ', b'Select backup: ']:
                    if prompt in output and prompt not in sent:
                        os.write(master, b'1\n')
                        sent.add(prompt)
                if b"to confirm: " in output and 'confirmation' not in sent:
                    phrase = re.search(rb"Type '([^']+)' to confirm:", output)[1]
                    if before_confirm:
                        before_confirm()
                    os.write(master, phrase + b'\n' if answer else b'cancel\n')
                    sent.add('confirmation')
            if child.poll() is not None and not ready:
                break
        if child.poll() is None:
            child.kill()
        code = child.wait()
        os.close(master)
        text = output.decode(errors='replace')
        print(text, flush=True)
        return code, text

    last = None
    for base, kind, name, instance_type in [
        (container, 'restore-container', 'hostlab-restore-container', 'container'),
        (vm, 'restore-vm', 'hostlab-restore-virtual-machine', 'virtual-machine'),
    ]:
        assert not any(i['name'] == name for i in query('instances?recursion=1'))
        for role, pool in [('persist', 'fast'), ('persist-data', 'bulk')]:
            assert not any(v['name'] == f'{name}-{role}' for v in query(f'storage-pools/{pool}/volumes/custom?recursion=1'))
        image_dir = work / kind
        image_dir.mkdir()
        incus('image', 'export', base, image_dir / 'base')
        # Give the fixture its own immutable image fingerprint and provenance.
        with tarfile.open(image_dir / 'base') as source, tarfile.open(image_dir / 'metadata.tar.xz', 'w:xz') as target:
            for member in source.getmembers():
                content = source.extractfile(member) if member.isfile() else None
                if member.name.lstrip('./') == 'metadata.yaml':
                    data = re.sub(rb'(?m)^expiry_date:.*\n', b'', content.read())
                    member.size, content = len(data), io.BytesIO(data)
                target.addfile(member, content)
            data = f'{revision}\n{kind}\n'.encode()
            member = tarfile.TarInfo('service-source-revision')
            member.size = len(data)
            target.addfile(member, io.BytesIO(data))
        mutate('image', 'import', image_dir / 'metadata.tar.xz', image_dir / 'base.root', '--alias', kind)
        image = query(f'images/aliases/{kind}')['target']
        mutate('image', 'set-property', image, f'user.service.kind={kind}',
               f'user.service.revision={revision}', 'user.service.repository=synthetic/restore')
        init = ['init', image, name, '-c', 'user.service.project=prod', '-c', f'user.service.kind={kind}',
                '-c', f'user.service.revision={revision}', '-c', 'security.guestapi=true',
                '-c', 'limits.cpu=1', '-c', 'limits.memory=512MiB', '-d', 'root,size=4GiB']
        if instance_type == 'virtual-machine':
            init += ['--vm', '-c', 'security.secureboot=false']
        else:
            init += ['-c', 'security.privileged=false', '-c', 'security.idmap.isolated=true']
        mutate(*init)
        for role, pool in [('persist', 'fast'), ('persist-data', 'bulk')]:
            mutate('storage', 'volume', 'create', pool, f'{name}-{role}', '--type', 'filesystem',
                   'zfs.block_mode=false', 'size=512MiB')
            device = ['config', 'device', 'add', name, role, 'disk', f'pool={pool}',
                      f'source={name}-{role}', f'path=/{role}']
            if instance_type == 'virtual-machine':
                device += ['io.bus=virtiofs']
            mutate(*device)
        mutate('start', name)

        def guest(*args):
            return incus('exec', name, '--', *args)

        for _ in range(120):
            try:
                guest('true')
                break
            except AssertionError:
                time.sleep(1)
        guest('sh', '-ec', 'rm -f /etc/resolv.conf; echo nameserver 1.1.1.1 >/etc/resolv.conf; mkdir -p /data; apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 sqlite3 acl')
        incus('file', 'push', probe, f'{name}/root/probe.py')
        guest('python3', '/root/probe.py', 'seed')
        for role in ['persist', 'persist-data']:
            guest('sh', '-ec', f"printf '%s\\n' 'prod:{name}:{role}:{name}-{role}' >/{role}/.incus-service-volume")
        guest('setfacl', '-m', 'u:1235:r', '/persist/metadata')
        original_acl = guest('getfacl', '-np', '/persist/metadata')
        before_map = query(f'instances/{name}')['config'].get('volatile.idmap.current')
        run('systemctl', 'start', f'incus-backup-service@{name}.service')
        points = [p for p in json.loads(run(backup_binary, 'catalog')) if p['manifest']['instance'] == name and p['manifest']['recovery_metadata']['configuration_revision'] == revision]
        assert len(points) == 1 and points[0]['image_retained']
        assert points[0]['manifest']['schema_version'] == 2
        assert points[0]['manifest']['recovery_metadata']['image_archive'].endswith(image)
        archive = points[0]['archive']
        assert len(incus('image', 'list', '--format', 'json')) > 0
        args = ['restore', 'prod', name, archive]
        output = run(executable, *args, '--plan')
        assert 'local Incus image' in output and revision in output
        code, output = terminal(['restore', 'prod', name, '--plan'])
        assert code == 0 and archive in output
        assert 'terminal confirmation' in run(executable, *args, good=False)
        code, output = terminal(args, answer=False)
        assert code != 0 and 'cancelled' in output and not marker.exists()
        # Incompatible schema changes and recent writes must remain in the retained original.
        guest('sqlite3', '/persist-data/records.sqlite', 'ALTER TABLE records RENAME COLUMN value TO migrated_value; DELETE FROM records WHERE id=999;')
        guest('sh', '-ec', 'echo post-backup >/persist/recent-write')
        if instance_type == 'container':
            code, output = terminal(args, before_confirm=lambda: mutate('config', 'set', name, 'limits.cpu=2'))
            assert code != 0 and 'changed after approval' in output
            assert query(f'instances/{name}')['status'] == 'Running'
            assert guest('cat', '/persist/recent-write').strip() == 'post-backup'
            assert marker.exists()
            resolve()
            mutate('config', 'set', name, 'limits.cpu=1')
        # Recover the image from Borg while retaining the current original root/data.
        mutate('image', 'delete', image)
        assert 'off-host image archive' in run(executable, *args, '--plan')
        code, output = terminal(args)
        assert code == 0 and 'Restored ' in output, output
        assert not marker.exists()
        restored = query(f'instances/{name}')
        assert restored['config']['volatile.base_image'] == image
        retained = [i for i in query('instances?recursion=1') if i['config'].get('user.service.restore-retained') == archive]
        assert len(retained) == 1 and retained[0]['status'] == 'Stopped'
        assert all(d['type'] != 'nic' for d in retained[0]['expanded_devices'].values())
        plan = json.loads(run(backup_binary, 'plan'))
        assert retained[0]['name'] in plan['retained_instances']
        assert retained[0]['name'] not in [i['name'] for i in plan['instances']]
        assert not any(i['violations'] for i in plan['instances'])
        if instance_type == 'container':
            assert restored['config']['volatile.idmap.current'] != before_map, 'fresh isolated container must exercise a different host idmap'
        # The restored image intentionally excludes tools installed only in the old root.
        guest('sh', '-ec', 'rm -f /etc/resolv.conf; echo nameserver 1.1.1.1 >/etc/resolv.conf; apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 sqlite3 acl')
        incus('file', 'push', probe, f'{name}/root/probe.py')
        guest('python3', '/root/probe.py', 'verify')
        assert guest('getfacl', '-np', '/persist/metadata') == original_acl
        guest('sh', '-ec', 'test ! -e /persist/recent-write; test ! -e /root/root-excluded-sentinel')
        print(f'PASS {instance_type}: rollback, exact off-host image, ownership/ACLs, SQLite, mmap, sparse files and fenced retained originals', flush=True)
        # Delete only this fresh canonical fixture to exercise discovery/restoration after loss.
        mutate('stop', name, '--timeout', '120')
        mutate('delete', name)
        for role, pool in [('persist', 'fast'), ('persist-data', 'bulk')]:
            mutate('storage', 'volume', 'delete', pool, f'{name}-{role}')
        mutate('image', 'delete', image)
        assert 'new instance' in run(executable, *args, '--plan')
        code, output = terminal(args)
        assert code == 0 and not marker.exists(), output
        assert query(f'instances/{name}')['config']['volatile.base_image'] == image
        print(f'PASS {instance_type}: recreation after instance, volume and local image loss', flush=True)
        last = (args, name)

    # A failed copy must leave the new guest stopped, retain the old state and
    # block captures through the real durable lifecycle journal. Keep for inspection.
    shims = work / 'bin'
    shims.mkdir()
    cp = shims / 'cp'
    cp.write_text('#!/bin/sh\nexit 86\n')
    cp.chmod(0o755)
    os.environ['PATH'] = f"{shims}:{os.environ['PATH']}"
    code, output = terminal(last[0])
    assert code != 0 and marker.exists()
    assert query(f'instances/{last[1]}')['status'] == 'Stopped'
    assert 'lifecycle' in run(backup_binary, 'run-service', last[1], good=False)
    print('PASS: failed copy retains stopped destination, fenced original and durable lifecycle block; inspect/discard this synthetic outer VM', flush=True)


if __name__ == '__main__':
    main()
