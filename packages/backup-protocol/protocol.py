"""Shared operations for one interactive backup enrollment. No network listener."""
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile
import time
import threading

LIMIT = 262144
NAMESPACE = "incus-lab.backup-enrollment.v1"


class Refused(Exception):
    """Only fixed, secret-free messages may be displayed."""


def require(condition, message):
    if not condition:
        raise Refused(message)


def fields(obj, names):
    require(type(obj) is dict and set(obj) == set(names.split()), "unexpected message fields")
    return obj


def match(pattern, value):
    require(type(value) is str and re.fullmatch(pattern, value), "invalid enrollment field")
    return value


def name(value):
    return match(r"[a-zA-Z0-9_][a-zA-Z0-9_-]{0,62}", value)


def hexid(value, size=64):
    return match("[a-f0-9]{%d}" % size, value)


def public(value):
    return match(r"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI[A-Za-z0-9+/]{43}", value)


def endpoint(value):
    match(r"[A-Za-z0-9_][A-Za-z0-9_-]*@[a-zA-Z0-9][a-zA-Z0-9.-]*", value)
    return value.split("@")[1]


def validate_trust(t):
    fields(t, "host storage pin23 pin22 signer vault")
    name(t["host"])
    endpoint(t["storage"])
    match("[a-z0-9]{26}", t["vault"])
    for key in ("signer", "pin23"):
        public(t[key])
    match(r"(ssh-ed25519|ssh-rsa) [A-Za-z0-9+/=]{68,1024}", t["pin22"])
    return t


def validate_request(req, trust, service):
    fields(req, "v trust name id writer revision image kind source operation challenge expires existing")
    require(type(req["v"]) is int and req["v"] == 1 and req["trust"] == trust
            and name(req["name"]) == service, "wrong profile, protocol or service")
    hexid(req["id"], 32)
    public(req["writer"])
    require(req["writer"] not in trust.values(), "writer identity reused")
    name(req["kind"])
    match(r"[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+", req["source"])
    match(r"(?:[a-f0-9]{40}|[a-f0-9]{64})", req["revision"])
    for key in ("image", "operation", "challenge"):
        hexid(req[key])
    if req["existing"] is not None:
        hexid(req["existing"])
    require(type(req["expires"]) is int, "invalid expiry")


def lifetime(req):
    # A pilot adoption includes a full read of potentially multi-TB data.
    return 86400 if req.get("existing") else 1800


def fresh(req):
    require(0 < req["expires"] - time.time() <= lifetime(req) + 60, "enrollment expired. Restart the wizard")


def basename(req):
    return name(req["name"]) + "-" + hexid(req["id"], 32)[:12]


def url(req):
    return "ssh://" + req["trust"]["storage"] + ":23/./borg/" + basename(req)


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate field")
    return result


def decode(data):
    return json.loads(data, object_pairs_hook=unique)


def receive(stream):
    data = stream.readline(LIMIT + 1)
    require(data.endswith(b"\n") and len(data) <= LIMIT, "interrupted or oversized message")
    obj = decode(data)
    require(encode(obj) + b"\n" == data, "noncanonical message")
    return obj


def send(stream, obj):
    data = encode(obj) + b"\n"
    require(len(data) <= LIMIT, "message too large")
    stream.write(data)
    stream.flush()


def save(path, value):
    # Only non-secret protocol metadata is persisted this way.
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
        f.write(encode(value))
        f.flush()
        os.fsync(f.fileno())
    os.replace(f.name, path)
    fd = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def run(args, *, data=b"", env=None, pass_fds=(), timeout=120, limit=LIMIT):
    # Neither diagnostics nor a failed child's output can be forwarded to a peer.
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, env=env, pass_fds=pass_fds) as child:
        try:
            timer = threading.Timer(timeout, child.kill)
            timer.start()
            child.stdin.write(data)
            child.stdin.close()
            output = child.stdout.read(limit + 1)
            require(len(output) <= limit, "subprocess output too large")
            require(child.wait() == 0, Path(args[0]).name + (" " + args[1] if args[0] == "borg" else "") + " operation failed")
            return output
        finally:
            timer.cancel()
            if child.poll() is None:
                child.kill()


