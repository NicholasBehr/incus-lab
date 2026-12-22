"""Disposable workstation feasibility test. No user-supplied repository URLs."""
import argparse
import configparser
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile


def run(*args, data=b"", env=None):
    result = subprocess.run(args, input=data, capture_output=True, env=env, timeout=90)
    if result.returncode:
        # Diagnostics from Borg or the vault could contain sensitive output.
        raise RuntimeError(f"{Path(args[0]).name} {args[1]} failed")
    return result.stdout


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def escrow(vault, payload):
    """Reopen by ID and archive only the synthetic item we just created."""
    if not vault:
        print("Escrow           simulated with a JSON round trip")
        return json.loads(json.dumps(payload))
    require(re.fullmatch("[a-z0-9]{26}", vault), "expected an explicit test vault ID")
    title = "backup-admin synthetic drill " + secrets.token_hex(10)
    print(f"Creating {title} in test vault {vault}", flush=True)
    template = dict(title=title, category="SECURE_NOTE", fields=[
        dict(id="probe", label="probe", type="CONCEALED", value=json.dumps(payload))
    ])
    # If the reply is lost, do not retry or delete an item chosen by title.
    created = json.loads(run("op", "item", "create", "-", "--vault", vault,
                             "--format=json", data=json.dumps(template).encode()))
    item = created["id"]
    require(created["vault"]["id"] == vault and created["title"] == title
            and re.fullmatch("[a-z0-9]{26}", item), "unexpected test item identity")
    try:
        saved = json.loads(run("op", "item", "get", item, "--vault", vault, "--format=json"))
        require(saved["id"] == item and saved["vault"]["id"] == vault
                and saved["title"] == title, "vault readback mismatch")
        field, = [f for f in saved["fields"] if f["label"] == "probe"]
        return json.loads(field["value"])
    finally:
        run("op", "item", "delete", item, "--archive", "--vault", vault)
        print("Escrow           synthetic test item archived")


def drill(root, vault):
    # Keep inherited credentials, user caches and SSH configuration out of Borg.
    env = dict(PATH=os.environ["PATH"], HOME=str(root), LANG="C", BORG_BASE_DIR=str(root / "writer"))
    repo = root / "repo"
    url = "ssh://fixture.invalid" + str(repo)
    # A local forced server exercises RPC without sshd, DNS or network access.
    # Discard SSH arguments after the five fixed server arguments.
    env["BORG_RSH"] = shlex.join([
        sys.executable, "-IS", "-c", "import os,sys; os.execv(sys.argv[1],sys.argv[1:6])",
        shutil.which("borg"), "serve", "--append-only", "--restrict-to-repository", str(repo)
    ])
    password = root / "password"
    password.write_text(secrets.token_hex(32))
    env["BORG_PASSCOMMAND"] = shlex.join(["cat", str(password)])
    run("borg", "init", "--encryption=repokey-blake2", url, env=env)
    log = repo / "transactions"
    before = log.read_bytes() if log.exists() else b""
    probe = secrets.token_bytes(16384)
    run("borg", "create", "--stdin-name", "probe", url + "::probe", "-", data=probe, env=env)
    after = log.read_bytes()
    require(after.startswith(before) and re.match(rb"transaction [0-9]+,", after[len(before):]),
            "missing append-only transaction")
    print("Borg             fresh append-only transaction observed")
    # Simulate losing the create reply. Reopen and reconcile instead of re-creating.
    inventory = json.loads(run("borg", "list", "--json", url, env=env))
    archive, = inventory["archives"]
    require(archive["name"] == "probe", "unexpected archive")
    expected = inventory["repository"]["id"]
    run("borg", "key", "export", url, str(root / "export"), env=env)
    payload = dict(repo=expected, key=(root / "export").read_text(), password=password.read_text())
    saved = escrow(vault, payload)
    require(saved == payload, "escrow mismatch")
    # Force use of the exported key. Never alter the source repository.
    copy = root / "restore"
    shutil.copytree(repo, copy)
    config = configparser.ConfigParser(interpolation=None)
    config.read(copy / "config")
    require(config.remove_option("repository", "key"), "missing repokey")
    with (copy / "config").open("w") as f:
        config.write(f)
    (root / "recovered-key").write_text(saved["key"])
    (root / "recovered-password").write_text(saved["password"])
    reader = dict(PATH=env["PATH"], HOME=str(root / "reader"), BORG_BASE_DIR=str(root / "reader"),
                  BORG_PASSCOMMAND=shlex.join(["cat", str(root / "recovered-password")]))
    run("borg", "key", "import", str(copy), str(root / "recovered-key"), env=reader)
    recovered = json.loads(run("borg", "list", "--json", str(copy), env=reader))
    require(recovered["repository"]["id"] == expected and
            [a["id"] for a in recovered["archives"]] == [archive["id"]], "identity mismatch")
    data = run("borg", "extract", "--stdout", str(copy) + "::probe", "probe", env=reader)
    require(data == probe, "recovery mismatch")
    print("Recovery         fresh client, imported key, archive ID and bytes verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(prog="backup-admin self-test", allow_abbrev=False)
    parser.add_argument("--test-vault", metavar="VAULT_ID")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        with tempfile.TemporaryDirectory(prefix="backup-admin-") as directory:
            drill(Path(directory), args.test_vault)
    except RuntimeError as error:
        sys.exit(str(error))
    except Exception as error:
        sys.exit("Drill interrupted (" + type(error).__name__ + "). Check any announced test item.")
