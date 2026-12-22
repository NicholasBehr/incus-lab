"""Independent version-one message fixtures, only for synthetic loopback drills."""
import json
from pathlib import Path
import subprocess
import tempfile

namespace = "incus-lab.backup-enrollment.v1"


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def run(args, data=b""):
    return subprocess.run(args, input=data, capture_output=True, check=True).stdout


def signed(purpose, body, key):
    message = dict(purpose=purpose, body=body)
    signature = run(["ssh-keygen", "-Y", "sign", "-n", namespace, "-f", key, "-"], encode(message))
    return dict(message=message, signature=signature.decode())


def verify(envelope, purpose, public):
    message = envelope["message"]
    assert message["purpose"] == purpose
    with tempfile.TemporaryDirectory() as temp:
        allowed = Path(temp) / "allowed"
        signature = Path(temp) / "signature"
        allowed.write_text("lab " + public + "\n")
        signature.write_text(envelope["signature"])
        run(["ssh-keygen", "-Y", "verify", "-n", namespace, "-I", "lab",
             "-f", allowed, "-s", signature], encode(message))
    return message["body"]