def signed(purpose, body, key):
    msg = dict(purpose=purpose, body=body)
    signature = run(["ssh-keygen", "-Y", "sign", "-n", NAMESPACE, "-f", key, "-"],
                    data=encode(msg)).decode()
    return dict(message=msg, signature=signature)


def verify(envelope, purpose, signer):
    fields(envelope, "message signature")
    msg = fields(envelope["message"], "purpose body")
    require(msg["purpose"] == purpose, "wrong signature purpose")
    with tempfile.TemporaryDirectory() as d:
        allowed = Path(d) / "allowed"
        allowed.write_text("administrator " + public(signer) + "\n")
        sig = Path(d) / "sig"
        sig.write_text(envelope["signature"])
        run(["ssh-keygen", "-Y", "verify", "-f", allowed, "-I", "administrator",
             "-n", NAMESPACE, "-s", sig], data=encode(msg))
    return msg["body"]


def receipt(envelope, trust, service):
    body = verify(envelope, "receipt", trust["signer"])
    fields(body, "request repository archive before after item issued recipient")
    req = body["request"]
    validate_request(req, trust, service)
    match("age1pq1[a-z0-9]{1952}", body["recipient"])
    hexid(body["repository"])
    require(req["existing"] in (None, body["repository"]), "adoption identity mismatch")
    hexid(body["archive"])
    match("[a-z0-9]{26}", body["item"])
    require(all(type(body[k]) is int for k in ("issued", "before", "after"))
            and -1 <= body["before"] < body["after"]
            and req["expires"] - lifetime(req) - 60 <= body["issued"] <= req["expires"],
            "invalid transaction or receipt time")
    return body


def ssh(key, pins, port, agent=False):
    cmd = ["ssh", "-F", "/dev/null", "-T", "-p", str(port), "-i", str(key),
           "-oIdentitiesOnly=yes", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
           "-oUserKnownHostsFile=" + str(pins), "-oGlobalKnownHostsFile=/dev/null",
           "-oForwardAgent=no", "-oClearAllForwardings=yes", "-oControlMaster=no",
           "-oControlPath=none", "-oUpdateHostKeys=no", "-oConnectTimeout=12",
           "-oServerAliveInterval=15", "-oServerAliveCountMax=3"]
    if not agent:
        cmd.append("-oIdentityAgent=none")
    return cmd


def known(trust, port):
    host = endpoint(trust["storage"])
    address = host if port == 22 else f"[{host}]:{port}"
    return f"{address} {trust['pin' + str(port)]}\n"


def borg(base, transport, password, *args, data=b"", limit=LIMIT, executable="borg", timeout=600):
    # Feed the passphrase once via an inherited pipe, independent of stdin.
    match("[a-f0-9]{64}", password)
    r, w = os.pipe()
    try:
        with os.fdopen(w, "wb") as pw:
            pw.write(password.encode() + b"\n")
        env = dict(PATH=os.environ["PATH"], HOME=str(base), BORG_BASE_DIR=str(base),
                   BORG_PASSPHRASE_FD=str(r), LANG="C", BORG_REMOTE_PATH="borg-1.4")
        if transport:
            env["BORG_RSH"] = shlex.join(transport)
            if "-oIdentityAgent=none" not in transport and "SSH_AUTH_SOCK" in os.environ:
                env["SSH_AUTH_SOCK"] = os.environ["SSH_AUTH_SOCK"]
        return run([executable, *args], env=env, data=data, pass_fds=(r,), limit=limit, timeout=timeout)
    finally:
        os.close(r)


def inventory(call, target, expected=None):
    info = decode(call("list", "--json", "--consider-checkpoints", target, limit=8388608))
    repo = hexid(info["repository"]["id"])
    require(expected is None or repo == expected, "repository identity mismatch")
    archives = {a["name"]: hexid(a["id"]) for a in info["archives"]}
    require(len(archives) == len(info["archives"]), "ambiguous archive names")
    return repo, archives


def probe(req):
    return "enroll-" + req["operation"]


def payload(req):
    return hashlib.sha256(("enroll-v1/" + req["operation"]).encode()).digest()


def entrypoint(main):
    os.umask(0o077)
    try:
        main()
    except Refused as error:
        raise SystemExit(str(error))
    except (Exception, KeyboardInterrupt) as error:
        raise SystemExit("Enrollment interrupted (" + type(error).__name__ + "). Inspect and resume.")
