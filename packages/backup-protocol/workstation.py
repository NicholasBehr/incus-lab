"""Independent SSH, repository, recovery and 1Password verification."""
import configparser
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import fcntl
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).parent))
from protocol import (Refused, basename, borg, decode, encode, entrypoint, fields, fresh,
                      hexid, inventory, known, match, name, payload, probe, public,
                      receipt, receive, require, run, save, send, signed, ssh, url, validate_request,
                      validate_trust)


def profile(path):
    data = fields(decode(path.read_bytes()),
                  "trust hostAddress storageKey maintenanceItem")
    trust = validate_trust(data["trust"])
    match("[a-z0-9]{26}", data["maintenanceItem"])
    match("[A-Za-z0-9][A-Za-z0-9.-]*", data["hostAddress"])
    # Only public values in a profile. An operation cannot open a private
    # key file or fall back to other identities from ~/.ssh.
    require(public(data["storageKey"]) != trust["signer"],
            "wrong or reused administrative identities")
    data["signingKey"] = trust["signer"]
    return data


def select_keys(cfg, work):
    require(sys.stdin.isatty() and sys.stdout.isatty(), "private interactive terminal required")
    require(not any(os.environ.get(k) for k in ("OP_SERVICE_ACCOUNT_TOKEN", "OP_CONNECT_TOKEN")),
            "use an interactive vault session for enrollment")
    require(os.environ.get("SSH_AUTH_SOCK"), "supply a dedicated SSH agent for this session")
    # Request only the public field. The vault must never replace a local trust pin.
    reference = f"op://{cfg['trust']['vault']}/{cfg['maintenanceItem']}/public key"
    try:
        value = run(["op", "read", reference]).decode().strip()
        require(len(value.splitlines()) == 1, "invalid SSH public key")
        stored = public(" ".join(value.split()[:2]))
    except (Refused, UnicodeError):
        raise Refused("Cannot read the pinned 1Password SSH item's public key. Check the vault, item and desktop approval.") from None
    require(stored == cfg["storageKey"], "Storage key mismatch between 1Password and the trusted profile. Stop and check the key rotation.")
    print(f"Storage     {cfg['trust']['storage']}  (1Password public key matches profile)")
    for key in ("storageKey", "signingKey"):
        file = work / (key + ".pub")
        file.write_text(cfg[key] + "\n")
        try:
            run(["ssh-add", "-T", file])
        except Refused:
            label = "storage administrator" if key == "storageKey" else "receipt signer"
            raise Refused(f"SSH agent could not sign with the {label} key. Check SSH_AUTH_SOCK, enable the selected vault in the 1Password SSH agent and approve the request.") from None
    print("SSH agent   Storage administrator and receipt signer verified")


def approve(question):
    require(input(question + " [y/N] > ").strip().lower() in ("y", "yes"), "Cancelled.")


def store_item(vault, title, material, state):
    # Only public intent and the stable item ID go into the local journal.
    items = decode(run(["op", "item", "list", "--vault", vault, "--format=json"],
                       limit=8388608))
    matches = [i for i in items if i["title"] == title]
    require(len(matches) <= 1, "ambiguous recovery items. Reconcile in 1Password")
    path = state / "vault.json"
    last = decode(path.read_bytes()) if path.exists() else None
    if not matches:
        require(last is None, "uncertain vault create. Inspect the vault before retrying")
        template = dict(title=title, category="SECURE_NOTE", fields=[
            dict(id="recovery", label="recovery", type="CONCEALED", value=encode(material).decode())
        ])
        save(path, dict(vault=vault, title=title, item=None))
        item = decode(run(["op", "item", "create", "-", "--vault", vault, "--format=json"],
                          data=encode(template)))
    else:
        item = matches[0]
    item_id = match("[a-z0-9]{26}", item["id"])
    require(item["vault"]["id"] == vault and item["title"] == title, "unexpected vault response")
    if last:
        require(last["vault"] == vault and last["title"] == title and
                last["item"] in (None, item_id), "escrow identity changed")
    saved = decode(run(["op", "item", "get", item_id, "--vault", vault, "--format=json"]))
    require(saved["id"] == item_id and saved["vault"]["id"] == vault
            and saved["title"] == title, "vault readback mismatch")
    field, = [f for f in saved["fields"] if f["label"] == "recovery"]
    restored = decode(field["value"])
    require(field["type"] == "CONCEALED" and restored == material, "recovery item mismatch")
    save(path, dict(vault=vault, title=title, item=item_id))
    return item_id, restored


