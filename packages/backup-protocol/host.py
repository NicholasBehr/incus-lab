"""Privileged half of an operator-started enrollment. No background service."""
import grp
import hashlib
import os
import pwd
import shlex
import struct
from pathlib import Path
import secrets
import socket
import stat
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).parent))
from protocol import (borg, decode, encode, entrypoint, fields, fresh, hexid, lifetime, match,
                      inventory, known, name, payload, probe, public, receipt, receive,
                      require, run, save, send, ssh, url, validate_request, validate_trust, verify)


def restricted_checks(trust, transport, key, work):
    target = trust["storage"]
    pins = work / "port22"
    pins.write_text(known(trust, 22))
    denied = subprocess.run(ssh(key, pins, 22) + [target, "pwd"], input=b"",
                            capture_output=True, timeout=25)
    require(denied.returncode == 255 and b"Permission denied (" in denied.stderr,
            "expected explicit writer authentication denial on pinned port 22")
    # Require a Borg path denial or an explicit Borg forced-command parser response.
    # Request the existing parent directory, outside the permitted repository.
    # EOF, a failed subsystem, a missing path or a network error cannot pass.
    for kind, command in [
        ("Borg", transport + [target, "borg-1.4 serve"]),
        ("shell", transport + [target, "pwd"]),
        ("SCP", transport + [target, "scp -f ."]),
        ("SFTP", transport + ["-s", target, "sftp"]),
    ]:
        shim = [sys.executable, "-IS", "-c",
                f"import os,sys;os.execvp(sys.argv[1],sys.argv[1:{len(command)+1}])"]
        env = dict(PATH=os.environ["PATH"], HOME=str(work), LANG="C",
                   BORG_RSH=shlex.join(shim + command))
        result = subprocess.run(["borg", "version", f"ssh://{target}:23/./borg"],
                                input=b"", capture_output=True, timeout=35, env=env)
        path_denied = b"Repository path not allowed: /home/borg" in result.stderr.splitlines()
        forced_parser = kind != "Borg" and (b"borg: error: argument <command>: invalid choice:" in result.stderr or result.stderr.startswith(
            b"Got unexpected RPC data format from server:\nusage: borg "))
        require(result.returncode != 0 and (path_denied or forced_parser),
                kind + " isolation unconfirmed")


