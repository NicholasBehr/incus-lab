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


def benchmark(baseline, candidate, name, archive):
    # This runs only after main has validated the marked, nested lab.
    veth = run('incus', 'config', 'get', 'borg-server', 'volatile.eth0.host_name', '--project', 'test').strip()
    assert re.fullmatch('veth[a-z0-9]+', veth)
    server = ['incus', 'exec', 'borg-server', '--project', 'test', '--']
    run('modprobe', 'sch_netem')
    run('tc', 'qdisc', 'add', 'dev', veth, 'root', 'netem', 'delay', '40ms')
    try:
        run(*server, 'tc', 'qdisc', 'add', 'dev', 'eth0', 'root', 'netem', 'delay', '40ms')
        try:
            print(run('ping', '-c', '3', '10.78.0.3').splitlines()[-1], flush=True)
            for options in [('--list',), (archive, '--plan')]:
                listing = None
                for binary in (baseline, candidate, candidate, baseline):
                    action = 'recover' if binary == baseline else 'restore'
                    start = time.monotonic()
                    output = run(binary, action, 'prod', name, *options, timeout=180)
                    print('BENCH', action, options[-1], round(time.monotonic() - start, 3), flush=True)
                    assert archive in output, output
                    if options == ('--list',):
                        # Compare records separately from progress messages.
                        records = [line for line in output.splitlines() if ' | ' in line]
                        assert records and (listing is None or records == listing)
                        listing = records
                    else:
                        assert 'local Incus image' in output and 'DATA-LOSS WARNING' in output
        finally:
            run(*server, 'tc', 'qdisc', 'del', 'dev', 'eth0', 'root')
    finally:
        run('tc', 'qdisc', 'del', 'dev', veth, 'root')