def storage_config(remote, path):
    config = configparser.ConfigParser(interpolation=None)
    config.read_string(remote("cat " + path + "/config").decode())
    repo = config["repository"]
    require(not repo.getboolean("append_only", False), "repository flag masks writer enforcement")
    return hexid(repo["id"])


def transaction(remote, path):
    if b"transactions" not in remote("ls " + path).split():
        return -1
    lines = remote("cat " + path + "/transactions").decode().splitlines()
    ids = [int(re.fullmatch(r"transaction ([0-9]+), UTC time .+", line)[1]) for line in lines]
    require(ids and ids == sorted(set(ids)), "invalid transaction log")
    return ids[-1]


def check_access(remote, req, work):
    key = work / "writer.pub"
    key.write_text(req["writer"] + "\n")
    data = remote("cat .ssh/authorized_keys")
    run([os.environ["BACKUP_ADMIN_BINARY"], "verify-entry", basename(req), key], data=data)
    require(remote("pwd").strip() == b"/home", "unexpected storage login root")


def writer_instructions(remote, req):
    entries = remote("cat .ssh/authorized_keys")
    if req["writer"].split()[1].encode() in entries:
        print("Writer key present. The exact restrictions will be checked before release.")
        return
    from maintenance import revoked
    revoked(entries, req["writer"])
    print("Install this new restricted writer once on port 23 before continuing.")
    print(f'restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/{basename(req)}" {req["writer"]}')


def verify_recovery(work, transport, req, saved, proof, remote):
    repository = saved["repository"]
    # Import into an isolated keyless repository with the pinned ID. Compare
    # the imported export to the live encrypted key independently, without
    # copying multi-terabyte data or importing anything on the provider.
    copy = work / "key-test"
    if req["existing"]:
        # For adoption, seed only a temporary repokey-format manifest. Import
        # verifies the format and the encrypted blob is compared below.
        borg(work / "scratch", None, saved["password"], "init",
             "--encryption=repokey-blake2", str(copy))
    else:
        # Fresh enrollment contains only the small synthetic probe. Copy
        # encrypted segments, never a server-provided path or configuration.
        directory = "borg/" + basename(req) + "/data"
        require(remote("ls " + directory).split() == [b"0"], "unexpected probe segment layout")
        segments = remote("ls " + directory + "/0").decode().split()
        require(0 < len(segments) <= 16, "unexpected probe segment count")
        files = copy / "data/0"
        files.mkdir(parents=True)
        for segment in segments:
            match(r"[0-9]{1,6}", segment)
            (files / segment).write_bytes(remote("cat " + directory + "/0/" + segment))
    (copy / "config").write_text("[repository]\nversion = 1\nsegments_per_dir = 1000\n"
                                 "max_segment_size = 524288000\nid = " + repository + "\n")
    base = work / "reader"
    def call(*args, **kwargs):
        return borg(base, transport, saved["password"], *args, **kwargs)
    borg(work / "scratch", None, saved["password"], "key", "import", str(copy), "-",
         data=saved["key"].encode())
    if not req["existing"]:
        require(borg(work / "scratch", None, saved["password"], "extract", "--stdout",
                     str(copy) + "::" + probe(req), "probe") == payload(req),
                "recovery using only the escrowed key failed")
    config = configparser.ConfigParser(interpolation=None)
    config.read(copy / "config")
    encrypted = "".join(config["repository"]["key"].split())
    target = url(req)
    _, archives = inventory(call, target, repository)
    require(archives.get(proof["archive"]) == proof["archive_id"], "archive ID mismatch")
    live = call("key", "export", target, "-").decode().splitlines()
    require(live[0] == "BORG_KEY " + repository and encrypted == "".join(live[1:]),
            "recovered key differs from repository")
    archive = target + "::" + proof["archive"]
    if req["existing"]:
        manifest = decode(call("extract", "--stdout", archive, "manifest.json"))
        require(manifest["binding"] == dict(service_id=req["id"], repository_id=repository,
                revision=req["revision"], image=req["image"]) and manifest["instance"] == req["name"]
                and manifest["project"] == "prod" and manifest["host"] == req["trust"]["host"],
                "adopted recovery point does not belong to the approved deployment")
    else:
        require(len(archives) == 1 and call("extract", "--stdout", archive, "probe") == payload(req),
                "unexpected inventory or incorrect recovered probe")


