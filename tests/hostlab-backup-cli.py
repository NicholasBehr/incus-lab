#!/usr/bin/env python3
"""Operator CLI approvals and verification on the disposable synthetic host."""
import copy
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
    configured = {k: v for k, v in os.environ.items() if not k.startswith('BORG_')}
    repository = 'ssh://borg@10.78.0.3/./repo'
    os.environ.update(BORG_REPO=repository, BORG_PASSCOMMAND='cat /root/borg-passphrase',
                      BORG_RSH='ssh -i /root/borg-backup-key -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/borg-known-hosts',
                      BORG_BASE_DIR='/var/cache/incus-backup/borg')

    def command(*args, **kwargs):
        return run(backup, *args, env=configured, **kwargs)

    def inventory():
        return {a['name']: a['id'] for a in json.loads(run('borg', 'list', '--json'))['archives']}

    def terminal(args, yes, before_confirm=None):
        master, slave = pty.openpty()
        child = subprocess.Popen([str(backup), *args], stdin=slave, stdout=slave,
                                 stderr=slave, env=configured)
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
        assert answered, output
        return code, output.decode(errors='replace')

    # Run alone in the marked VM. A socket directory disappearing does
    # not imply an OpenSSH master has released its authenticated transport.
    def no_ssh_sessions():
        assert not run('ss', '-tnH', 'state', 'established', 'dst', '10.78.0.3:22').strip()

    no_ssh_sessions()
    command('prune', '--plan')
    no_ssh_sessions()
    run(backup, 'prune', '--plan', env=dict(os.environ, BORG_REPO=repository + '-absent'), good=False)
    no_ssh_sessions()
    print('PASS: success and repository failure both close the SSH transport', flush=True)

    before = inventory()
    plan = json.loads(command('run', 'hostlab-app', '--plan'))
    assert [i['name'] for i in plan['instances']] == ['hostlab-app']
    assert plan['project'] == 'prod' and set(plan['pool_resources']) == {'fast', 'bulk'}
    for action in ['run', 'prune']:
        command(action, 'hostlab-app', good=False)
        command(action, 'hostlab-app', '--plan', '--yes', good=False)
        code, output = terminal([action, 'hostlab-app'], False)
        assert code != 0 and 'declined' in output
    assert inventory() == before and not marker.exists()
    for old in ['plan', 'run-service', 'catalog', 'prune-dry-run']:
        command(old, good=False)
    print('PASS: read-only scoped plan, nonterminal refusal, terminal decline and retired command refusal preserve history', flush=True)

    def drift():
        run('incus', '--force-local', 'config', 'set', 'hostlab-app', '--project', 'prod',
            'user.service.revision=synthetic-approval-drift')
    code, output = terminal(['run', 'hostlab-app'], True, drift)
    assert code != 0 and 'changed after approval' in output and inventory() == before
    command('with-lock', '--', 'incus', '--force-local', 'config', 'unset', 'hostlab-app',
            '--project', 'prod', 'user.service.revision')
    assert not marker.exists()
    code, output = terminal(['run', 'hostlab-app'], True)
    assert code == 0 and not marker.exists()
    after = inventory()
    assert all(after.get(name) == identity for name, identity in before.items())
    assert len(after) == len(before) + 1
    assert all('--prod--hostlab-app--' in name for name in after.keys() - before.keys())
    command('run', 'hostlab-stopped', '--yes')
    state = json.loads(run('incus', '--force-local', 'list', 'hostlab-stopped', '--project', 'prod', '--format', 'json'))
    assert state[0]['status'] == 'Stopped'
    print('PASS: run approval drift refused before capture; interactive scoped capture succeeds; unattended stopped guest remains stopped', flush=True)

    points = json.loads(command('history', 'hostlab-app', '--json'))
    assert points and all(p['manifest']['instance'] == 'hostlab-app' for p in points)
    summary = command('history', 'hostlab-app')
    assert 'data not verified' in summary and 'CAPTURED (HOST)' in summary
    assert all(column in summary for column in ('ELAPSED', 'SENT', 'RECEIVED', 'REUSE'))
    assert points[0]['archive'] not in summary
    details = command('history', 'hostlab-app', '--details')
    assert points[0]['archive'] in details and ' UTC' in details
    assert len(json.loads(command('history', 'hostlab-app', '--latest', '--json'))) == 1
    assert 'data verified' in command('history', 'hostlab-app', '--verify')
    with tempfile.TemporaryDirectory(prefix='cli-history-') as directory:
        manifest = copy.deepcopy(points[0]['manifest'])
        manifest.update(instance='cli-malformed-history', recovery_point='backup-guests-cli-malformed')
        for volume in manifest['volumes']:
            volume.update(source='cli-malformed-history-' + volume['mount'].lstrip('/'),
                          snapshot=manifest['recovery_point'])
        archive = 'backup-guests-lab--prod--cli-malformed-history--' + manifest['recovery_point']
        Path(directory, 'manifest.json').write_text(json.dumps(manifest))
        run('borg', 'create', repository + '::' + archive, 'manifest.json', cwd=directory)
        assert 'data not verified' in command('history', 'cli-malformed-history')
        failure = command('history', 'cli-malformed-history', '--verify', good=False)
        assert archive in failure and 'archive missing' in failure
        command('remove', 'cli-malformed-history', '--yes-data-loss')
        manifest.update(project='test', instance='cli--prod--test')
        for volume in manifest['volumes']:
            volume['source'] = manifest['instance'] + '-' + volume['mount'].lstrip('/')
        archive = 'backup-guests-lab--test--cli--prod--test--' + manifest['recovery_point']
        Path(directory, 'manifest.json').write_text(json.dumps(manifest))
        run('borg', 'create', repository + '::' + archive, 'manifest.json', cwd=directory)
        command('history', manifest['instance'], '--json', good=False)
        assert all(p['manifest']['project'] == 'prod' for p in json.loads(command('history', '--json')))
        run(backup, 'with-lock', '--', 'borg', 'delete', repository + '::' + archive)
    print('PASS: history scopes exact names; metadata listing differs from real data/image verification; malformed layout reports its exact recovery point', flush=True)

    before = inventory()
    with tempfile.TemporaryDirectory(prefix='cli-removal-drift-') as directory:
        Path(directory, 'payload').write_text('synthetic removal approval drift')
        def removal_drift():
            run('borg', 'create', repository + '::cli-removal-drift', 'payload', cwd=directory)
        code, output = terminal(['remove', 'hostlab-app'], True, removal_drift)
    assert code != 0 and 'changed after approval' in output and marker.exists()
    record = json.loads(marker.read_text())
    assert record['command'] == ['backup-guests', 'remove', 'hostlab-app']
    assert record['details']['archives'] == before
    assert before.items() <= inventory().items()
    run('flock', '--exclusive', '/var/lib/incus-backup/journals/.lock',
        'borg', 'delete', repository + '::cli-removal-drift')
    assert inventory() == before
    command('resolve-lifecycle', record['id'])
    assert not marker.exists()
    print('PASS: production classification ignores name delimiters; removal records its actual CLI and exact inventory; inspected failure cleanup clears its block', flush=True)

    before = inventory()
    with tempfile.TemporaryDirectory(prefix='cli-prune-') as directory:
        Path(directory, 'payload').write_text('synthetic concurrent writer')
        def prune_drift():
            run('borg', 'create', repository + '::cli-approval-drift', 'payload', cwd=directory)
        code, output = terminal(['prune', 'hostlab-app'], True, prune_drift)
    assert code != 0 and 'changed after approval' in output and not marker.exists()
    assert before.items() <= inventory().items()
    run(backup, 'with-lock', '--', 'borg', 'delete', repository + '::cli-approval-drift')
    other = {name: identity for name, identity in inventory().items() if '--prod--hostlab-app--' not in name}
    code, output = terminal(['prune', 'hostlab-app'], True)
    assert code == 0 and not marker.exists()
    assert {name: identity for name, identity in inventory().items() if '--prod--hostlab-app--' not in name} == other
    run('systemctl', 'start', 'backup-guests-maintain.service')
    assert not marker.exists()
    print('PASS: prune detects approval drift before mutation, scopes exact service history, and succeeds interactively and through scheduled --yes maintenance', flush=True)


if __name__ == '__main__':
    main()
