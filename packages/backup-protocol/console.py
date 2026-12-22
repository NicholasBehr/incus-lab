"""One terminal. An interactive sudo session and a separate binary-safe relay."""
import hashlib
import os
from pathlib import Path
import re
import select
import subprocess
import sys
import tempfile
import termios
import time
import tty

sys.path.insert(0, str(Path(__file__).parent))
import authorization
import gateway
import maintenance
import onboarding
import workstation as api
from protocol import (Refused, decode, encode, entrypoint, hexid, name, public,
                      receipt, require)


class Profile(dict):
    """Keep live transport state outside the independently hashed public profile."""


def command(cfg, args):
    gateway.validate(args)
    return ["tailscale", "ssh", "admin@" + cfg["hostAddress"], "-tt", "-a",
            "-oClearAllForwardings=yes", "-oControlPath=none", "-oEscapeChar=none",
            "/run/wrappers/bin/sudo", gateway.BIN + "backup", "_remote",
            name(cfg["trust"]["host"]), *args]


def environment():
    return {k: v for k, v in os.environ.items() if k in ("PATH","HOME","LANG","TERM","USER")}


def remote(cfg, args):
    onboarding.terminal()
    require(subprocess.call(command(cfg, args), env=environment()) == 0,
            "Host command failed. Review the host output above.")