def session(reader, writer, cfg, service, work):
    trust = cfg["trust"]
    req = receive(reader)
    validate_request(req, trust, service)
    fresh(req)
    console = getattr(cfg, "console", None)
    if console:
        console.challenge(req)
    repo = basename(req)
    path = "borg/" + repo
    storage = trust["storage"]
    signing = work / "signingKey.pub"
    require(req["writer"] != cfg["storageKey"], "administrative key cannot be a writer")
    state = Path.home() / ".local/state/backup-admin" / trust["host"] / req["id"]
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    guard = (state / "lock").open("a")
    fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
    pins = work / "storage"
    pins.write_text(known(trust, 23))
    transport = ssh(work / "storageKey.pub", pins, 23, agent=True)
    def remote(command):
        return run(transport + [storage, command], limit=4194304)
    print(f"Host          {trust['host']}\nService       {service}\nService ID    {req['id']}\n"
          f"Storage       {storage}\nRepository    /home/{path}\nVault         {trust['vault']}")
    if not console:
        writer_instructions(remote, req)
    if req["existing"]:
        print("Adopting existing history with a fresh, full service backup.")
    approve(f"Enroll {service} from {cfg['hostAddress']} and escrow its recovery material in 1Password?")
    if not console:
        check_access(remote, req, work)
    if console:
        require(remote("pwd").strip() == b"/home", "unexpected storage login root")
        remote("mkdir -p borg")
    present = repo.encode() in remote("ls borg").split()
    observed = storage_config(remote, path) if present else None
    if req["existing"]:
        require(req["existing"] == observed, "adoption target changed")
    intent = state / "intent.json"
    binding = {k: req[k] for k in ("id", "name", "operation", "writer", "trust", "existing")}
    if intent.exists():
        require(decode(intent.read_bytes()) == binding, "local enrollment identity changed")
    else:
        require(req["existing"] or observed is None, "unexpected pre-existing repository")
        save(intent, binding)
    if console:
        import authorization
        authorization.update(cfg, req, work, approve, new=req["writer"])
        check_access(remote, req, work)
    fresh(req)
    send(writer, signed("authorize", dict(request=req, observed=observed), signing))
    ready = fields(receive(reader), "repository pending")
    repository = hexid(ready["repository"])
    require(storage_config(remote, path) == repository and type(ready["pending"]) is bool
            and observed in (None, repository), "storage configuration mismatch")
    current = transaction(remote, path)
    journal = state / "baseline.json"
    if ready["pending"]:
        prior = decode(journal.read_bytes())
        require(prior["repository"] == repository and prior["operation"] == req["operation"],
                "missing transaction evidence for interrupted probe")
        before = prior["before"]
    else:
        before = current
        save(journal, dict(repository=repository, operation=req["operation"], before=before))
    identity_key = run(["age-keygen"])
    recipient = run(["age-keygen", "-y"], data=identity_key).decode().strip()
    baseline = dict(request=req, repository=repository, before=before, recipient=recipient)
    send(writer, signed("baseline", baseline, signing))
    packet = fields(receive(reader), "ciphertext")
    encrypted = work / "escrow.age"
    encrypted.write_text(packet["ciphertext"])
    proof = fields(decode(run(["age", "-d", "-i", "-", encrypted], data=identity_key)),
                   "archive archive_id password key")
    fresh(req)
    archive = hexid(proof["archive_id"])
    if req["existing"]:
        prefix = trust["host"] + "--prod--" + service + "--backup-guests-"
        match(re.escape(prefix) + "[0-9]+-[0-9]+", proof["archive"])
    else:
        require(proof["archive"] == probe(req), "wrong verification archive")
    hexid(proof["password"])
    require(proof["key"].startswith("BORG_KEY " + repository + "\n"), "incorrect exported key")
    after = transaction(remote, path)
    require(after > before and storage_config(remote, path) == repository,
            "no independent append-only transaction observed")
    check_access(remote, req, work)
    print("Verified exact authorization, restricted access and transaction advance.")
    item = dict(schema=1, host=trust["host"], service=service, service_id=req["id"],
                kind=req["kind"], source=req["source"], repository=repository, url=url(req),
                absolute_path="/home/" + path, pin23=trust["pin23"], remote="borg-1.4",
                encryption="repokey-blake2", maintenance_item=cfg["maintenanceItem"],
                password=proof["password"], key=proof["key"],
                instructions="Verify the repository ID and use the paired image and data via docs/restore.md")
    item_id, saved = store_item(trust["vault"], "Incus Borg " + req["id"], item, state)
    verify_recovery(work, transport, req, saved, proof, remote)
    check_access(remote, req, work)
    require(transaction(remote, path) == after, "concurrent writer detected")
    fresh(req)
    body = dict(**baseline, archive=archive, after=after, item=item_id, issued=int(time.time()))
    envelope = signed("receipt", body, signing)
    save(state / "receipt.json", envelope)
    send(writer, envelope)
    require(receive(reader) == dict(verified=repository), "host confirmation missing")
    print("Escrow readback and recovery verified." if console else "Escrow readback and recovery verified. Check activation on the host.")


