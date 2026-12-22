"""Independent inventory and operator-controlled maintenance evidence."""
import base64
from concurrent.futures import ThreadPoolExecutor
from io import StringIO
import fcntl
import hashlib
import os
from datetime import datetime, timezone
from pathlib import Path
import re
import time

from protocol import (basename, borg, decode, encode, fields, hexid, inventory, known,
                      receipt, receive, require, run, save, send, signed, ssh,
                      url, verify)

DAY = 86400


def digest(obj):
    return hashlib.sha256(encode(obj)).hexdigest()


def history(root, trust, sid):
    previous = None
    parent = None
    for index, file in enumerate(sorted(root.glob("audit-*.json")), 1):
        require(file.name == f"audit-{index:08}.json", "missing independent audit record")
        envelope = decode(file.read_bytes())
        row = verify(envelope, "inventory-v1", trust["signer"])
        require(row["parent"] == parent and row["service"] == sid and row["trust"] == digest(trust)
                and row["sequence"] == index, "wrong audit chain or profile")
        parent = digest(envelope)
        previous = row
    return previous, parent


def review(file, archives, pairs, now):
    return validate_review(decode(file.read_bytes()), archives, pairs, now)


def validate_review(data, archives, pairs, now):
    data = fields(data, "remove hold drill full_check free_bytes reserve_bytes")
    for key in ("drill", "full_check", "free_bytes", "reserve_bytes"):
        require(type(data[key]) is int and data[key] >= 0, "invalid review value")
    require(max(data["full_check"], data["drill"]) <= now, "future review date")
    for key in ("remove", "hold"):
        ids = data[key]
        require(type(ids) is list and len(ids) == len(set(ids))
                and all(hexid(i) in archives.values() for i in ids), "unknown or duplicate review ID")
    removed = set(data["remove"])
    kept = {point: image for point, image in pairs.items() if archives[point] not in removed}
    require(kept and not removed.intersection(data["hold"])
            and not any(archives[image] in removed for image in kept.values()),
            "would remove a hold, last point or required image")
    return data


def interactive_review(row, prior):
    archives = row["archives"]
    previous = prior["review"] if prior else {}
    held = set(previous.get("hold", []))
    ids = []
    print("  #  TYPE   CAPTURE (UTC)        ARCHIVE ID    ROOT IMAGE    PRIOR REVIEW")
    for name in sorted(archives, reverse=True):
        ident = archives[name]
        ids.append(ident)
        point = name in row["pairs"]
        image = row["pairs"].get(name, name).split("-")[-1]
        stamp = "-"
        if point:
            epoch = int(name.split("-")[-2]) // 10**9
            stamp = datetime.fromtimestamp(epoch, timezone.utc).strftime("%F %T")
        flag = "held" if ident in held else "removal approved" if ident in previous.get("remove", []) else ""
        print(f'{len(ids):3}  {"point" if point else "image":5}  {stamp:19}  {ident[:12]}  {image[:12]}  {flag}')

    def pick(prompt):
        raw = input(prompt + " (comma-separated rows, Enter for none) > ").strip()
        if not raw:
            return set()
        parts = [v.strip() for v in raw.split(",")]
        require(all(v.isdecimal() and 1 <= int(v) <= len(ids) for v in parts), "Invalid row selection")
        return {ids[int(v)-1] for v in parts}

    if held:
        released = pick("Release existing holds")
        require(released <= held, "Only held rows can be released")
        held -= released
    held |= pick("Add holds")
    remove = pick("Approve removals from the host prune preview")
    result = dict(hold=sorted(held), remove=sorted(remove))
    for field, label in (("full_check", "Full data check"), ("drill", "Restore drill")):
        old = previous.get(field, 0)
        stamp = datetime.fromtimestamp(old, timezone.utc).strftime("%F") if old else "unknown"
        date = input(f"{label} UTC (YYYY-MM-DD, Enter keeps {stamp}) > ").strip()
        if date:
            try:
                old = int(datetime.strptime(date, "%Y-%m-%d").replace(tzinfo=timezone.utc).timestamp())
            except ValueError:
                require(False, "Use a valid UTC date in YYYY-MM-DD format")
        result[field] = old
    for field, label in (("free_bytes", "Free storage"), ("reserve_bytes", "Required reserve")):
        value = input(f"{label} (whole GiB, Enter records unknown) > ").strip()
        require(not value or value.isdecimal(), "Expected a whole number of GiB")
        result[field] = int(value or 0) * 2**30
    return validate_review(result, archives, row["pairs"], row["time"])


