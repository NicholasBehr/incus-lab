"""Deployment frontend. Only the host reads Incus or runs lifecycle workers."""

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from protocol import Refused, hexid, match, name, require

HELP = """deploy  •  Production service lifecycle

Inspect and import
  status [NAME] [--json | --details]   health NAME
  images [KIND] [--json]               sync    import RUN_ID [KIND]

Provision and retire
  create [NAME [IMAGE]] [--plan]       remove NAME [--id SERVICE_ID] [--plan]
  setup NAME [CREDENTIAL | --admin]    resume NAME    cancel-reservation NAME [--plan]

Change a root
  upgrade NAME [VERSION] [--plan | --detach]
  upgrade --all [--plan | --detach]
  jobs    follow JOB

Use the workstation for creation, escrow, Immich setup --admin and retirement.
Use backup restore NAME for a matching root and data, backup recover-host after host loss.
IMAGE is an alias or full fingerprint. Create defaults to NAME-latest.
Upgrade selects newer verified releases, including required intermediate versions.
Each step takes a safety backup and checks health. Failure stops the batch.
Keep the terminal connected during provisioning, setup, restore and removal."""


def validate(args):
    require(args, HELP)
    action, *tail = args
    flags = {
        "status": ("--json", "--details"),
        "images": ("--json",),
        "upgrade": ("--plan", "--detach"),
        "remove": ("--plan",),
        "cancel-reservation": ("--plan",),
    }
    if tail and tail[-1] in flags.get(action, ()):
        tail.pop()
    if action in ("status", "images") and len(tail) <= 1:
        if tail:
            name(tail[0])
    elif action in ("sync", "jobs") and not tail:
        return
    elif action == "follow" and len(tail) == 1:
        hexid(tail[0], 16)
    elif action == "import" and len(tail) in (1, 2):
        match("[0-9]{1,24}", tail[0])
        if len(tail) == 2:
            name(tail[1])
    elif action == "upgrade" and len(tail) == 1:
        if tail[0] != "--all":
            name(tail[0])
    elif action == "upgrade" and len(tail) == 2:
        name(tail[0])
        version(tail[1])
    elif action == "remove" and len(tail) in (1, 2):
        name(tail[0])
        if len(tail) == 2:
            hexid(tail[1], 32)
        else:
            require("--plan" in args, "Start removal on the workstation.")
    elif action in ("health", "cancel-reservation", "resume", "bootstrap") and len(tail) == 1:
        name(tail[0])
    elif action == "setup" and len(tail) in (1, 2):
        for v in tail:
            name(v)
    else:
        raise Refused(HELP)


def workstation(ui, cfg, args):
    ui.onboarding.terminal()
    action, *tail = args
    if action == "create":
        plan = tail[-1:] == ["--plan"]
        if plan:
            tail.pop()
        require(len(tail) <= 2, HELP)
        if not tail:
            kind = name(input("Service kind > ").strip())
            tail = [
                name(input(f"Instance name [{kind}] > ").strip() or kind),
                input(f"Image [{kind}-latest] > ").strip() or kind + "-latest",
            ]
        service = name(tail[0])
        if len(tail) == 1:
            tail.append(service + "-latest")
        host = ["deploy", "create", *tail]
        if plan:
            return ui.remote(cfg, [*host, "--plan"])
    elif action == "resume" and len(tail) == 1:
        service = name(tail[0])
        host = ["deploy", "resume", service]
    elif action == "remove" and len(tail) == 4 and tail[1] == "--id" and tail[-1] == "--plan":
        return ui.remote(cfg, ["fleet", "remove", name(tail[0]), hexid(tail[2], 32), "--plan"])
    elif action == "remove" and "--plan" not in tail:
        require(len(tail) == 1 or (len(tail) == 3 and tail[1] == "--id"), HELP)
        service = name(tail[0])
    elif action == "setup" and len(tail) == 2 and tail[1] == "--admin":
        return bootstrap(ui, cfg, name(tail[0]))
    else:
        return ui.remote(cfg, ["fleet", *args])
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        if action != "resume":
            ui.onboarding.agent()
            ui.api.select_keys(cfg, work)
        cfg.console = ui.Console(cfg, work, [])
        if action == "remove":
            sid = hexid(tail[-1], 32) if len(tail) == 3 else ui.resolve(cfg, service)
            item, req, data = ui.api.vault_records(cfg, sid)[0]
            root = Path.home() / ".local/state/backup-admin" / cfg["trust"]["host"] / sid
            proof = ui.receipt(ui.decode((root / "receipt.json").read_bytes()), cfg["trust"], service)
            require(
                req["name"] == service
                and proof["request"]["id"] == sid
                and proof["item"] == item
                and proof["repository"] == data["repository"],
                "Escrow, receipt and service identity differ",
            )
            print(
                f"Retiring {service}  {sid}. If interrupted after removal, run backup revoke-writer {sid}",
                flush=True,
            )
            ui.remote(cfg, ["fleet", "remove", service, sid])
            return ui.maintenance.operate(ui.api, cfg, work, "revoked", sid, None)

        def exchange(reader, writer):
            # Only a reservation still awaiting escrow needs administrator keys.
            if action == "resume":
                ui.onboarding.agent()
                ui.api.select_keys(cfg, work)
            ui.api.session(reader, writer, cfg, service, work)

        try:
            cfg.console.run(service, exchange, host)
        except SystemExit as result:
            if result.code != 3:
                raise
            if input(f"Open credential setup for {service} now? [y/N] > ").lower() not in ("y", "yes"):
                raise
            ui.remote(cfg, ["fleet", "setup", service])


