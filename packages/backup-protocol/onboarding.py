"""Interactive public profile bootstrap. No private key export or automatic trust."""
import json
import os
from pathlib import Path
import re
import subprocess

from protocol import (Refused, decode, endpoint, match, name, public, require,
                      run, validate_trust)


def terminal():
    import sys
    require(sys.stdin.isatty() and sys.stdout.isatty(), "private interactive terminal required")
    require(not any(os.environ.get(k) for k in ("OP_SERVICE_ACCOUNT_TOKEN", "OP_CONNECT_TOKEN")),
            "use an interactive 1Password desktop session")


def agent():
    if not os.environ.get("SSH_AUTH_SOCK"):
        for path in ("Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock",
                     ".1password/agent.sock"):
            candidate = Path.home() / path
            if candidate.is_socket():
                os.environ["SSH_AUTH_SOCK"] = str(candidate)
                break


def choose(label, rows, field):
    require(rows, "No matching " + label + " entries. Check the selected account and vault.")
    print(label)
    for number, row in enumerate(rows, 1):
        # Vault labels are untrusted terminal input. Show IDs for duplicates.
        title = "".join(c if c.isprintable() else "?" for c in row[field])
        extra = "" if field == "id" else row["id"]
        print(f"  {number:2}  {title[:64]}  {extra}")
    while True:
        choice = input("Select a number or Enter to cancel > ").strip()
        require(choice, "Cancelled.")
        if re.fullmatch("[1-9][0-9]{0,6}", choice) and int(choice) <= len(rows):
            return rows[int(choice)-1]
        print("Choose a listed number.")


def fingerprint(key):
    return run(["ssh-keygen", "-E", "sha256", "-lf", "-"],
               data=(key+"\n").encode()).decode().split()[1]


def provider_pin(host, port, approve):
    kinds = "rsa" if port == 22 else "ed25519"
    keys = set()
    for line in run(["ssh-keyscan", "-T", "10", "-p", str(port), "-t", kinds, host]).decode().splitlines():
        fields = line.split()
        if len(fields) == 3 and not line.startswith("#"):
            keys.add(" ".join(fields[1:]))
    require(len(keys) == 1, "Missing or inconsistent provider SSH host keys.")
    key = keys.pop()
    match(("ssh-rsa " if port == 22 else "ssh-ed25519 ") + "[A-Za-z0-9+/=]+", key)
    print(f"Storage host  {host} port {port}  {kinds}  {fingerprint(key)}")
    approve("Compare this fingerprint with the provider's independent publication. Exact match?")
    return key


def check_relay(address, host):
    # Leave stderr visible for Tailscale's interactive login URL.
    answer = subprocess.run(["tailscale", "ssh", "admin@" + address,
                             "id -un && hostname -s && test -x /run/current-system/sw/bin/backup-enroll-relay"],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=180)
    require(answer.returncode == 0 and answer.stdout.splitlines() == [b"admin",host.encode()],
            "Check the Tailscale destination, logical hostname and installed relay.")


DOCUMENT = "backup-admin-profile.json"


def profile_json(cfg):
    # The in-memory workstation config also contains a derived signingKey.
    profile = {key: cfg[key] for key in ("hostAddress", "storageKey", "maintenanceItem", "trust")}
    return (json.dumps(profile, indent=2, sort_keys=True) + "\n").encode()


def escrow_profile(cfg):
    vault = cfg["trust"]["vault"]
    payload = profile_json(cfg)

    def find():
        items = decode(run(["op", "item", "list", "--vault", vault, "--format=json"],
                           limit=8388608))
        matches = [item for item in items if item["title"] == DOCUMENT]
        require(len(matches) <= 1, "Multiple profile items. Reconcile them in 1Password.")
        if not matches:
            return None
        item = matches[0]
        require(item["vault"]["id"] == vault and item["category"] == "DOCUMENT",
                "Profile name is occupied by an unexpected item. Nothing overwritten.")
        return match("[a-z0-9]{26}", item["id"])

    item_id = find()
    if item_id is None:
        run(["op", "document", "create", "-", "--vault", vault, "--title", DOCUMENT,
             "--file-name", DOCUMENT], data=payload)
        item_id = find()
        require(item_id, "Document not yet visible. Check 1Password before retrying.")
    saved = run(["op", "document", "get", item_id, "--vault", vault])
    require(decode(saved) == decode(payload),
            "The 1Password document differs from this profile. Nothing overwritten.")
    print(f"Verified {DOCUMENT} in vault {vault} by independent readback.")