def vault_records(cfg, selected):
    trust = cfg["trust"]
    vault = trust["vault"]
    rows = decode(run(["op", "item", "list", "--vault", vault, "--format=json"], limit=8388608))
    seen, records = set(), []
    for row in rows:
        if not row["title"].startswith("Incus Borg "):
            continue
        sid = hexid(row["title"][11:], 32)
        if selected and sid != selected:
            continue
        item_id = match("[a-z0-9]{26}", row["id"])
        item = decode(run(["op", "item", "get", item_id, "--vault", vault, "--format=json"]))
        require(item["id"] == item_id and item["vault"]["id"] == vault and
                item["title"] == row["title"], "vault identity mismatch")
        field, = [f for f in item["fields"] if f["label"] == "recovery"]
        data = decode(field["value"])
        req = dict(name=name(data["service"]), id=sid, trust=trust)
        repo = hexid(data["repository"])
        require(field["type"] == "CONCEALED" and data["service_id"] == sid and
                data["schema"] == 1 and data["host"] == trust["host"] and
                data["pin23"] == trust["pin23"] and data["url"] == url(req) and
                data["absolute_path"] == "/home/borg/" + basename(req) and
                data["maintenance_item"] == cfg["maintenanceItem"] and
                data["remote"] == "borg-1.4" and data["encryption"] == "repokey-blake2" and
                data["key"].startswith("BORG_KEY " + repo + "\n"), "unsafe or mismatched escrow")
        hexid(data["password"])
        name(data["kind"])
        match(r"[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+", data["source"])
        identities = {sid, repo, data["url"]}
        require(not seen.intersection(identities), "duplicate escrow identity")
        seen.update(identities)
        records.append((item_id, req, data))
    require(records, "no matching recovery items in pinned vault")
    return records


def inspect_point(call, req, data, catalog, archive):
    prefix = req["trust"]["host"] + "--prod--" + req["name"] + "--"
    match(re.escape(prefix) + r"backup-guests-[0-9]+-[0-9]+", archive)
    require(archive in catalog, "selected archive absent")
    manifest = decode(call("extract", "--stdout", url(req) + "::" + archive, "manifest.json"))
    meta = manifest["recovery_metadata"]
    image = hexid(meta["root_image"])
    revision = match("[a-f0-9]{40}|[a-f0-9]{64}", meta["configuration_revision"])
    require(manifest["host"] == req["trust"]["host"] and manifest["project"] == "prod" and
            manifest["instance"] == req["name"] and prefix + manifest["recovery_point"] == archive and
            manifest["binding"] == dict(service_id=req["id"], repository_id=data["repository"],
                                        revision=revision, image=image) and
            meta["image_archive"] == "incus-image--sha256-" + image and
            meta["image_archive"] in catalog, "unpaired or mismatched recovery point")
    record = decode(call("extract", "--stdout", url(req) + "::" + meta["image_archive"], "image.json"))
    props = record["properties"]
    require(record["fingerprint"] == image and record["instance_type"] == manifest["instance_type"]
            and props["user.service.kind"] == data["kind"] and props["user.service.repository"] == data["source"]
            and props["user.service.revision"] == revision, "wrong immutable image provenance")
    return revision, image


