"""Test the real Incus API and certificate integration in a disposable VM.

Tailscale certificate issuance and Serve are stubbed: this verifies local
integration/failure handling, not the external tailnet or its control plane.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def run(*args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kwargs).stdout


with tempfile.TemporaryDirectory(prefix="incus-management-") as directory:
    root = Path(directory)
    bin_dir = root / "bin"
    bin_dir.mkdir()
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    real_incus = shutil.which("incus")
    for name in ["server1", "server2", "client"]:
        run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=" + name, "-addext", "subjectAltName=IP:127.0.0.1",
            "-keyout", str(root / (name + ".key")), "-out", str(root / (name + ".crt")))
    run(real_incus, "config", "set", "core.https_address", "127.0.0.1:8443")
    run(real_incus, "admin", "update-certificate", "--force-local",
        str(root / "server1.crt"), str(root / "server1.key"))

    def request(authenticated):
        args = ["curl", "--silent", "--show-error", "--cacert", str(root / "server1.crt")]
        if authenticated:
            args += ["--cert", str(root / "client.crt"), "--key", str(root / "client.key")]
        return json.loads(run(*args, "https://127.0.0.1:8443/1.0/instances"))

    assert request(False)["error_code"] == 403
    run(real_incus, "config", "trust", "add-certificate", str(root / "client.crt"), "--name=management-test")
    assert request(True)["status_code"] == 200
    print("PASS untrusted API denied; trusted client accepted", flush=True)

    (bin_dir / "tailscale").write_text('''#!/bin/sh
set -eu
case "$1" in
 status) printf '%s\\n' '{"BackendState":"Running","Self":{"DNSName":"test.example.ts.net."}}' ;;
 cert)
   test ! -e "$TEST_ROOT/fail-issuance" || exit 1
   cp "$TEST_ROOT/candidate.crt" "$RUNTIME_DIRECTORY/server.crt"
   cp "$TEST_ROOT/candidate.key" "$RUNTIME_DIRECTORY/server.key"
   ;;
 serve) printf '%s\\n' "$*" >> "$TEST_ROOT/serve.log" ;;
 *) exit 1 ;;
esac
''')
    (bin_dir / "incus").write_text('''#!/bin/sh
set -eu
printf '%s\\n' "$*" >> "$TEST_ROOT/incus.log"
exec "$INCUS_REAL" "$@"
''')
    for script in bin_dir.iterdir():
        script.chmod(0o700)
    env = dict(os.environ, TEST_ROOT=str(root), INCUS_REAL=real_incus,
               RUNTIME_DIRECTORY=str(runtime), PATH=str(bin_dir) + ":" + os.environ["PATH"])

    def integration(success=True):
        result = subprocess.run(["bash", sys.argv[1]], env=env, capture_output=True, text=True)
        assert (result.returncode == 0) == success, result.stderr

    for suffix in ["crt", "key"]:
        shutil.copyfile(root / ("server1." + suffix), root / ("candidate." + suffix))
    integration()
    assert not (root / "incus.log").exists()
    assert not (root / "serve.log").exists(), "certificate renewal must not configure Serve"
    print("PASS unchanged certificate avoids replacement; Serve remains owned by the shared module", flush=True)
    for suffix in ["crt", "key"]:
        shutil.copyfile(root / ("server2." + suffix), root / ("candidate." + suffix))
    integration()
    assert Path("/var/lib/incus/server.crt").read_bytes() == (root / "server2.crt").read_bytes()
    assert len((root / "incus.log").read_text().splitlines()) == 1
    result = json.loads(run("curl", "--silent", "--show-error", "--cacert", str(root / "server2.crt"),
                           "--cert", str(root / "client.crt"), "--key", str(root / "client.key"),
                           "https://127.0.0.1:8443/1.0/instances"))
    assert result["status_code"] == 200
    print("PASS live certificate rotation retains client trust", flush=True)
    (root / "fail-issuance").touch()
    before = Path("/var/lib/incus/server.crt").read_bytes()
    integration(False)
    assert Path("/var/lib/incus/server.crt").read_bytes() == before
    assert len((root / "incus.log").read_text().splitlines()) == 1
    print("PASS failed issuance preserves active certificate", flush=True)
    (root / "fail-issuance").unlink()
    (root / "candidate.crt").write_text("invalid certificate")
    integration(False)
    assert Path("/var/lib/incus/server.crt").read_bytes() == before
    print("PASS invalid replacement rejected without changing active certificate", flush=True)