def save_profile(path, cfg):
    require(not path.exists(), "Profile already exists. Choose a different path.")
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    # Publish atomically, with no possibility of replacing another profile.
    import tempfile
    with tempfile.NamedTemporaryFile(dir=path.parent) as tmp:
        tmp.write(profile_json(cfg))
        tmp.flush()
        os.fsync(tmp.fileno())
        try:
            os.link(tmp.name, path)
        except FileExistsError:
            raise Refused("Profile already exists. Choose a different path.") from None


def setup(api, path, work):
    terminal()
    require(not path.exists(), "Profile already exists. Use init with a new path to review a change.")
    agent()
    print("1/4  Choose a recovery vault and two distinct Ed25519 SSH Key items.")
    print("Create the keys in 1Password first and enable them for its SSH agent.")
    vaults = decode(run(["op", "vault", "list", "--format=json"], limit=8388608))
    for row in vaults:
        match("[a-z0-9]{26}", row["id"])
    vault = choose("Recovery vault", vaults, "name")["id"]
    items = decode(run(["op", "item", "list", "--vault", vault, "--format=json"], limit=8388608))
    keys = [r for r in items if r.get("category") == "SSH_KEY"]
    for row in keys:
        match("[a-z0-9]{26}", row["id"])
    identities = []
    for role in ("Storage administrator", "Receipt signer"):
        item = choose(role, keys, "title")["id"]
        keys = [k for k in keys if k["id"] != item]
        value = run(["op", "read", f"op://{vault}/{item}/public key"]).decode().strip()
        require(len(value.splitlines()) == 1, "Invalid public key field.")
        key = public(" ".join(value.split()[:2]))
        print(role, fingerprint(key))
        identities.append((item, key))
    (storage_item, storage_key), (_, signer) = identities
    require(storage_key != signer, "Use different storage and signing keys.")
    api.approve("Checked both identities against your independently trusted records?")
    api.select_keys(dict(trust=dict(vault=vault), storageKey=storage_key,
                         maintenanceItem=storage_item, signingKey=signer), work)
    print("2/4  Configure the destination. The logical hostname stays stable across host loss.")
    logical = name(input("Logical Incus hostname > ").strip())
    address = match("[A-Za-z0-9][A-Za-z0-9.-]*", input("Tailscale destination > ").strip())
    storage = input("Storage Box login (user@host) > ").strip()
    host = endpoint(storage)
    print("3/4  Verify both provider keys before authorizing SSH access.")
    trust = validate_trust(dict(host=logical, storage=storage, vault=vault, signer=signer,
                                pin22=provider_pin(host,22,api.approve),
                                pin23=provider_pin(host,23,api.approve)))
    cfg = dict(hostAddress=address, storageKey=storage_key, maintenanceItem=storage_item, trust=trust)
    pins = work/"known_hosts"
    pins.write_text(api.known(trust,23))
    transport = api.ssh(work/"storageKey.pub",pins,23,agent=True)
    require(run(transport+[storage,"pwd"]).strip() == b"/home","Unexpected Storage Box login root.")
    print("4/4  Public NixOS trust settings. Review before installation.")
    print("services.incusBackup.perInstance.enrollment.trust = {")
    for field, value in trust.items():
        print(f'  {field} = "{value}";')
    print("};")
    if input("Check Tailscale SSH now (requires installed relay)? [y/N] > ").strip().lower() in ("y","yes"):
        check_relay(address, logical)
    else:
        print("Relay unchecked. Verify it after installing the trust configuration.")
    api.approve(f"Save the public profile for {logical} at {path} and in 1Password vault {vault} as {DOCUMENT}?")
    save_profile(path, cfg)
    print("Saved local profile.", path)
    try:
        escrow_profile(cfg)
    except (Exception, KeyboardInterrupt):
        print("Local profile retained. Check the vault before retrying with backup-admin profile escrow [PROFILE.json].")
        raise
    print("Use backup-admin check-profile after installing the relay.")
    if input("Is this a disposable test vault, and should I create, read and archive a synthetic item? [y/N] > ").strip().lower() in ("y","yes"):
        subprocess.run([os.environ["BACKUP_ADMIN_BINARY"],"self-test","--test-vault",vault],check=True)


def pending(address):
    result = subprocess.run(["tailscale", "ssh", "admin@" + address,
                             "/run/current-system/sw/bin/backup-enroll-relay", "--list"],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=180)
    require(result.returncode == 0, "Could not list active host sessions. Supply the service name.")
    services = sorted({name(line) for line in result.stdout.decode().splitlines()})
    require(services, "No active sessions. Start enrollment on the host first.")
    print("Choose the enrollment session you started on the host.")
    return choose("Active host sessions", [{"name":s,"id":s} for s in services], "id")["id"]