INCUS = ["incus", "--force-local", "--project", "prod"]
DEPLOY = "/run/current-system/sw/bin/deploy-guest"


def read(args):
    result = subprocess.run(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, check=False)
    require(result.returncode == 0, f"Cannot read {args[0]} inventory")
    return json.loads(result.stdout)


def version(v):
    match(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", v)
    return tuple(map(int, v.split(".")))


def releases(images, repository):
    result = {}
    for image in images:
        p = image.get("properties") or {}
        if (
            p.get("user.service.repository") != repository
            or image["cached"]
            or image["auto_update"]
            or image["expires_at"] != "0001-01-01T00:00:00Z"
            or not any(
                re.fullmatch(r"user\.service\.artifact-[0-9]+", k) and v == "verified"
                for k, v in p.items()
            )
        ):
            continue
        kind = name(p["user.service.kind"])
        v = p["user.service.version"]
        fp = hexid(image["fingerprint"])
        match(r"[0-9a-f]{40}(?:[0-9a-f]{24})?", p["user.service.revision"])
        key = kind, version(v)
        require(key not in result, "Conflicting verified releases. Inspect image history.")
        result[key] = {"kind": kind, "version": v, "image": fp, "revision": p["user.service.revision"]}
    return [result[k] for k in sorted(result, reverse=True)]


def catalog():
    repo = json.loads(Path("/etc/deploy-guest.json").read_bytes())["repository"]
    return releases(read([*INCUS, "image", "list", "--format=json"]), repo)


def live():
    return {v["name"]: v for v in read([*INCUS, "list", "--format=json"])}


def inventory(selected=(), images=None):
    rows = read([DEPLOY, "status", "prod", *selected, "--json"])["services"]
    if images is None:
        images = catalog()
    instances = live()
    require(not selected or len(rows) == 1, "Unknown deployment")
    for row in rows:
        # Incus can return a partial entry while the instance is rebuilding.
        # Without a root identity there is no safe upgrade target.
        props = instances.get(row["name"], {}).get("config") or {}
        kind = props.get("user.service.kind")
        target = next((i for i in images if i["kind"] == kind), None)
        current = props.get("volatile.base_image")
        installed = next((i for i in images if i["image"] == current and i["kind"] == kind), None)
        v = installed["version"] if installed else row.get("version")
        newer = bool(
            current
            and target
            and v
            and version(target["version"]) > version(v)
            and target["image"] != current
        )
        row.update(
            kind=kind,
            current=v,
            available=target and target["version"],
            upgrade=target["image"] if newer else None,
            root=current,
        )
    return rows


def next_action(row):
    phase = row["phase"]
    if phase == "protected":
        return "upgrade" if row["upgrade"] and row["instance"] == "Running" else "-"
    if phase == "escrow" and row["instance"]:
        return "backup enroll"
    return {
        "escrow": "resume",
        "enroll": "backup enroll",
        "provision": "resume",
        "capture": "resume",
        "restore": "backup restore",
        "retired": "-",
        "blocked": "inspect",
    }.get(phase, "inspect")


def table(rows, columns):
    data = [[str(r.get(k) or "-") for k in columns] for r in rows]
    data.insert(0, [k.upper() for k in columns])
    widths = [max(map(len, col)) for col in zip(*data)]
    for row in data:
        print("  ".join(s.ljust(w) for s, w in zip(row, widths)).rstrip())


def route(service, fp):
    return read([DEPLOY, "upgrade-path", "prod", name(service), hexid(fp)])


def preview(service, step, previous=None):
    env = os.environ.copy()
    if previous:
        env["DEPLOY_PREVIOUS_STEP"] = previous
    proc = subprocess.run(
        [DEPLOY, "upgrade", "prod", service, step["image"], "--plan"],
        stdout=subprocess.PIPE,
        text=True,
        env=env,
        check=False,
    )
    summary, sep, token = proc.stdout.rpartition("Reviewed plan ")
    require(proc.returncode == 0 and sep, f"Upgrade preflight failed for {service}")
    print(summary, end="")
    return hexid(token.strip())


def review(args):
    _, target, *rest = args
    requested = next((v for v in rest if not v.startswith("--")), None)
    plans = []
    images = catalog()
    for row in inventory([] if target == "--all" else [target], images):
        service = name(row["name"])
        fp = row["upgrade"]
        if requested:
            require(
                row["current"] and version(requested) > version(row["current"]),
                "Choose a newer release. Use backup restore to go back with matching data.",
            )
            fp = next(
                (i["image"] for i in images if i["kind"] == row["kind"] and i["version"] == requested),
                None,
            )
            require(fp, "Release unavailable. Check deploy images and import the verified release.")
        if not fp:
            require(
                row["phase"] == "retired" or row["current"] and row["available"],
                f"{service} has no comparable release. Inspect deploy images and status.",
            )
            continue
        require(
            row["phase"] == "protected" and row["instance"] == "Running",
            f"{service} is not running and protected. Inspect deploy status.",
        )
        plan = route(service, fp)
        steps = plan["steps"]
        require(
            plan["from"] == row["root"] and steps[-1]["image"] == fp, "Release changed. Review again."
        )
        print(service, " → ".join([row["current"], *[s["version"] for s in steps]]), flush=True)
        token = preview(service, steps[0])
        for before, step in zip(steps, steps[1:]):
            print(
                f"Then {step['version']}   root {step['image'][:12]}   revision {step['revision'][:12]}"
            )
            old, new = before["spec"], step["spec"]
            for field in (
                "cpu",
                "memory",
                "root_size",
                "volumes",
                "profile",
                "nesting",
                "intel_render",
                "backup",
            ):
                if old.get(field) != new.get(field):
                    print(f"  {field}   {old.get(field)} → {new.get(field)}")
        plans.append([service, plan, token])
    return plans


def batch(path, args):
    plans = json.loads((path / "review").read_bytes())
    require(args[0] == "upgrade" and plans, HELP)
    for service, plan, token in plans:
        steps = plan["steps"]
        for i, step in enumerate(steps):
            fp = hexid(step["image"])
            print(f"Upgrading {name(service)} to {step['version']} ({i + 1}/{len(steps)})", flush=True)
            if i:
                previous = steps[i - 1]["image"]
                require(
                    route(service, steps[-1]["image"])
                    == {**plan, "steps": steps[i:], "from": previous},
                    "Upgrade route changed. Review again.",
                )
                token = preview(service, step, previous)
            result = subprocess.run(
                [DEPLOY, "upgrade", "prod", service, fp, "--yes-resources"],
                env=dict(os.environ, DEPLOY_REVIEWED_PLAN=hexid(token)),
                check=False,
            )
            if result.returncode:
                print(
                    f"Stopped at {service}. Inspect deploy status {service} before continuing.",
                    flush=True,
                )
                return result.returncode
    return 0


def host(g, args, remote):
    action, *tail = args
    flags = [v for v in tail if v.startswith("--") and v != "--all"]
    values = [v for v in tail if v not in flags]
    if action in ("images", "status"):
        if action == "images":
            rows = [i for i in catalog() if not values or i["kind"] == values[0]]
            columns = ["kind", "version", "image"]
        else:
            rows = inventory(values)
            for r in rows:
                r["action"] = next_action(r)
            columns = ["name", "current", "available", "instance", "protection", "action"]
        if "--json" in flags:
            return print(json.dumps(rows, indent=2))
        table(rows, columns)
        if "--details" in flags:
            sys.stdout.flush()
            return execute([DEPLOY, "status", "prod", *tail])
        return
    if action == "upgrade":
        plans = review(args)
        if not plans:
            return print("No newer release available.")
        if "--plan" in flags:
            return
        require(
            sys.stdin.isatty()
            and input(
                f"Back up and upgrade {len(plans)} service(s) sequentially with downtime? [y/N] "
            ).lower()
            in ("yes", "y"),
            "Cancelled.",
        )
        return g.launch(["fleet", *args], plans)
    if action == "remove" and (not flags or len(values) == 2):
        require(remote and len(values) == 2, "Start removal on the workstation.")
        (row,) = inventory(values[:1])
        require(
            row["service_id"] == values[1] and row["signed"] and row["phase"] == "protected",
            "Current service does not match signed enrollment",
        )
        tail = values[:1] + flags
    if action == "resume":
        (row,) = inventory(values)
        require(row["phase"] != "escrow", "Use deploy resume on your trusted workstation for escrow.")
    if action == "setup":
        return setup(g, *values)
    if action == "bootstrap":
        require(remote, "Start bootstrap on the trusted workstation")
        require(destination(values[0])[0] == "immich", "Bootstrap supports Immich only")
        require(
            subprocess.call([DEPLOY, "health", "prod", values[0]]) == 0, "Check service health first"
        )
        return execute([g.RUNNER, "with-lock", "--", g.BIN + "backup", "_bootstrap", values[0]])
    if action == "cancel-reservation":
        action = "cancel"
    require(action in ("sync", "import", "remove", "resume", "health", "cancel"), HELP)
    execute([DEPLOY, action, "prod", *tail])


def execute(command):
    os.execv(command[0], command)


def destination(service):
    item = live().get(service)
    require(
        item
        and item["status"] == "Running"
        and item["ephemeral"] is False
        and (item.get("config") or {}).get("user.service.project") == "prod",
        "Expected a running production service",
    )
    cfg = item["config"]
    return (
        name(cfg["user.service.kind"]),
        match("[0-9a-f-]{36}", cfg["volatile.uuid"]),
        hexid(cfg["volatile.base_image"]),
    )


def guest(service, *args):
    return [*INCUS, "exec", service, "--", "/run/current-system/sw/bin/" + args[0], *args[1:]]


def setup(g, service, credential=None):
    kind, uid, fp = destination(service)
    print(f"Setup   {service}   {kind}   {fp}", flush=True)
    require(sys.stdin.isatty(), "Setup requires an interactive terminal")
    require(subprocess.call([DEPLOY, "health", "prod", service]) == 0, "Check service health first")
    if credential:
        keys = subprocess.check_output(
            guest(service, "enroll-service", "list"), stdin=subprocess.DEVNULL, text=True
        )
        require(credential in keys.splitlines(), "Credential not declared by guest")
    cmd = [g.RUNNER, "with-lock", "--", g.BIN + "backup", "_setup", service, uid, fp]
    if credential:
        cmd.append(credential)
    require(subprocess.call(cmd) == 0, "Inspect guest setup and the lifecycle marker before retrying")
    if subprocess.call(guest(service, "enroll-service", "status")):
        raise SystemExit(3)
    if input(
        "Check health and capture enrolled state now? Running guests briefly stop. [y/N] "
    ).lower() in ("y", "yes"):
        execute([DEPLOY, "resume", "prod", service])
    print(f"Finish with deploy resume {service} to capture enrolled state.")


def configure(service, uid, fp, credential=None):
    kind, current, image = destination(service)
    require((uid, fp) == (current, image), "Guest changed before setup")

    def invoke(*args):
        return subprocess.call(guest(service, *args)) == 0

    result = subprocess.run(
        guest(service, "enroll-service", "list"),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        check=True,
        text=True,
    )
    keys = [name(key) for key in result.stdout.splitlines()]
    require(credential is None or credential in keys, "Credential not declared by guest")
    if credential is None and kind in ("nextcloud", "paperless", "home-assistant"):
        tool = {
            "nextcloud": "nextcloud-occ",
            "paperless": "paperless-manage",
            "home-assistant": "enroll-zigbee2mqtt-admin",
        }[kind]
        if input(f"Run {tool} for a new administrator? [y/N] ").lower() in ("y", "yes"):
            args = {"nextcloud": ["user:add", "--group=admin"], "paperless": ["createsuperuser"]}.get(
                kind, []
            )
            if kind == "nextcloud":
                args.append(name(input("New administrator username > ").strip()))
            require(invoke(tool, *args), "Administrator setup failed")
    for key in [credential] if credential else sorted(keys, key=lambda k: k != "tailscale"):
        if invoke("enroll-service", "status", key):
            continue
        if (
            key == "tailscale"
            and kind == "immich"
            and input(
                "First administrator already verified? Otherwise run deploy setup NAME --admin before enabling access. [y/N] "
            ).lower()
            not in ("y", "yes")
        ):
            return
        if input(f"Enroll {key} on {service}? [y/N] ").lower() in ("y", "yes"):
            require(invoke("enroll-service", "enroll", key), "Credential enrollment failed")
            if key == "tailscale":
                require(
                    invoke(
                        "systemctl", "restart", "service-tailscale-activate", "service-tailscale-serve"
                    )
                    and invoke("tailscale", "serve", "status"),
                    "Inspect Tailscale Serve",
                )


def bootstrap(ui, cfg, service):
    # The SSH PTY may echo and sudo may log input. Only an encrypted packet
    # crosses this terminal. No login material appears in job metadata or argv.
    import base64

    from protocol import encode, run

    email = input("First Immich administrator email > ").strip()
    require("@" in email and len(email) < 255, "Invalid email")
    ref = input("1Password reference for the new Immich password (op://vault/item/password) > ").strip()
    match(r"op://[^/\r\n]+/[^/\r\n]+/password", ref)
    ui.api.approve(f"Create the first Immich administrator {email} on {cfg['hostAddress']}/{service}?")
    session = ui.Console(cfg, None, ["fleet", "bootstrap", service])
    with subprocess.Popen(
        ui.command(cfg, session.args),
        env=ui.environment(),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as proc:
        session.proc = proc
        try:
            event = session.marker()
            require(
                event and event[:2] == ["immich", service] and len(event) == 3,
                "Host declined bootstrap",
            )
            key = match("age1pq1[a-z0-9]{1952}", event[2])
            value = run(["op", "read", "--no-newline", ref], limit=512).decode()
            require(value and "\n" not in value, "Expected a single nonempty password")
            packet = run(
                ["age", "-r", key], data=encode({"name": "admin", "email": email, "password": value})
            )
            message = base64.b64encode(packet)
            require(len(message) < 3800, "Credential too large for terminal")
            proc.stdin.write(message + b"\n")
            proc.stdin.flush()
            require(
                session.marker(False) is None and proc.wait() == 0,
                "Bootstrap incomplete. Check before retrying.",
            )
        finally:
            if proc.poll() is None:
                proc.terminate()


def receive_admin(service):
    import base64
    import termios

    from protocol import run

    kind, uid, fp = destination(service)
    require(kind == "immich", "Bootstrap supports Immich only")
    identity = run(["age-keygen"])
    recipient = run(["age-keygen", "-y"], data=identity).decode().strip()
    saved = termios.tcgetattr(0)
    quiet = saved.copy()
    quiet[3] &= ~termios.ECHO
    try:
        termios.tcsetattr(0, termios.TCSAFLUSH, quiet)
        print("BACKUP/1 immich", service, recipient, flush=True)
        ciphertext = base64.b64decode(sys.stdin.buffer.readline(4096).strip(), validate=True)
    finally:
        termios.tcsetattr(0, termios.TCSADRAIN, saved)
    with tempfile.NamedTemporaryFile(dir="/run") as packet:
        packet.write(ciphertext)
        packet.flush()
        payload = run(["age", "-d", "-i", "-", packet.name], data=identity)
    require(destination(service) == (kind, uid, fp), "Guest changed before delivery")
    response = run(
        guest(service, "curl", "-fsS", "--json", "@-", "http://127.0.0.1:2283/api/auth/admin-sign-up"),
        data=payload,
        timeout=20,
    )
    require(json.loads(response).get("isAdmin") is True, "Immich administrator was not confirmed")
    print(f"Administrator confirmed. Continue with deploy setup {service}.")