def main():
    assert Path('/etc/incus-backup-synthetic-host-lab').is_file()
    assert run('hostname', '-s').strip() == 'backup-guests-lab'
    package, container, vm, probe = map(Path, sys.argv[1:])
    deploy = package / 'bin/.deploy-guest-wrapped'
    wrapper = (package / 'bin/deploy-guest').read_text()
    os.environ['PATH'] = re.search(r"export PATH='([^']+)'", wrapper)[1] + ':' + os.environ['PATH']
    assert deploy.is_file()
    config = Path('/etc/deploy-guest.json')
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
        dropin = Path(f'/run/systemd/system/backup-guests-service@{fixture}.service.d/restore-repository.conf')
        dropin.parent.mkdir(parents=True, exist_ok=True)
        dropin.write_text('[Service]\nEnvironment="BORG_REPO=' + os.environ['BORG_REPO'] + '"\n')
    run('systemctl', 'daemon-reload')
    incus_binary, backup_binary = shutil.which('incus'), shutil.which('backup-guests')
    assert incus_binary and backup_binary
    executable = Path(backup_binary).with_name('.backup-guests-wrapped')
    assert 'backup-guests restore' in run(deploy, 'recover', 'prod', good=False)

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
        program = deploy if args[0] == 'remove' else executable
        child = subprocess.Popen([str(program), *args], stdin=slave, stdout=slave, stderr=slave)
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
                for prompt in [b'Select service: ', b'Select recovery point: ']:
                    if prompt in output and prompt not in sent:
                        os.write(master, b'1\n')
                        sent.add(prompt)
                if b"[y/N]" in output and 'confirmation' not in sent:
                    if before_confirm:
                        before_confirm()
                    os.write(master, b'yes\n' if answer else b'no\n')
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
        run('systemctl', 'start', f'backup-guests-service@{name}.service')
        points = [p for p in json.loads(run(backup_binary, 'history', '--json')) if p['manifest']['instance'] == name and p['manifest']['recovery_metadata']['configuration_revision'] == revision]
        assert len(points) == 1 and points[0]['image_retained']
        assert points[0]['manifest']['schema_version'] == 2
        assert points[0]['manifest']['recovery_metadata']['image_archive'].endswith(image)
        archive = points[0]['archive']
        assert len(incus('image', 'list', '--format', 'json')) > 0
        args = ['restore', 'prod', name, archive]
        if instance_type == 'container' and 'HOSTLAB_RESTORE_BASELINE' in os.environ:
            benchmark(Path(os.environ['HOSTLAB_RESTORE_BASELINE']), Path(backup_binary), name, archive)
        assert 'another service' in run(executable, 'restore', 'prod', 'other-service', archive, '--plan', good=False)
        output = run(executable, *args, '--plan')
        assert 'local Incus image' in output and revision in output
        code, output = terminal(['restore', 'prod', name, '--plan'])
        assert code == 0 and archive in output
        assert 'terminal' in run(executable, *args, good=False)
        code, output = terminal(args, answer=False)
        assert code != 0 and 'declined' in output and not marker.exists()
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
        plan = json.loads(run(backup_binary, 'run', '--plan'))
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
        # Remove the complete service after its final stopped backup, including
        # fenced originals and their retained volumes, then reconstruct it.
        code, output = terminal(['remove', 'prod', name], answer=False)
        assert code != 0 and 'declined' in output and not marker.exists()
        code, output = terminal(['remove', 'prod', name])
        assert code == 0 and not marker.exists(), output
        assert not any(i['name'] == name or i['name'] == retained[0]['name'] for i in query('instances?recursion=1'))
        for pool in ('fast','bulk'):
            assert not any(v['name'].startswith(name+'-') or v['name'].startswith(retained[0]['name']+'-')
                           for v in query(f'storage-pools/{pool}/volumes/custom?recursion=1'))
        assert not any(json.loads(p.read_text()).get('service') == name for p in Path('/var/lib/incus-backup/restores').glob('*.json'))
        print(f'PASS {instance_type}: approved removal cleans canonical and fenced retained resources, preserving Borg recovery', flush=True)
        mutate('image', 'delete', image)
        assert 'new instance' in run(executable, *args, '--plan')
        code, output = terminal(args)
        assert code == 0 and not marker.exists(), output
        assert query(f'instances/{name}')['config']['volatile.base_image'] == image
        print(f'PASS {instance_type}: recreation after instance, volume and local image loss', flush=True)
        if instance_type == 'container' and 'HOSTLAB_RESTORE_BASELINE' in os.environ:
            for binary, action in [(os.environ['HOSTLAB_RESTORE_BASELINE'], 'recover'), (backup_binary, 'restore')]:
                start = time.monotonic()
                run(binary, action, 'prod', name, archive, '--yes-data-loss')
                print('BENCH', action, 'apply', round(time.monotonic() - start, 3), flush=True)
                assert not marker.exists()
                assert query(f'instances/{name}')['config']['user.service.restored-from'] == archive
                guest('test', '-f', '/persist/identity')
        last = (args, name)

    # Inject deletion failure after the final backup/root removal. The durable
    # inventory must support reviewed cleanup without guessing volume ownership.
    shims = work / 'removal-bin'
    shims.mkdir()
    # Preserve the Incus fault shim through the real lifecycle supervisor.
    (shims / 'backup-guests').symlink_to(executable)
    shim = shims / 'incus'
    shim.write_text('#!/bin/sh\ncase " $* " in *" storage volume delete "*) exit 86;; esac\nexec '+incus_binary+' "$@"\n')
    shim.chmod(0o755)
    original_path = os.environ['PATH']
    os.environ['PATH'] = str(shims)+':'+original_path
    code, output = terminal(['remove','prod',last[1]])
    assert code != 0 and marker.exists(), output
    record = json.loads(marker.read_text())
    intent = next(change['change']['before'] for change in record['resource_changes'] if change['change']['resource']=='remove' and change['phase']=='intent')
    approved = json.loads(intent)
    assert approved['name'] == last[1] and approved['project']=='prod'
    assert len(approved['volumes']) == 2
    assert not any(i['name']==last[1] for i in query('instances?recursion=1'))
    assert 'lifecycle' in run(backup_binary,'run',last[1],'--yes',good=False)
    os.environ['PATH'] = original_path
    # Operator reconciliation takes the same filesystem lock; the durable
    # lifecycle block stays present until every approved resource is absent.
    for volume in approved['volumes'].values():
        run('flock','--exclusive','/var/lib/incus-backup/journals/.lock',incus_binary,
            '--force-local','--project','prod','storage','volume','delete',volume['pool'],volume['name'])
    for evidence in approved['evidence']:
        Path(evidence).unlink()
    for pool in ('fast','bulk'):
        assert not any(v['name'].startswith(last[1]+'-') for v in query(f'storage-pools/{pool}/volumes/custom?recursion=1'))
    resolve()
    code, output = terminal(last[0])
    assert code == 0 and not marker.exists(), output
    print('PASS: interrupted removal retains exact inventory and backup; reviewed cleanup and Borg reconstruction leave no removal resources or lifecycle block',flush=True)

    # A failed copy must leave the new guest stopped, retain the old state and
    # block captures through the real durable lifecycle journal. Keep for inspection.
    shims = work / 'bin'
    shims.mkdir()
    cp = shims / 'cp'
    cp.write_text('#!/bin/sh\nexit 86\n')
    cp.chmod(0o755)
    os.environ['PATH'] = f"{shims}:{os.environ['PATH']}"
    code, output = terminal(last[0])
    assert code != 0 and marker.exists() and 'cp failed' in output, output
    assert query(f'instances/{last[1]}')['status'] == 'Stopped'
    originals = [i for i in query('instances?recursion=1')
                 if i['config'].get('user.service.restore-retained') == last[0][-1]]
    assert originals and all(i['status'] == 'Stopped' and
                             not any(d['type'] == 'nic' for d in i['expanded_devices'].values())
                             for i in originals)
    assert 'lifecycle' in run(backup_binary, 'run', '--yes', last[1], good=False)
    print('PASS: failed copy retains stopped destination, fenced original and durable lifecycle block; inspect/discard this synthetic outer VM', flush=True)


if __name__ == '__main__':
    main()