def bind_server(service):
    directory = Path("/run/backup-enroll")
    directory.mkdir(exist_ok=True, mode=0o700)
    require(directory.lstat().st_uid == 0 and stat.S_ISDIR(directory.lstat().st_mode),
            "unsafe runtime directory")
    uid = pwd.getpwnam("admin").pw_uid
    try:
        gid = grp.getgrnam("backup-session-list").gr_gid
    except KeyError:
        directory.chmod(0o711)  # Existing hosts still support explicit service names.
    else:
        os.chown(directory, 0, gid)
        directory.chmod(0o750)
    address = directory / service
    # The caller owns the exclusive wizard guard for this service.
    address.unlink(missing_ok=True)
    listener = socket.socket(socket.AF_UNIX)
    listener.bind(str(address))
    os.chown(address, uid, 0)
    address.chmod(0o600)
    listener.listen(1)
    listener.settimeout(1800)
    if os.environ.get("BACKUP_CONSOLE"):
        print("BACKUP/1 ready", service, file=sys.stderr, flush=True)
    else:
        print("Ready for the matching backup-admin command on the trusted workstation.", file=sys.stderr, flush=True)
    try:
        connection, _ = listener.accept()
        _, peer, _ = struct.unpack("3i", connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        require(peer == uid, "expected the local admin relay")
        connection.settimeout(1900)
        return connection
    finally:
        listener.close()
        address.unlink(missing_ok=True)


def ensure(path, value):
    if not path.exists():
        with path.open("x") as f:
            f.write(value)
            f.flush()
            os.fsync(f.fileno())
    require(path.read_text() == value, "reserved credential changed")


def check_saved(directory, ctx, writer):
    envelope = decode((directory / "receipt.json").read_bytes())
    body = receipt(envelope, ctx["trust"], ctx["name"])
    req = body["request"]
    require(req["writer"] == writer and req["id"] == ctx["id"]
            and req["operation"] == (directory / "operation").read_text()
            and body["repository"] == (directory / "repository-id").read_text()
            and (ctx["existing"] is None or ctx["existing"] == body["repository"]),
            "receipt disagrees with enrollment")
    return body


def cleanup(call, req, repository, archive):
    _, catalog = inventory(call, url(req), repository)
    if catalog:
        require(catalog == {probe(req): archive}, "unexpected inventory before probe cleanup")
        call("delete", url(req) + "::" + probe(req))
        require(not inventory(call, url(req), repository)[1], "probe cleanup incomplete")


def announce(message):
    if os.environ.get("BACKUP_CONSOLE"):
        print("BACKUP/1 challenge", hashlib.sha256(encode(message)).hexdigest(), file=sys.stderr, flush=True)


def exchange(stream, directory, ctx, req, call, password):
    trust = ctx["trust"]
    signer = trust["signer"]
    announce(req)
    send(stream, req)
    approval = verify(receive(stream), "authorize", signer)
    fields(approval, "request observed")
    require(encode(approval["request"]) == encode(req), "wrong authorization challenge")
    fresh(req)
    observed = approval["observed"]
    target = url(req)
    saved = directory / "repository-id"
    intent = directory / "initializing.json"
    with tempfile.TemporaryDirectory() as temp:
        restricted_checks(trust, ssh(directory / "ssh-key", directory / "known-hosts", 23),
                          directory / "ssh-key", Path(temp))
    if ctx["existing"]:
        require(observed == ctx["existing"], "existing repository changed")
        ensure(saved, ctx["existing"])
    elif not saved.exists():
        if observed is None:
            save(intent, req["operation"])
            call("init", "--encryption=repokey-blake2", target)
        else:
            require(intent.exists() and decode(intent.read_bytes()) == req["operation"],
                    "refusing an existing repository without initialization intent")
        repository, catalog = inventory(call, target, observed)
        require(not catalog, "repository is not empty")
        ensure(saved, repository)
    repository = hexid(saved.read_text())
    require(observed is None or observed == repository, "observed repository changed")
    _, initial = inventory(call, target, repository)
    require(ctx["existing"] or not initial or list(initial) == [probe(req)],
            "unexpected enrollment inventory")
    version = call("version", target)
    require(version.startswith(b"1.4.5 / 1.4."), "expected Borg 1.4 server")
    send(stream, dict(repository=repository, pending=bool(initial and not ctx["existing"])))
    baseline = verify(receive(stream), "baseline", signer)
    fields(baseline, "request repository before recipient")
    recipient = match("age1pq1[a-z0-9]{1952}", baseline["recipient"])
    require(encode(baseline["request"]) == encode(req) and baseline["repository"] == repository
            and type(baseline["before"]) is int, "incorrect transaction baseline")
    fresh(req)
    if ctx["existing"]:
        # The normal runner revalidates the live binding, acquires the journal
        # lock, quiesces the service and performs full lifecycle verification.
        # Do not interrupt an active capture when the approval window expires.
        completed = subprocess.run([os.environ["BACKUP_ENROLL_RUNNER"], "run", req["name"], "--yes"],
                                   stdin=subprocess.DEVNULL, stdout=sys.stderr)
        require(completed.returncode == 0, "adoption backup failed")
        _, current = inventory(call, target, repository)
        prefix = trust["host"] + "--prod--" + req["name"] + "--backup-guests-"
        names = [k for k in current if k.startswith(prefix) and k not in initial]
        require(len(names) == 1, "expected one new normal recovery point")
        archive = names[0]
    else:
        archive = probe(req)
        if not initial:
            call("create", "--stdin-name", "probe", target + "::" + archive, "-",
                 data=payload(req))
        _, current = inventory(call, target, repository)
        require(list(current) == [archive], "unexpected probe inventory")
    fresh(req)
    exported = call("key", "export", target, "-").decode()
    require(exported.startswith("BORG_KEY " + repository + "\n"), "wrong recovery key")
    material = encode(dict(archive=archive, archive_id=current[archive], password=password, key=exported))
    ciphertext = run(["age", "-a", "-r", recipient], data=material)
    send(stream, dict(ciphertext=ciphertext.decode()))
    envelope = receive(stream)
    body = receipt(envelope, trust, req["name"])
    fresh(req)
    require(body["request"] == req and body["recipient"] == recipient and body["repository"] == repository
            and body["archive"] == current[archive] and body["before"] == baseline["before"]
            and body["issued"] <= time.time() + 60, "wrong receipt challenge or evidence")
    # Persist evidence before the only logical deletion. A crash can resume
    # solely from this signed record and the exact matching probe ID.
    save(directory / "receipt.json", envelope)
    if not ctx["existing"]:
        cleanup(call, req, repository, current[archive])
    send(stream, dict(verified=repository))
    return repository


def bootstrap(stream, directory, ctx, writer, key, pins, password, operation):
    trust = ctx["trust"]
    identity = run(["age-keygen"])
    recipient = run(["age-keygen", "-y"], data=identity).decode().strip()
    hello = dict(ctx, writer=writer, operation=operation.read_text(), challenge=secrets.token_hex(32),
                 expires=int(time.time()) + 1800, recipient=recipient)
    if sys.argv[1:2] == ["rotate"]:
        hello["rotation"] = True
    code = hashlib.sha256(encode(hello)).hexdigest()[:16]
    if os.environ.get("BACKUP_CONSOLE"):
        announce(hello)
    else:
        print(f"Compare on your trusted workstation. Recovery code {code}", file=sys.stderr, flush=True)
    send(stream, hello)
    purpose = "writer-rotation" if hello.pop("rotation", False) else "bootstrap"
    approval = verify(receive(stream), purpose, trust["signer"])
    fields(approval, "request recipient ciphertext point point_id")
    req = approval["request"]
    validate_request(req, trust, ctx["name"])
    fresh(req)
    require(approval["recipient"] == hello.pop("recipient") and
            all(req[k] == v for k, v in hello.items()), "wrong recovery challenge")
    transport = ssh(key, pins, 23)
    with tempfile.TemporaryDirectory() as temp:
        restricted_checks(trust, transport, key, Path(temp))
        packet = Path(temp) / "secret.age"
        packet.write_text(approval["ciphertext"])
        secret = hexid(run(["age", "-d", "-i", "-", packet], data=identity).decode())
    def call(*args, **kwargs):
        return borg(directory / "enrollment-cache", transport, secret, *args, **kwargs)
    repo = hexid(ctx["existing"])
    target = url(req)
    _, current = inventory(call, target, repo)
    require(current.get(approval["point"]) == hexid(approval["point_id"]), "recovery point changed")
    ensure(password, secret + "\n")
    ensure(directory / "repository-id", repo)
    archive = probe(req)
    if archive in current:
        # An interrupted run may have committed the operation-specific probe
        # before signing. Verify its bytes before restarting the transaction.
        require(call("extract", "--stdout", target + "::" + archive, "probe") == payload(req),
                "unexpected archive at probe name")
        call("delete", target + "::" + archive)
    call("create", "--stdin-name", "probe", target + "::" + archive, "-", data=payload(req))
    _, current = inventory(call, target, repo)
    require(call("extract", "--stdout", target + "::" + archive, "probe") == payload(req),
            "recovery probe mismatch")
    send(stream, dict(probe=current[archive]))
    envelope = receive(stream)
    body = receipt(envelope, trust, ctx["name"])
    fresh(req)
    require(body["request"] == req and body["recipient"] == recipient and
            body["archive"] == current[archive] and body["issued"] <= time.time() + 60,
            "incorrect recovery evidence")
    save(directory / "receipt.json", envelope)
    return body


def recover(directory, ctx, writer, key, pins, password, operation):
    if (directory / "receipt.json").exists():
        body = check_saved(directory, ctx, writer)
        require(body["request"]["existing"] == ctx["existing"], "wrong recovery repository")
        stream = None
    else:
        with bind_server(ctx["name"]) as sock, sock.makefile("rwb", buffering=0) as stream:
            body = bootstrap(stream, directory, ctx, writer, key, pins, password, operation)
            finish_recovery(directory, key, pins, password, body)
            send(stream, dict(verified=ctx["existing"]))
    if stream is None:
        finish_recovery(directory, key, pins, password, body)
    print(ctx["existing"])


def finish_recovery(directory, key, pins, password, body):
    req = body["request"]
    target = url(req)
    archive = probe(req)
    def call(*args, **kwargs):
        return borg(directory / "enrollment-cache", ssh(key, pins, 23),
                    password.read_text().strip(), *args, **kwargs)
    _, catalog = inventory(call, target, body["repository"])
    if archive in catalog:
        require(catalog[archive] == body["archive"], "recovery probe identity changed")
        call("delete", target + "::" + archive)
        require(archive not in inventory(call, target, body["repository"])[1], "recovery cleanup failed")


def release(directory, ctx, writer):
    path = directory / "last-maintenance.json"
    if not path.exists():
        return None
    body = verify(decode(path.read_bytes()), "maintenance-release", ctx["trust"]["signer"])
    hello = body["challenge"]
    require(hello["service"] == ctx["id"] and hello["trust"] == ctx["trust"]
            and hello["repository"] == ctx["existing"] and hello["writer"] == writer,
            "wrong maintenance receipt")
    hexid(body["evidence"])
    return body


def maintenance(stream, ctx, writer, mode, directory):
    challenge = dict(mode=mode, service=ctx["id"], repository=ctx["existing"],
                     writer=writer, nonce=secrets.token_hex(32), trust=ctx["trust"])
    previous = release(directory, ctx, writer)
    if previous:
        challenge["previous"] = previous["evidence"]
    if os.environ.get("BACKUP_CONSOLE"):
        challenge["expires"] = int(time.time()) + 86400
        announce(challenge)
    else:
        print('Verify maintenance code', hashlib.sha256(encode(challenge)).hexdigest()[:16], file=sys.stderr, flush=True)
    send(stream, challenge)
    envelope = receive(stream)
    body = verify(envelope, "maintenance-release", ctx["trust"]["signer"])
    fields(body, "challenge evidence policy" if "policy" in body else "challenge evidence")
    require(time.time() <= challenge.get("expires", float("inf")), "maintenance session expired")
    require(body["challenge"] == challenge, "wrong maintenance session")
    hexid(body["evidence"])
    save(directory / "last-maintenance.json", envelope)
    send(stream, dict(released=body["evidence"]))


def main():
    ctx = decode(sys.stdin.buffer.read(262145))
    trust = validate_trust(ctx["trust"])
    service = name(ctx["name"])
    directory = Path("/var/lib/incus-backup-credentials") / hexid(ctx["id"], 32)
    generation = ctx.pop("generation", None)
    if generation:
        directory = directory / hexid(generation, 32)
    key = directory / "ssh-key"
    writer = public(" ".join(run(["ssh-keygen", "-y", "-f", key]).decode().split()[:2]))
    pins = directory / "known-hosts"
    password = directory / "passphrase"
    operation = directory / "operation"
    evidence = directory / "receipt.json"
    if sys.argv[1] == "prune-policy":
        check_saved(directory, ctx, writer)
        body = release(directory, ctx, writer)
        require(body and "policy" in body and body["challenge"]["mode"] == "audit",
                "No signed removal review. Run backup-guests maintenance audit.")
        policy = fields(body["policy"], "remove hold expires")
        require(time.time() <= policy["expires"] and not set(policy["remove"]).intersection(policy["hold"]),
                "Expired audit or recovery hold. Renew the signed review.")
        print(encode([hexid(i) for i in policy["remove"]]).decode())
        return
    if sys.argv[1] in ("audit", "revoked", "compact", "deny"):
        check_saved(directory, ctx, writer)
        if sys.argv[1] in ("revoked", "deny"):
            for port in (22, 23):
                pin = directory / ("known-hosts" if port == 23 else "maintenance-port22")
                ensure(pin, known(trust, port))
                result = subprocess.run(ssh(key, pin, port) + [trust["storage"], "pwd"],
                                        input=b"", capture_output=True, timeout=25)
                require(result.returncode == 255 and b"Permission denied (" in result.stderr,
                        "explicit writer authentication denial required on both ports")
        if sys.argv[1] == "deny":
            return
        with bind_server(service) as sock, sock.makefile("rwb", buffering=0) as stream:
            sock.settimeout(86400)
            maintenance(stream, ctx, writer, sys.argv[1], directory)
        return
    if sys.argv[1] == "verify":
        require(pins.read_text() == known(trust, 23), "SSH host pin changed")
        check_saved(directory, ctx, writer)
        return
    require(sys.argv[1] in ("start", "recover", "rotate"), "invalid mode")
    ensure(pins, known(trust, 23))
    ensure(directory / "initialization", trust["storage"])
    if not operation.exists():
        ensure(operation, secrets.token_hex(32))
    if sys.argv[1] in ("recover", "rotate"):
        require(generation is not None, "missing replacement writer generation")
        return recover(directory, ctx, writer, key, pins, password, operation)
    if not password.exists():
        require(ctx["existing"] is None, "missing existing credentials")
        ensure(password, secrets.token_hex(32) + "\n")
    secret = hexid(password.read_text().strip())
    transport = ssh(key, pins, 23)
    def call(*args, **kwargs):
        return borg(directory / "enrollment-cache", transport, secret, *args, **kwargs)
    if evidence.exists():
        body = check_saved(directory, ctx, writer)
        req = body["request"]
        if not ctx["existing"]:
            require(req["existing"] is None and req["revision"] == ctx["revision"]
                    and req["image"] == ctx["image"], "pending deployment changed")
            cleanup(call, req, body["repository"], body["archive"])
        repository = body["repository"]
    else:
        req = dict(ctx, v=1, operation=operation.read_text(), writer=writer,
                   challenge=secrets.token_hex(32), expires=int(time.time()) + lifetime(ctx))
        validate_request(req, trust, service)
        with bind_server(service) as sock, sock.makefile("rwb", buffering=0) as stream:
            repository = exchange(stream, directory, ctx, req, call, secret)
    print(repository)


if __name__ == "__main__":
    entrypoint(main)