def choose_rows(rows, multiple=False):
    require(rows, "No recovery points available." if multiple else "No services available.")
    prompt = "Select rows, one per service (e.g. 1,3)" if multiple else "Select a service number"
    while True:
        answer = input(prompt + " or Enter to cancel > ").strip()
        require(answer, "Cancelled.")
        parts = [s.strip() for s in answer.split(",")]
        if (multiple or len(parts) == 1) and all(
                re.fullmatch("[1-9][0-9]{0,7}", part) and int(part) <= len(rows) for part in parts):
            chosen = [rows[int(part)-1] for part in parts]
            if len({row["name"] for row in chosen}) == len(chosen):
                return chosen
        print("Choose a listed number for each distinct service. Leave blank to cancel.")


def maintenance_service(cfg):
    rows = sorted((req for _, req, _ in vault_records(cfg, None)),
                  key=lambda req: (req["name"], req["id"]))
    for i, req in enumerate(rows, 1):
        print(f'{i:3}  {req["name"]:<25}  {basename(req)}')
    return choose_rows(rows)[0]["id"]


def point_time(archive):
    # The host names recovery points with time in nanoseconds and process ID.
    ns = int(archive.rsplit("-", 2)[1])
    return datetime.fromtimestamp(ns // 1_000_000_000, timezone.utc).strftime("%Y-%m-%d %H:%M:%S")


def original_size(call, req, archive, ident):
    # Only query selected archives. No payload extraction or per-file scan here.
    info = decode(call("info", "--json", url(req) + "::" + archive, limit=8388608))
    row, = info["archives"]
    require(row["id"] == ident and row["name"] == archive, "Archive changed during selection.")
    size = row["stats"]["original_size"]
    require(type(size) is int and size >= 0, "Invalid archive size.")
    for unit in ("B", "KiB", "MiB", "GiB", "TiB", "PiB"):
        if size < 1024 or unit == "PiB":
            return f"{size:.1f} {unit}"
        size /= 1024


def recover(cfg, work, selected, archive, *, interactive=False, rotating=False):
    console = getattr(cfg, "console", None)
    records = vault_records(cfg, selected)
    trust = cfg["trust"]
    pins = work / "storage"
    pins.write_text(known(trust, 23))
    transport = ssh(work / "storageKey.pub", pins, 23, agent=True)

    def remote(command):
        return run(transport + [trust["storage"], command], limit=4194304)

    def client(repo, data):
        def call(*args, **kwargs):
            return borg(work / repo, transport, data["password"], *args, **kwargs)
        return call

    rows = []
    failed = False
    def list_points(record):
        item, req, data = record
        repo = data["repository"]
        path = "borg/" + basename(req)
        call = client(repo, data)
        try:
            require(storage_config(remote, path) == repo, "repository ID changed")
            _, catalog = inventory(call, url(req), repo)
            require(call("key", "export", url(req), "-").split() == data["key"].encode().split(),
                    "escrow key mismatch")
            prefix = trust["host"] + "--prod--" + req["name"] + "--backup-guests-"
            points = [a for a in catalog if re.fullmatch(re.escape(prefix) + r"[0-9]{1,20}-[0-9]+", a)]
            if archive is not None:
                require(archive in points, "selected archive absent")
                points = [archive]
            return [dict(name=req["name"], item=item, req=req, data=data, catalog=catalog,
                         archive=point, date=point_time(point)) for point in points]
        except Exception:
            if archive is not None:
                raise
            return None

    # vault_records has rejected duplicate IDs, paths and repositories. Each
    # Borg process has a distinct cache. Keep prompts and the relay serial.
    with ThreadPoolExecutor(max_workers=4) as pool:
        for (_, req, _), points in zip(records, pool.map(list_points, records)):
            if points is None:
                print(f"{basename(req)} unavailable or inconsistent. Check escrow and repository access.", file=sys.stderr)
                failed = True
            elif not points:
                print(f"{basename(req)}  No completed points")
            else:
                rows.extend(points)

    rows.sort(key=lambda r: (r["name"], r["req"]["id"], -int(r["archive"].rsplit("-", 2)[1])))
    if rotating:
        require(selected and rows and not failed, "no complete point for this writer")
        rows = rows[:1]
    elif archive is None:
        print(f"Recovery inventory for {trust['host']}   •   metadata only")
        width = max([12] + [len(r["name"]) for r in rows])
        print(f'  #  {"SERVICE":<{width}}  {"POINT (UTC)":19}  REPOSITORY')
        for i, row in enumerate(rows, 1):
            print(f'{i:3}  {row["name"]:<{width}}  {row["date"]}  {basename(row["req"])}')
            if not interactive:
                print(f'     {row["req"]["id"]}  {row["data"]["repository"]}\n     {row["archive"]}')
        if not interactive:
            require(not failed, "partial catalog. Select an available full service ID to proceed")
            return
        if failed:
            print("Partial inventory. Only accessible repositories can be selected.")
        rows = choose_rows(rows, multiple=True)

    require(rows, "No selected recovery point.")
    print("Writer rotation" if rotating else "Replacement", cfg["hostAddress"], "Logical host", trust["host"])
    width = max(12, max(len(r["name"]) for r in rows))
    print(f'{"SERVICE":<{width}}  {"POINT (UTC)":19}  ORIGINAL SIZE   ROOT IMAGE')
    def inspect_selection(row):
        req, data, catalog, point = row["req"], row["data"], row["catalog"], row["archive"]
        call = client(data["repository"], data)
        revision, image = inspect_point(call, req, data, catalog, point)
        return revision, image, original_size(call, req, point, catalog[point])

    with ThreadPoolExecutor(max_workers=4) as pool:
        for row, (revision, image, size) in zip(rows, pool.map(inspect_selection, rows)):
            row.update(revision=revision, image=image)
            print(f'{row["name"]:<{width}}  {row["date"]}  {size:>13}   {image[:12]}')
    if rotating:
        print("Check the active host and repository. This replaces only the restricted writer.")
        approve("Start writer rotation and exclude other host writes?" if console else "Previous writer removed and new restricted entry installed?")
    else:
        print("After import, review the restore plan and confirm each restore separately." if console else
              "This imports credentials only. Restoring volumes requires a separate host action.")
        print("Verify the replacement independently, fence the lost host and revoke its writers.")
        if not console:
            print("If the host wizards are not already waiting, start them in separate host terminals:")
            for row in rows:
                print(f'  sudo backup-guests recover-host {row["name"]} {row["req"]["id"]} {row["data"]["repository"]}')
        approve(f"Old host fenced and writers revoked? Authorize credential import on {cfg['hostAddress']}?")
    for row in rows:
        req, data, catalog, archive = row["req"], row["data"], row["catalog"], row["archive"]
        selected, repo, item = req["id"], data["repository"], row["item"]
        path = "borg/" + basename(req)
        revision, image = row["revision"], row["image"]
        call = client(repo, data)
        print(f'Importing {req["name"]} on {cfg["hostAddress"]} from {path}')
        state = Path.home() / ".local/state/backup-admin" / trust["host"] / selected

        def attach(reader, writer):
            hello = receive(reader)
            if console:
                console.challenge(hello)
            code = hashlib.sha256(encode(hello)).hexdigest()[:16]
            require(hello.pop("rotation", False) is rotating, "wrong writer operation")
            fields(hello, "id name trust existing writer operation challenge expires recipient source")
            require(all(hello[k] == req[k] for k in req) and hello["existing"] == repo and
                    hello["source"] == data["source"] and hello["writer"] != cfg["storageKey"],
                    "wrong replacement host request")
            recipient = match("age1pq1[a-z0-9]{1952}", hello.pop("recipient"))
            request = dict(hello, v=1, revision=revision, image=image, kind=data["kind"])
            validate_request(request, trust, req["name"])
            fresh(request)
            previous = state / "receipt.json"
            require(not rotating or previous.is_file(), "rotation requires the current enrollment receipt")
            if previous.is_file():
                from maintenance import revoked
                old = receipt(decode(previous.read_bytes()), trust, req["name"])
                require(old["request"]["id"] == selected and old["repository"] == repo
                        and old["item"] == item, "Local receipt conflicts with escrow.")
                revoked(remote("cat .ssh/authorized_keys"), old["request"]["writer"])
                print("Previous writer absent from the Storage Box authorization file.")
            else:
                print("No local receipt. Verify old writer revocation independently before continuing.")
            if console:
                if not rotating:
                    import authorization
                    authorization.update(cfg, request, work, approve, new=request["writer"])
            else:
                writer_instructions(remote, request)
                require(input("Enter the one-time recovery code shown on the host > ").strip() == code,
                        "host verification failed")
            check_access(remote, request, work)
            require(storage_config(remote, path) == repo, "Repository changed during approval.")
            _, current = inventory(call, url(req), repo)
            root = "incus-image--sha256-" + image
            require(all(current.get(key) == catalog[key] for key in (archive, root)),
                    "Recovery point or image changed during approval.")
            before = transaction(remote, path)
            encrypted = run(["age", "-a", "-r", recipient], data=data["password"].encode()).decode()
            approval = dict(request=request, recipient=recipient, ciphertext=encrypted,
                            point=archive, point_id=catalog[archive])
            send(writer, signed("writer-rotation" if rotating else "bootstrap", approval, work / "signingKey.pub"))
            result = fields(receive(reader), "probe")
            after = transaction(remote, path)
            _, current = inventory(call, url(req), repo)
            require(after > before and current.get(probe(request)) == hexid(result["probe"]) and
                    current.get(archive) == catalog[archive] and
                    call("extract", "--stdout", url(req) + "::" + probe(request), "probe") == payload(request),
                    "writer transaction or selected point not verified")
            check_access(remote, request, work)
            fresh(request)
            body = dict(request=request, repository=repo, archive=result["probe"], before=before,
                        after=after, item=item, recipient=recipient, issued=int(time.time()))
            envelope = signed("receipt", body, work / "signingKey.pub")
            state.mkdir(mode=0o700, parents=True, exist_ok=True)
            save(state / ("replacement-" + request["operation"] + ".json"), envelope)
            send(writer, envelope)
            require(receive(reader) == dict(verified=repo), "missing host confirmation")
            if rotating:
                from maintenance import digest
                save(state / ("prior-" + digest(old["request"]["writer"]) + ".json"), decode(previous.read_bytes()))
            save(state / "receipt.json", envelope)
        if rotating:
            with (state / "lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                if console:
                    console.run(req["name"], attach, ["rotate-writer", req["name"]], selected)
                else:
                    relay(cfg, req["name"], attach)
            print("Writer tested. Check host activation and sign a fresh audit before pruning.")
            continue
        if console:
            import console as ui
            console.run(req["name"], attach, ["recover-host", req["name"], selected, repo], selected)
            args = ["restore", req["name"], archive, selected]
            ui.remote(cfg, [*args, "--plan"])
            if input(f"Proceed to interactive restore of {req['name']}? [y/N] > ").strip().lower() in ("y","yes"):
                ui.remote(cfg, args)
            else:
                print("Credentials imported. Resume with backup", *args)
            continue
        relay(cfg, req["name"], attach)
        print(f"Check host import, then run sudo backup-guests restore prod {req['name']} {archive} --service-id {selected} --plan")
    if failed:
        print("Selected imports completed. Other repositories were unavailable.")


def relay(cfg, service, exchange):
    if hasattr(cfg, "console"):
        return cfg.console.run(service, exchange)
    return connect(cfg, service, exchange)


def connect(cfg, service, exchange):
    cmd = ["tailscale", "ssh", "admin@" + cfg["hostAddress"], "-T", "-a", "-oClearAllForwardings=yes", "-oControlPath=none",
           "/run/current-system/sw/bin/backup-enroll-relay", service]
    env = {k: v for k, v in os.environ.items() if k in ("PATH", "HOME", "LANG", "TERM", "USER")}
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env) as proc:
        try:
            exchange(proc.stdout, proc.stdin)
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.terminate()


def profile_args(action, args, default):
    # A dot or slash cannot be part of an Incus service name. Never guess
    # based on what happens to exist in the current working directory.
    if action == "enroll" and len(args) == 1 and ("." in args[0] or "/" in args[0]):
        return args
    if not args or (action in ("audit", "revoked", "enroll") and len(args) == 1):
        return [default, *args]
    return args


def main():
    action, *args = sys.argv[1:]
    if action == "compact" and args == ["--rehearse"]:
        from rehearsal import rehearse
        return rehearse()
    import onboarding
    onboarding.agent()
    default = str(Path.home() / ".config/backup-admin/profile.json")
    if action == "profile":
        onboarding.terminal()
        path = Path(args[1] if len(args) == 2 else default)
        require(path.is_file(), "Profile missing. Supply the profile path or run backup-admin init.")
        cfg = profile(path)
        print("Public profile", path)
        print("Host", cfg["trust"]["host"], "Storage", cfg["trust"]["storage"])
        approve(f"Save or verify {onboarding.DOCUMENT} in 1Password vault {cfg['trust']['vault']}?")
        return onboarding.escrow_profile(cfg)
    if action in ("evidence", "compact"):
        importing = action == "evidence" and args.pop(0) == "import"
        path, sid, folder = args if len(args) == 3 else (default, *args)
        cfg = profile(Path(path))
        hexid(sid, 32)
        onboarding.terminal()
        if action == "evidence":
            import evidence
            expected = input("Independent latest audit digest > ").strip() if importing else None
            return evidence.copy(cfg, sid, Path(folder), importing, expected)
        from maintenance import operate
        with tempfile.TemporaryDirectory() as temp:
            select_keys(cfg, Path(temp))
            return operate(sys.modules[__name__], cfg, Path(temp), action, sid, Path(folder))
    if action == "init":
        with tempfile.TemporaryDirectory() as temp:
            return onboarding.setup(sys.modules[__name__], Path(args[0] if args else default), Path(temp))
    plan = action == "maintenance" or (action == "recover-host" and bool(args) and args[0] == "--plan")
    if plan and args:
        args.pop(0)
    args = profile_args(action, args, default)
    require(not args[0].startswith("-"), "Expected a reviewed profile path.")
    require(Path(args[0]).is_file(), "Profile missing. Supply the reviewed profile path or run backup-admin init on your workstation.")
    cfg = profile(Path(args[0]))
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        select_keys(cfg, work)
        if action == "check-profile":
            onboarding.check_relay(cfg["hostAddress"], cfg["trust"]["host"])
            print("Tailscale admin account, logical host and relay verified.")
        elif action in ("audit", "revoked", "maintenance", "status"):
            from maintenance import operate
            review = action in ("audit", "revoked")
            if action != "status" and len(args) == (2 if review else 1):
                selected = maintenance_service(cfg)
            else:
                selected = hexid(args[1], 32) if len(args) > 1 else None
            operate(sys.modules[__name__], cfg, work, action, selected,
                    Path(args[-1]) if review and args[-1] != "--interactive" else None)
        elif action == "rotate-writer":
            sid = hexid(args[1], 32) if len(args) > 1 else maintenance_service(cfg)
            recover(cfg, work, sid, None, rotating=True)
        elif action == "recover-host":
            selected = hexid(args[1], 32) if len(args) > 1 else None
            recover(cfg, work, selected, args[2] if len(args) == 3 else None,
                    interactive=not plan and selected is None)
        else:
            require(action == "enroll", "invalid workstation command")
            service = name(args[1]) if len(args)==2 else onboarding.pending(cfg["hostAddress"])
            relay(cfg, service, lambda reader, writer: session(reader, writer, cfg, service, work))


if __name__ == "__main__":
    entrypoint(main)
