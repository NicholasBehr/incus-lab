"""Offline workstation, host grammar, and writer editor regression tests."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
sys.path.insert(0, sys.argv.pop(1))
import authorization
import console
import gateway
from protocol import Refused, encode, public


class ConsoleTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.work = Path(scratch.name)
        def key(label):
            file = self.work / label
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", file], check=True)
            return public(" ".join(file.with_suffix(".pub").read_text().split()[:2]))
        self.old, self.new, self.admin = map(key, ["old","new","admin"])
        self.trust = dict(storage="box@example.invalid", host="lab", pin23=key("pin"))
        self.req = dict(name="paperless", id="1"*32, trust=self.trust)
        self.base = (self.admin + " comment\n# preserve me\n").encode()
        self.cfg = console.Profile(storageKey=self.admin, trust=self.trust, hostAddress="test")

    def test_commands(self):
        for line in ("run", "run a --detach", "verify a --compare", "history --json",
                     "maintenance audit " + "a"*32, "deploy create app " + "1"*64,
                     "deploy resume app", "jobs", "follow " + "c"*16, "cancel " + "a"*16,
                     "restore a", "restore a --list", "restore a --latest --plan",
                     "restore a pre-upgrade-123 --plan",
                     "restore a host--prod--a--backup-guests-123-45 " + "a"*32 + " --plan"):
            command = console.command(self.cfg, line.split())
            self.assertIn("-a",command)
            self.assertEqual(command[-len(line.split()):],line.split())
        for line in ("run a;id", "run --yes", "sudo sh", "with-lock -- sh",
                     "run a b", "run a --plan --detach", "run --wait", "verify --yes",
                     "deploy resume a b", "deploy create app ../../etc", "follow ../unit",
                     "maintenance audit app", "prune --yes", "status --json --details",
                     "restore a --yes-data-loss", "restore a --replacement-image",
                     "restore b host--prod--a--backup-guests-123-45 " + "a"*32,
                     "recover-host bad id repo", "history --latest --verify"):
            with self.assertRaises(Refused, msg=line):
                console.command(self.cfg, line.split())

    def test_preserve_rotate_revoke(self):
        change = lambda data, old, new: authorization.change(data, self.req, old, new, self.work)
        original = change(self.base,None,self.old)
        self.assertEqual(change(original,None,self.old),original)
        rotated = change(original,self.old,self.new)
        self.assertTrue(rotated.startswith(self.base))
        self.assertEqual(change(rotated,self.old,self.new),rotated)
        self.assertEqual(change(rotated,self.new,None),self.base)
        wrapped = ("---- BEGIN SSH2 PUBLIC KEY ----\n"+self.old.split()[1]+"\n---- END SSH2 PUBLIC KEY ----\n").encode()
        for bad in (b"", original+original, self.base+self.old.encode(), original+wrapped,
                    self.base+wrapped, original.replace(b"--append-only",b"--other")):
            with self.assertRaises(Refused):
                change(bad,None,self.old)

    def test_conflicting_edit_and_interrupted_write(self):
        for problem in ("drift","readback","rename","none"):
            commands = []
            candidate = None
            reads = 0
            def fake(args, **kw):
                nonlocal candidate, reads
                if args[0] == "sftp":
                    self.assertIn("-P",args)
                    self.assertEqual(args[args.index("-P")+1],"23")
                    self.assertEqual(args[args.index("-i")+1],str(self.work/"storageKey.pub"))
                    command = kw["data"].decode()
                    commands.append(command.split()[0])
                    if command.startswith("put"):
                        candidate = Path(command.split('"')[1]).read_bytes()
                    if command.startswith("rename") and problem == "rename":
                        raise Refused("unsupported")
                    return b""
                if args[0] == "ssh":
                    if args[-1] == "pwd":
                        return b"/home"
                    if args[-1].endswith("candidate"):
                        return candidate
                    reads += 1
                    if (reads,problem) in ((2,"drift"),(3,"readback")):
                        return b"unexpected"
                    return self.base if reads < 3 else candidate
                return original(args,**kw)
            original = authorization.run
            with patch.object(authorization,"run",fake):
                def apply():
                    authorization.update(self.cfg,self.req,self.work,lambda _:None,new=self.new)
                if problem == "none":
                    apply()
                else:
                    with self.assertRaises(Refused):
                        apply()
                self.assertEqual(commands[-1],"-rm")
                self.assertEqual("rename" in commands,problem!="drift")

    def test_session_binding(self):
        before = encode(self.cfg)
        self.cfg.console = console.Console(self.cfg, self.work, ["onboard","paperless"])
        self.assertEqual(encode(self.cfg), before)
        marker = ["challenge",console.hashlib.sha256(encode(self.req)).hexdigest()]
        with patch.object(self.cfg.console,"marker",return_value=marker):
            self.cfg.console.challenge(self.req)
            with self.assertRaises(Refused):
                self.cfg.console.challenge(dict(self.req,id="2"*32))
        with patch.dict(os.environ,{"SSH_AUTH_SOCK":"agent","OP_SESSION":"value"}):
            self.assertFalse({"SSH_AUTH_SOCK","OP_SESSION"} & console.environment().keys())


if __name__ == "__main__":
    unittest.main()