def compare(previous, row):
    if not previous:
        return [], ["missing baseline"]
    problems = []
    for key in ("repository", "item", "profile", "writer"):
        if previous[key] != row[key]:
            problems.append(key + " changed")
    if row["transaction"] < previous["transaction"] or row["time"] < previous["time"]:
        problems.append("transaction or time regressed")
    if previous["revoked"] and not row["revoked"]:
        problems.append("revoked writer returned")
    old, current = previous["archives"], row["archives"]
    removed = sorted(set(old) - current.keys())
    if any(current[k] != old[k] for k in old.keys() & current.keys()):
        problems.append("archive ID replaced")
    if any(old[k] not in previous["review"]["remove"] for k in removed):
        problems.append("unexplained loss")
    if old != current and row["transaction"] == previous["transaction"]:
        problems.append("inventory changed without writer transaction")
    return removed, problems


def blockers(row, now):
    checks = row["review"]
    result = []
    if now - checks["drill"] > 90 * DAY:
        result.append("restore drill overdue")
    if now - checks["full_check"] > 40 * DAY:
        result.append("full verification overdue")
    if not checks["reserve_bytes"] or checks["free_bytes"] <= checks["reserve_bytes"]:
        result.append("insufficient or unknown capacity")
    if row["last_loss"] and now - row["last_loss"] < 30 * DAY:
        result.append("30-day deletion grace")
    if checks["hold"]:
        result.append("recovery hold")
    if row["revoked"]:
        result.append("retired history")
    return result


def revoked(entries, writer):
    # Reject the same Ed25519 blob in either OpenSSH or wrapped RFC4716 form.
    blob = writer.split()[1]
    wrapped = None
    for raw in entries.decode().splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line == "---- BEGIN SSH2 PUBLIC KEY ----":
            require(wrapped is None, "ambiguous SSH authorization")
            wrapped = ""
        elif line == "---- END SSH2 PUBLIC KEY ----":
            require(wrapped is not None and base64.b64decode(wrapped, validate=True)
                    != base64.b64decode(blob), "writer still authorized on port 22")
            wrapped = None
        elif wrapped is not None:
            if ":" not in line:
                wrapped += line
        else:
            require(blob not in line, "writer still authorized")
    require(wrapped is None, "incomplete SSH authorization")


def snapshot(api, cfg, work, item, req, data, attestation, retired):
    trust = cfg["trust"]
    path = "borg/" + basename(req)
    repo = data["repository"]
    # Per-repository scratch space isolates both the pin and writer.pub.
    scratch = work / ("inspect-" + repo)
    scratch.mkdir(mode=0o700, exist_ok=True)
    pins = scratch / "storage"
    pins.write_text(known(trust, 23))
    transport = ssh(work / "storageKey.pub", pins, 23, agent=True)

    def remote(command):
        return run(transport + [trust["storage"], command], limit=4194304)

    def call(*args, **kwargs):
        return borg(work / repo, transport, data["password"], *args, **kwargs)

    def check():
        require(api.storage_config(remote, path) == repo, "repository ID changed")
        if retired:
            revoked(remote("cat .ssh/authorized_keys"), attestation["request"]["writer"])
        else:
            api.check_access(remote, attestation["request"], scratch)
        return api.transaction(remote, path)

    before = check()
    require(before >= attestation["after"], "writer transaction history regressed")
    require(call("key", "export", url(req), "-").split() == data["key"].encode().split(),
            "escrow key mismatch")
    _, catalog = inventory(call, url(req), repo)
    pairs = {}
    for archive in sorted(catalog):
        if re.fullmatch("incus-image--sha256-[a-f0-9]{64}", archive):
            continue
        _, image = api.inspect_point(call, req, data, catalog, archive)
        pairs[archive] = "incus-image--sha256-" + image
    require(pairs and inventory(call, url(req), repo)[1] == catalog and check() == before,
            "empty or changing inventory")
    return dict(service=req["id"], repository=repo, item=item, profile=digest(cfg),
                trust=digest(trust), writer=digest(attestation["request"]["writer"]),
                transaction=before, archives=catalog, pairs=pairs, revoked=retired,
                time=int(time.time()))


def acknowledge(reader, writer, hello, evidence, signing, row=None):
    body = dict(challenge=hello, evidence=evidence)
    if row:
        body["policy"] = dict(remove=row["review"]["remove"], hold=row["review"]["hold"],
                              expires=row["time"] + 31 * DAY)
    message = signed("maintenance-release", body, signing)
    send(writer, message)
    require(receive(reader) == dict(released=evidence), "check host exclusion before retry")