class Console:
    def __init__(self, cfg, work, args):
        self.cfg, self.work, self.args = cfg, work, args
        self.replacement = None
        self.buffer = b""

    def marker(self, interactive=True):
        # Only the host owns terminal input during this loop. Never forward
        # workstation confirmations, vault prompts or protocol data to its PTY.
        out = self.proc.stdout.fileno()
        saved = termios.tcgetattr(0)
        deadline = time.monotonic() + 30
        try:
            if interactive:
                sys.stdout.flush()
                tty.setraw(0)
            while True:
                start = self.buffer.find(b"BACKUP/1 ")
                if start == -1:
                    # Preserve any partial marker across reads, without delaying
                    # a password prompt that doesn't end in a newline.
                    n = next((i for i in range(8, 0, -1) if self.buffer.endswith(b"BACKUP/1 "[:i])), 0)
                    start = len(self.buffer) - n
                if start:
                    sys.stdout.buffer.write(self.buffer[:start])
                    sys.stdout.flush()
                    self.buffer = self.buffer[start:]
                if b"\n" in self.buffer:
                    line, self.buffer = self.buffer.split(b"\n", 1)
                    return line.decode().strip().split()[1:]
                require(len(self.buffer) < 4096, "Invalid gateway event")
                ready = select.select([out, 0] if interactive else [out], [], [],
                                      None if interactive else max(0, deadline - time.monotonic()))[0]
                require(ready, "Host challenge timed out")
                if out in ready:
                    chunk = os.read(out, 8192)
                    if not chunk:
                        return None
                    self.buffer += chunk
                elif 0 in ready:
                    chunk = os.read(0, 4096)
                    require(chunk, "Terminal closed")
                    self.proc.stdin.write(chunk)
                    self.proc.stdin.flush()
        finally:
            if interactive:
                termios.tcsetattr(0, termios.TCSADRAIN, saved)

    def challenge(self, obj):
        expected = hashlib.sha256(encode(obj)).hexdigest()
        require(self.marker(False) == ["challenge", expected],
                "The sudo session and the signed request differ. No approval issued.")
        if self.replacement:
            require(obj["writer"] == self.replacement, "Replacement writer changed")

    def edit(self, event, service):
        mode, sid, *key = event
        require((mode == "replace" and self.args == ["rotate-writer", service] and len(key) == 1)
                or (mode == "revoke" and self.args == ["maintenance", "revoked", sid] and not key),
                "Unexpected writer request")
        path = Path.home() / ".local/state/backup-admin" / self.cfg["trust"]["host"] / hexid(sid, 32)
        body = receipt(decode((path / "receipt.json").read_bytes()), self.cfg["trust"], service)
        req = body["request"]
        require(req["id"] == sid and sid == self.sid, "Wrong service for writer change")
        self.replacement = public("ssh-ed25519 " + key[0]) if key else None
        authorization.update(self.cfg, req, self.work, api.approve,
                             old=req["writer"], new=self.replacement)

    def run(self, service, exchange, args=None, sid=None):
        self.args = args or self.args
        self.sid = sid
        self.buffer = b""
        print("Host", self.cfg["hostAddress"], " • ", " ".join(self.args), flush=True)
        with subprocess.Popen(command(self.cfg, self.args), env=environment(),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as self.proc:
            try:
                connected = edited = False
                while (event := self.marker()) is not None:
                    if event and event[0] in ("replace","revoke") and not edited and not connected:
                        self.edit(event, service)
                        edited = True
                    else:
                        require(event == ["ready", service] and not connected, "Unexpected host session")
                        connected = True
                        try:
                            api.connect(self.cfg, service, exchange)
                        except (Refused, OSError, KeyboardInterrupt):
                            # The host reports isolation and lifecycle failures on
                            # its own terminal. Drain only that channel, never the
                            # encrypted relay or any terminal input.
                            try:
                                diagnostic, _ = self.proc.communicate(timeout=4)
                                sys.stdout.buffer.write(self.buffer + diagnostic)
                                sys.stdout.flush()
                            except subprocess.TimeoutExpired:
                                pass
                            raise
                code = self.proc.wait()
                if code == 3 and self.args[0] == "deploy":
                    print(f"Setup pending. Inspect deploy status {service} and continue with deploy setup {service} or deploy resume {service}.", file=sys.stderr)
                    raise SystemExit(code)
                require(code == 0, "Host operation failed. Inspect status and lifecycle markers.")
                require(connected or self.args[0] in ("onboard", "deploy", "recover-host"),
                        "Missing signed exchange")
            finally:
                if self.proc.poll() is None:
                    self.proc.terminate()
                    try:
                        self.proc.wait(5)
                    except subprocess.TimeoutExpired:
                        self.proc.kill()


def resolve(cfg, value):
    if re.fullmatch("[a-f0-9]{32}", value):
        return value
    matches = [req["id"] for _, req, _ in api.vault_records(cfg, None) if req["name"] == name(value)]
    require(len(matches) == 1, "Missing or ambiguous service. Choose a full service ID from backup inventory.")
    return matches[0]


def main():
    args = sys.argv[1:]
    deploying = args[:1] == ["--deployment"]
    if deploying:
        import deployment
        args = args[1:]
        if not args or args == ["--help"]:
            return print(deployment.HELP)
    path = Path.home() / ".config/backup-admin/profile.json"
    if args[:1] == ["--profile"]:
        require(len(args) >= 3, deployment.HELP if deploying else gateway.HELP)
        path = Path(args[1]).resolve()
        args = args[2:]
    if not args or args == ["--help"]:
        return print(deployment.HELP if deploying else gateway.HELP)
    action, *rest = args
    admin = os.environ["BACKUP_ADMIN_BINARY"]
    if deploying:
        require(path.is_file(), "Missing profile. Run backup init or restore the profile from 1Password.")
        cfg = Profile(api.profile(path))
        return deployment.workstation(sys.modules[__name__], cfg, args)
    if action in ("init","check-profile","profile","evidence"):
        if action in ("init","check-profile"):
            require(len(rest) <= 1, gateway.HELP)
            call = rest or [str(path)]
        elif action == "profile":
            require(rest == ["escrow"], gateway.HELP)
            call = ["escrow", str(path)]
        else:
            require(len(rest) == 3, gateway.HELP)
            call = [rest[0], str(path), *rest[1:]]
        os.execv(admin, [admin, action, *call])
    require(path.is_file(), "Missing profile. Run backup init or restore the profile from 1Password.")
    cfg = Profile(api.profile(path))
    if action=="deploy":
        import deployment
        require(rest and rest[0] in ("create","resume"),"Use deploy --help")
        print("Use deploy directly for service operations.",file=sys.stderr)
        return deployment.workstation(sys.modules[__name__],cfg,rest)
    if action == "enroll":
        args = ["onboard", *rest]
        gateway.validate(args)
    if action=="revoke-writer":
        action="revoked"
    if action in ("run","verify","status","doctor","health","history","prune","migration",
                  "jobs","follow","cancel","restore") or (action == "enroll" and "--plan" in rest):
        return remote(cfg, args)
    onboarding.agent()
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        api.select_keys(cfg, work)
        cfg.console = Console(cfg, work, args)
        if action == "enroll":
            service = rest[0]
            api.relay(cfg, service, lambda r,w: api.session(r,w,cfg,service,work))
        elif action == "recover-host" and rest in ([], ["--plan"]):
            api.recover(cfg, work, None, None, interactive=not rest)
        elif action == "rotate-writer" and len(rest) == 1:
            api.recover(cfg, work, resolve(cfg, rest[0]), None, rotating=True)
        elif action == "inventory":
            details = rest[-1:] == ["--details"]
            if details:
                rest.pop()
            require(len(rest)<=1 and (not rest or not rest[0].startswith("-")),gateway.HELP)
            maintenance.operate(api,cfg,work,"maintenance" if details else "status",resolve(cfg,rest[0]) if rest else None,None)
        elif action == "maintenance" and rest in ([], ["--plan"]):
            maintenance.operate(api,cfg,work,action,None,None)
        elif (action in ("audit","revoked") and len(rest) == 1) or (action == "compact" and len(rest) == 2):
            sid = resolve(cfg, rest[0])
            maintenance.operate(api,cfg,work,action,sid,Path(rest[1]) if action == "compact" else None)
        else:
            raise Refused(gateway.HELP)


if __name__ == "__main__":
    entrypoint(main)
