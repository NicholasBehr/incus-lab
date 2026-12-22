"""Offline deployment regressions. Never contact a real host or vault."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, sys.argv.pop(1))
import deployment as d
import gateway
import protocol


class Deployment(unittest.TestCase):
    def test_closed_grammar(self):
        for line in (
            "upgrade --all --plan",
            "cancel-reservation paperless --plan",
            "rotate a a-latest --detach",
            "setup a tailscale",
            "rollback a pre-upgrade-123 --plan",
            "rollback a --list",
            "import 42 foo",
            "remove a --plan",
            "follow " + "0" * 16,
            "images app --json",
            "status --details",
        ):
            gateway.validate(["fleet", *line.split()])
        for line in (
            "upgrade a --yes-resources",
            "cancel paperless",
            "recover",
            "revoke paperless",
            "upgrade --all --plan --detach",
            "upgrade",
            "rotate a --yes-resources",
            "rotate a ../../b",
            "health a;id",
            "setup a --help",
            "setup a -- sh",
            "setup app a/../../b",
            "rollback a --yes-data-loss",
            "import -1",
            "remove a",
            "remove a --yes-data-loss",
            "remove a --id b",
            "_worker 123",
            "status --json --details",
            "images ../b",
            "sync prod",
            "jobs anything",
        ):
            with self.assertRaises(protocol.Refused, msg=line):
                gateway.validate(["fleet", *line.split()])

    def test_catalog_provenance(self):
        def image(v, fp):
            return {
                "properties": {
                    "user.service.kind": "paperless",
                    "user.service.repository": "lab/app",
                    "user.service.artifact-12": "verified",
                    "user.service.version": v,
                    "user.service.revision": "a" * 40,
                },
                "fingerprint": fp * 64,
                "cached": False,
                "auto_update": False,
                "expires_at": "0001-01-01T00:00:00Z",
            }

        older, newer = image("1.9.1", "a"), image("1.10.0", "b")
        foreign = image("2.0.0", "e")
        foreign["properties"]["user.service.repository"] = "other/repo"
        missing = image("3.0.0", "c")
        del missing["properties"]["user.service.artifact-12"]
        rows = d.releases([older, newer, foreign, missing, dict(older, cached=True)], "lab/app")
        self.assertEqual([r["version"] for r in rows], ["1.10.0", "1.9.1"])
        with self.assertRaises(protocol.Refused):
            d.releases([newer, image("1.10.0", "c")], "lab/app")
        with self.assertRaises(protocol.Refused):
            d.version("1.01.0")

    def test_batch_stops_and_binds_plan(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            plan = [[s, "a" * 64, "b" * 64] for s in ("first", "second", "third")]
            (root / "review").write_text(json.dumps(plan))
            with patch.object(
                subprocess,
                "run",
                side_effect=[subprocess.CompletedProcess([], 0), subprocess.CompletedProcess([], 3)],
            ) as run:
                self.assertEqual(d.batch(root, ["upgrade", "--all"]), 3)
                self.assertEqual(run.call_count, 2)
                self.assertEqual(run.call_args.kwargs["env"]["DEPLOY_REVIEWED_PLAN"], "b" * 64)
                self.assertIn("a" * 64, run.call_args.args[0])

    def test_immich_private_packet(self):
        import base64
        import termios
        from io import BytesIO
        from types import SimpleNamespace

        real = protocol.run
        secret = os.urandom(24).hex()
        blob = protocol.encode({"name": "admin", "email": "admin@example.invalid", "password": secret})
        packet = BytesIO()
        dest = ("immich", "d" * 36, "a" * 64)

        def run(args, **kw):
            self.assertNotIn(secret, str(args))
            if "exec" in args:
                self.assertEqual(kw["data"], blob)
                self.assertEqual(args[-1], "http://127.0.0.1:2283/api/auth/admin-sign-up")
                return b'{"isAdmin":true}'
            return real(args, **kw)

        def event(*args, **kwargs):
            if args[0] == "BACKUP/1 immich":
                self.assertFalse(self.attrs[3] & termios.ECHO)
                protocol.match("age1pq1[a-z0-9]{1952}", args[2])
                line = base64.b64encode(real(["age", "-r", args[2]], data=blob))
                self.assertLess(len(line), 3800)
                packet.write(line + b"\n")
                packet.seek(0)

        original = tempfile.NamedTemporaryFile
        with (
            patch.object(d, "destination", return_value=dest),
            patch.object(protocol, "run", run),
            patch.object(sys, "stdin", SimpleNamespace(buffer=packet)),
            patch("builtins.print", event),
            patch.object(tempfile, "NamedTemporaryFile", lambda **kw: original()),
            patch.object(termios, "tcgetattr", side_effect=lambda _: saved.copy()),
            patch.object(
                termios, "tcsetattr", side_effect=lambda _, mode, attrs: setattr(self, "attrs", attrs)
            ),
        ):
            saved = [0, 0, 0, termios.ECHO, 0, 0, []]
            d.receive_admin("photos")


if __name__ == "__main__":
    unittest.main()