def reclaim_ready(prior, row, now):
    require(prior and not prior["revoked"] and prior["archives"] == row["archives"]
            and prior["transaction"] == row["transaction"] and prior["pairs"] == row["pairs"]
            and not prior["review"]["remove"] and 0 <= now - prior["time"] <= 31 * DAY,
            "Compact requires a current unchanged audit with no outstanding removals.")
    require(0 < prior["last_loss"] <= now - 30 * DAY,
            "No independently observed deletion past the 30-day grace period.")
    require(not blockers(prior, now), "Reclaim blocked by " + ", ".join(blockers(prior, now)))


def reclaim(api, cfg, work, req, data, row, inspect_again, confirm):
    target = url(req)
    transport = ssh(work / "storageKey.pub", work / ("inspect-" + data["repository"]) / "storage", 23, agent=True)
    def call(*args, **options):
        return borg(work / data["repository"], transport, data["password"], *args,
                    timeout=86400, **options)

    def unchanged():
        current = inspect_again()
        require(all(row[k] == v for k, v in current.items() if k != "time"),
                "Storage changed. Inspect before releasing exclusion.")
        return current

    print("1/3  Full data verification before reclaim", flush=True)
    call("check", "--verify-data", target)
    confirm(unchanged())
    plan = dict(repository=row["repository"], archives=row["archives"])
    print("2/3  Compacting under the exclusive Borg lock", flush=True)
    call("compact", target, executable=os.environ["BACKUP_ADMIN_COMPACT"], data=encode(plan))
    print("3/3  Verifying surviving data and image pairs", flush=True)
    call("check", "--verify-data", target)
    return unchanged()


def operate(api, cfg, work, action, sid, review_file):
    trust = cfg["trust"]
    records = api.vault_records(cfg, sid)
    failed = False
    if sid is None:
        local = Path.home() / ".local/state/backup-admin" / trust["host"]
        enrolled = {p.parent.name for p in local.glob("*/receipt.json")}
        missing = enrolled - {r["id"] for _, r, _ in records}
        for service in sorted(missing):
            print("Missing escrow for local enrollment", hexid(service, 32))
        failed = bool(missing)
    width=max(12,max(len(req["name"]) for _,req,_ in records))
    print(f'{"SERVICE":<{width}}  {"ID":12}  POINTS  TRANSACTION  REVIEW')
    def process(record):
        item, req, data = record
        output = StringIO() if action in ("status", "maintenance") else None

        def emit(*args):
            print(*args, file=output)

        root = Path.home() / ".local/state/backup-admin" / trust["host"] / req["id"]
        try:
            with (root / "lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                proof = receipt(decode((root / "receipt.json").read_bytes()), trust, req["name"])
                require(proof["item"] == item and proof["repository"] == data["repository"]
                        and proof["request"]["id"] == req["id"], "receipt or escrow changed")
                prior, parent = history(root, trust, req["id"])
                retired = action == "revoked" or bool(prior and prior["revoked"])

                def inspect():
                    row = snapshot(api, cfg, work, item, req, data, proof, retired)
                    removed, problems = compare(prior, row)
                    row["last_loss"] = row["time"] if removed else (prior or {}).get("last_loss", 0)
                    if prior:
                        row["review"] = prior["review"]
                    warnings = blockers(row, row["time"]) if prior else []
                    if prior and row["time"] - prior["time"] > 31 * DAY:
                        warnings.append("audit overdue")
                    emit(f'{req["name"]:<{width}}  {req["id"][:12]}  {len(row["pairs"]):6}  {row["transaction"]:11}  '
                          + (", ".join(problems + warnings) or "metadata checked"))
                    if action != "status":
                        emit("Service ID", req["id"], "Repository", data["repository"], "previous evidence", parent or "none")
                        if not retired and action == "maintenance":
                            emit("Expected port 23 entry. Remove only after retirement or incident fencing.")
                            emit(f'restrict,command="borg-1.4 serve --append-only --restrict-to-repository '
                                  f'/home/borg/{basename(req)}" {proof["request"]["writer"]}')
                        if review_file is not None or action == "maintenance":
                            for key, ident in sorted(row["archives"].items()):
                                flag = "planned removal" if prior and ident in prior["review"]["remove"] else ""
                                emit(ident, key, flag)
                        for key in removed:
                            emit("Missing", prior["archives"][key], key)
                        if prior:
                            emit("Previous operator review", encode(prior["review"]).decode())
                            for label in ("drill", "full_check"):
                                date = prior["review"][label]
                                emit(label, (str((row["time"] - date) // DAY) + " days ago") if date else "unknown")
                            loss = row["last_loss"]
                            emit("Last observed removal", datetime.fromtimestamp(loss, timezone.utc).strftime("%F %T UTC") if loss else "none")
                    return row, problems

                if action in ("status", "maintenance"):
                    _, problems = inspect()
                    return output.getvalue(), bool(problems)

                def confirm(current):
                    from evidence import check as check_evidence
                    require(review_file.resolve() != root.resolve()
                            and check_evidence(cfg, sid, review_file) == parent
                            and history(root, trust, sid)[1] == parent,
                            "Export and verify the latest audit independently before reclaim.")
                    reclaim_ready(prior, current, int(time.time()))

                if action == "compact" and hasattr(cfg, "console"):
                    # Catch missing evidence and known holds before acquiring a
                    # durable host exclusion. Recheck under the exclusion too.
                    require(review_file.is_dir() and prior, "Export the signed audit before compacting.")
                    confirm(prior)

                def exchange(reader, writer):
                    hello = receive(reader)
                    expected = dict(mode=action, service=sid, repository=data["repository"],
                                    writer=proof["request"]["writer"], nonce=hexid(hello["nonce"]), trust=trust)
                    if "previous" in hello or action == "compact":
                        expected["previous"] = parent
                    console = getattr(cfg, "console", None)
                    if console:
                        console.challenge(hello)
                        expected["expires"] = hello["expires"]
                        require(type(hello["expires"]) is int and 0 < hello["expires"] - time.time() <= 86460,
                                "Expired maintenance challenge")
                    require(hello == expected, "Host and workstation evidence differ. Reconcile before release.")
                    if not console:
                        require(input("Type the code displayed on the host > ").strip() == digest(hello)[:16],
                                "host challenge declined")
                    row, problems = inspect()
                    if action == "audit" and problems == ["writer changed"]:
                        old = receipt(decode((root / ("prior-" + prior["writer"] + ".json")).read_bytes()),
                                      trust, req["name"])
                        require(old["repository"] == row["repository"] and old["item"] == item
                                and old["request"]["id"] == sid and digest(old["request"]["writer"]) == prior["writer"]
                                and proof["request"]["existing"] == row["repository"],
                                "missing previous signed writer receipt")
                        api.approve("Confirm the reviewed writer rotation and carry forward the audit chain?")
                        problems = []
                    require(not problems or prior is None, "inventory drift. Preserve evidence and investigate")
                    if action == "compact":
                        confirm(row)
                        print("A full check runs before compaction and another after it. Deleted data may become unrecoverable.")
                        api.approve(f"Confirm provider acceptance, independent rollback copy, capacity and exclusive access. Irreversibly compact {basename(req)}?")
                        current = reclaim(api, cfg, work, req, data, row,
                                          lambda: snapshot(api, cfg, work, item, req, data, proof, retired), confirm)
                        row["review"] = dict(prior["review"], full_check=current["time"])
                        row.update(last_loss=0, reclaimed=current["time"])
                    else:
                        row["review"] = (interactive_review(row, prior) if review_file is None else
                                         review(review_file, row["archives"], row["pairs"], row["time"]))
                        if prior:
                            released = set(prior["review"]["hold"]) - set(row["review"]["hold"])
                            if released:
                                print("Releasing holds", ", ".join(sorted(released)))
                                api.approve("Release these recovery holds?")
                        print("Operator review", encode(row["review"]).decode())
                        print("Reclaim holds", ", ".join(blockers(row, row["time"])) or "none recorded")
                        api.approve(f"Sign the {action} inventory and review for {req['name']} in {basename(req)}?")
                        current = snapshot(api, cfg, work, item, req, data, proof, retired)
                        require(all(row[k] == v for k, v in current.items() if k != "time"),
                                "inventory or access changed during review")
                    require(history(root, trust, req["id"])[1] == parent, "audit history changed")
                    row.update(time=current["time"], parent=parent, sequence=1 if not prior else prior["sequence"]+1)
                    signing = work / "signingKey.pub"
                    envelope = signed("inventory-v1", row, signing)
                    file = root / f'audit-{row["sequence"]:08}.json'
                    require(not file.exists(), "evidence collision")
                    save(file, envelope)
                    evidence = digest(envelope)
                    print("Preserve inventory and this digest independently:", evidence)
                    acknowledge(reader, writer, hello, evidence, signing, row)

                if hasattr(cfg, "console"):
                    cfg.console.run(req["name"], exchange, ["maintenance", action, sid], sid)
                else:
                    api.relay(cfg, req["name"], exchange)
        except Exception:
            if output is None:
                raise
            emit(f'{req["name"]:<{width}}  {req["id"][:12]}  unavailable or inconsistent. Inspect receipt and access.')
            return output.getvalue(), True

    if action in ("status", "maintenance"):
        with ThreadPoolExecutor(max_workers=4) as pool:
            for report, problem in pool.map(process, records):
                print(report, end="")
                failed |= problem
    else:
        for record in records:
            process(record)
    require(not failed, "audit required. No baseline was changed")
