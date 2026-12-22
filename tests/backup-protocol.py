"""No network, system vault, host credentials or stand-in security success."""
from io import BytesIO
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
import hashlib
import socket
import threading
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import patch

sys.path.insert(0, sys.argv.pop(1))
from protocol import (Refused, decode, encode, fresh, public, receipt, receive, run,
                      send, signed, validate_request, validate_trust, verify)
import host
import onboarding
import workstation
from workstation import profile, select_keys, store_item


class TestProtocol(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)

        def generate(name):
            key = self.root / name
            subprocess.run(["ssh-keygen", "-q", "-N", "", "-t", "ed25519", "-f", key],
                           check=True)
            return public(" ".join(key.with_suffix(".pub").read_text().split()[:2]))

        self.signer = self.root / "sign"
        self.trust = validate_trust(dict(host="lab", storage="demo@storage.invalid",
                                         signer=generate("sign"), vault="v"*26,
                                         pin22=generate("ftp"), pin23=generate("ssh")))
        self.req = dict(v=1, trust=self.trust, name="app", id="a"*32, operation="b"*64,
                        challenge="c"*64, writer=generate("writer"), source="lab/app",
                        revision="d"*40, image="e"*64, kind="fixture", existing=None,
                        expires=int(time.time())+1800)
        self.body = dict(request=self.req, repository="1"*64, archive="2"*64, before=-1,
                         after=5, issued=int(time.time()), item="i"*26, recipient="age1pq1"+"a"*1952)

    def test_enroll_profile_and_service_selection(self):
        for args, expected in [
            ([], ["default"]), (["app"], ["default", "app"]),
            (["pilot.json"], ["pilot.json"]), (["./profile"], ["./profile"]),
            (["pilot", "app"], ["pilot", "app"]),
        ]:
            self.assertEqual(workstation.profile_args("enroll", args, "default"), expected)
        self.assertEqual(workstation.profile_args("audit", ["review.json"], "default"),
                         ["default", "review.json"])

    def test_public_profile_setup(self):
        path=self.root/"profile.json"
        vault=self.trust["vault"]
        storage=self.req["writer"]
        docs=[]
        def fake(args, **kwargs):
            if args[:3]==["op","vault","list"]:
                return encode([dict(id=vault,name="test")])
            if args[:3]==["op","item","list"]:
                return encode([dict(id=i*26,title=i,category="SSH_KEY") for i in "ms"] + docs)
            if args[:3]==["op","document","create"]:
                self.assertEqual(args[3:], ["-", "--vault", vault, "--title", onboarding.DOCUMENT,
                                            "--file-name", onboarding.DOCUMENT])
                self.assertFalse(docs)
                self.assertEqual(kwargs["data"], path.read_bytes())
                docs.append(dict(id="p"*26,title=onboarding.DOCUMENT,category="DOCUMENT",vault=dict(id=vault)))
                return b""
            if args[:3]==["op","document","get"]:
                self.assertEqual(args[3:], ["p"*26,"--vault",vault])
                return path.read_bytes()
            if args[:2]==["op","read"]:
                self.assertTrue(args[2].endswith("/public key"))
                return (storage if "m"*26 in args[2] else self.trust["signer"]).encode()
            if args[0]=="ssh-keygen":
                return run(args,**kwargs)
            if args[0]=="ssh" and args[-1]=="pwd":
                return b"/home"
            self.fail(args[0])
        with (patch.object(onboarding,"terminal"), patch.object(onboarding,"agent"),
              patch.object(onboarding,"run",side_effect=fake),
              patch.object(onboarding,"provider_pin",side_effect=[self.trust["pin22"],self.trust["pin23"]]),
              patch.object(workstation,"select_keys") as proofs,
              patch("builtins.input",side_effect=["1","1","1","y","lab","replacement","demo@storage.invalid","n","yes","n"])):
            onboarding.setup(workstation,path,self.root)
            proofs.assert_called_once()
            onboarding.escrow_profile(profile(path))
        self.assertEqual(len(docs),1)
        self.assertTrue(path.read_text().startswith('{\n  "hostAddress": '))
        self.assertTrue(path.read_text().endswith('}\n'))
        cfg=profile(path)
        self.assertEqual(cfg["trust"],self.trust)
        self.assertEqual(cfg["storageKey"],storage)
        self.assertEqual(cfg["maintenanceItem"],"m"*26)
        self.assertEqual(path.stat().st_mode & 0o777,0o600)
        with self.assertRaises(Refused):
            onboarding.save_profile(path,{})
        self.assertEqual(profile(path),cfg)

    def test_profile_escrow_conflicts(self):
        vault = self.trust["vault"]
        cfg = dict(trust=self.trust, hostAddress="lab", storageKey=self.req["writer"],
                   maintenanceItem="m"*26)
        doc = dict(title=onboarding.DOCUMENT, category="DOCUMENT", vault=dict(id=vault), id="d"*26)
        for rows in ([doc, doc], [dict(doc,category="LOGIN")], [dict(doc,vault=dict(id="x"*26))]):
            with patch.object(onboarding, "run", return_value=encode(rows)) as call, self.assertRaises(Refused):
                onboarding.escrow_profile(cfg)
            self.assertEqual(call.call_count, 1)
        with patch.object(onboarding, "run", side_effect=[encode([doc]), b"{}"]) as call, self.assertRaises(Refused):
            onboarding.escrow_profile(cfg)
        self.assertEqual(call.call_args.args[0][:3], ["op", "document", "get"])
        with patch.object(onboarding, "run", side_effect=[encode([doc]), encode(cfg)]):
            onboarding.escrow_profile(cfg)

    def test_pin_review_and_session_selection(self):
        line=b"host "+self.trust["pin23"].encode()
        with patch.object(onboarding,"run",return_value=line), patch("builtins.input",return_value=""):
            with self.assertRaises(Refused):
                onboarding.provider_pin("host",23,workstation.approve)
        with patch.object(onboarding,"run",return_value=line+b"\nhost "+self.trust["signer"].encode()):
            with self.assertRaises(Refused):
                onboarding.provider_pin("host",23,workstation.approve)
        with patch("subprocess.run",return_value=subprocess.CompletedProcess([],0,b"vm\napp\n")),patch("builtins.input",side_effect=["0","2"]):
            self.assertEqual(onboarding.pending("lab"),"vm")

    def test_maintenance_release(self):
        import maintenance
        ctx = dict(id=self.req["id"], existing=self.body["repository"], trust=self.trust)
        def attempt(replay):
            with ThreadPoolExecutor(1) as pool:
                a, b = socket.socketpair()
                with a, b, a.makefile("rwb", buffering=0) as server, b.makefile("rwb", buffering=0) as client:
                    a.settimeout(5)
                    b.settimeout(5)
                    job = pool.submit(host.maintenance, server, ctx, self.req["writer"], "audit", self.root)
                    hello = receive(client)
                    if replay:
                        send(client, replay)
                        with self.assertRaises(Refused):
                            job.result()
                    else:
                        maintenance.acknowledge(client, client, hello, "1"*64, self.signer)
                        job.result()
        attempt(None)
        attempt(decode((self.root / "last-maintenance.json").read_bytes()))

    def test_parallel_workstation_reports_are_grouped_and_fail_closed(self):
        import maintenance as m
        from io import StringIO
        records = []
        for digit, name in (("1", "first"), ("2", "second")):
            req = dict(self.req, id=digit*32, name=name)
            state = self.root / ".local/state/backup-admin/lab" / req["id"]
            state.mkdir(parents=True)
            body = dict(self.body, request=req, item=digit*26, repository=digit*64)
            (state / "receipt.json").write_bytes(encode(signed("receipt", body, self.signer)))
            records.append((body["item"], req, dict(repository=body["repository"])))

        gate = threading.Barrier(2, timeout=10)

        def snapshot(api, cfg, work, item, req, data, proof, retired):
            gate.wait()
            return dict(time=5, transaction=5, pairs={}, archives={})

        for action in ("status", "maintenance"):
            with (patch.object(Path, "home", return_value=self.root),
                  patch.object(workstation, "vault_records", return_value=records),
                  patch.object(m, "snapshot", side_effect=snapshot),
                  patch("sys.stdout", new_callable=StringIO) as output):
                with self.assertRaisesRegex(Refused, "audit required"):
                    m.operate(workstation, dict(trust=self.trust), self.root, action, None, None)
                report = output.getvalue()
                self.assertLess(report.index("first"), report.index("second"))
                self.assertEqual(report.count("missing baseline"), 2)
                self.assertFalse(list(self.root.rglob("audit-*.json")))

    def test_operator_audit(self):
        import maintenance as m
        sid = self.req["id"]
        state = self.root / ".local/state/backup-admin/lab" / sid
        state.mkdir(parents=True)
        (state / "receipt.json").write_bytes(encode(signed("receipt", self.body, self.signer)))
        cfg = dict(trust=self.trust)
        data = dict(repository=self.body["repository"])
        ctx = dict(id=sid, existing=data["repository"], trust=self.trust)
        item = self.body["item"]
        now = int(time.time())
        review = self.root / "review"
        review.write_bytes(encode(dict(remove=[], hold=[], drill=now, full_check=now,
                                       free_bytes=120, reserve_bytes=100)))
        row = dict(service=sid, trust=m.digest(self.trust), repository=data["repository"],
                   item=item, profile=m.digest(cfg), writer=m.digest(self.req["writer"]), time=now, transaction=5,
                   archives=dict(base="1"*64, image="3"*64), pairs=dict(base="image"),
                   revoked=False)
        def relay(cfg, service, exchange):
            a, b = socket.socketpair()
            with ThreadPoolExecutor(1) as pool, a, a.makefile("rwb", buffering=0) as server:
                a.settimeout(10)
                with b, b.makefile("rwb", buffering=0) as client:
                    b.settimeout(10)
                    task = pool.submit(host.maintenance, server, ctx, self.req["writer"], "audit", self.root)
                    exchange(client, client)
                task.result()
        codes = []
        def intercept(stream):
            frame = receive(stream)
            if "nonce" in frame:
                codes.append(m.digest(frame)[:16])
            return frame
        with (patch.object(Path, "home", return_value=self.root),
              patch.object(workstation, "vault_records", return_value=[(item, self.req, data)]),
              patch.object(workstation, "relay", relay),
              patch.object(m, "snapshot", side_effect=lambda *a: dict(row)) as snapshot,
              patch.object(m, "receive", intercept),
              patch.object(m, "signed", side_effect=lambda kind,body,key: signed(kind,body,self.signer)),
              patch("builtins.input", side_effect=lambda p: codes.pop() if "code" in p else "yes")):
            m.operate(workstation, cfg, self.root, "audit", sid, review)
            previous, evidence = m.history(state, self.trust, sid)
            self.assertEqual(previous["archives"], row["archives"])
            release = decode((self.root / "last-maintenance.json").read_bytes())
            self.assertEqual(verify(release, "maintenance-release", self.trust["signer"])["evidence"], evidence)
            snapshot.side_effect = [dict(row), dict(row, transaction=6)]
            with self.assertRaises(Refused):
                m.operate(workstation, cfg, self.root, "audit", sid, review)
            self.assertEqual(m.history(state, self.trust, sid)[1], evidence)
            import evidence as portable
            folder = self.root / "independent"
            portable.copy(cfg, sid, folder, False)
            state.rename(self.root / "archived")
            with self.assertRaises(Refused):
                portable.copy(cfg, sid, folder, True, "f"*64)
            self.assertFalse(state.exists())
            portable.copy(cfg, sid, folder, True, evidence)
            self.assertEqual(portable.check(cfg, sid, state), evidence)

    def test_review_and_chain(self):
        import maintenance as m
        sid = self.req["id"]
        archives = dict(base="1"*64, old="2"*64, image="3"*64)
        pairs = dict(base="image", old="image")
        path = self.root / "review"
        now = int(time.time())
        choices = dict(hold=[archives["base"]], remove=[archives["old"]],
                       drill=now, full_check=now, free_bytes=21, reserve_bytes=20)
        for candidate in [archives["base"], archives["image"], "4"*64]:
            path.write_bytes(encode(dict(choices, remove=[candidate])))
            with self.assertRaises(Refused):
                m.review(path, archives, pairs, now)
        path.write_bytes(encode(choices))
        row = dict(sequence=1, parent=None, service=sid, trust=m.digest(self.trust),
                   repository=self.body["repository"], item=self.body["item"], profile="p",
                   writer="w", time=now, transaction=5, archives=archives, revoked=False,
                   review=m.review(path, archives, pairs, now), last_loss=0)
        self.assertIn("recovery hold", m.blockers(row, now))
        changed = dict(row, transaction=6, archives=dict(base="1"*64, image="3"*64))
        self.assertEqual(m.compare(row, changed), (["old"], []))
        for change in [dict(archives=dict(image="3"*64)), dict(transaction=4),
                       dict(archives=dict(archives, base="4"*64)), dict(item="new")]:
            self.assertTrue(m.compare(row, dict(changed, **change))[1])
        envelope = signed("inventory-v1", row, self.signer)
        path = self.root / "audit-00000001.json"
        path.write_bytes(encode(envelope))
        self.assertEqual(m.history(self.root, self.trust, sid), (row, m.digest(envelope)))
        envelope["message"]["body"]["transaction"] = 0
        path.write_bytes(encode(envelope))
        with self.assertRaises(Refused):
            m.history(self.root, self.trust, sid)
        writer = self.req["writer"]
        m.revoked(self.trust["signer"].encode(), writer)
        for data in [writer.encode(), run(["ssh-keygen", "-e", "-f", self.root / "writer.pub"])]:
            with self.assertRaises(Refused):
                m.revoked(data, writer)

    def test_interactive_review(self):
        import maintenance as m
        point = "host--prod--name--backup-guests-1797895103425265969-6495"
        image = "incus-image--sha256-" + "d"*64
        row = dict(time=1797895103, archives={point:"a"*64, image:"b"*64}, pairs={point:image})
        prior = dict(review=dict(hold=["a"*64], remove=[], full_check=100, drill=200))
        with patch("builtins.input", side_effect=["", "", "", "", "", "30", "10"]):
            result = m.interactive_review(row, prior)
        self.assertEqual(result, dict(prior["review"], free_bytes=30*2**30, reserve_bytes=10*2**30))
        for bad in ("0", "3", "no"):
            with patch("builtins.input", return_value=bad), self.assertRaises(Refused):
                m.interactive_review(row, prior)
        with patch("builtins.input", side_effect=["", "1", "", "", "", ""]), self.assertRaises(Refused):
            m.interactive_review(row, None)

    def test_reclaim_requires_exact_review_and_grace(self):
        import maintenance as m
        now = int(time.time())
        review = dict(hold=[], remove=[], drill=now, full_check=now, free_bytes=200, reserve_bytes=100)
        row = dict(review=review, archives={"one":"a"*64}, pairs={"one":"img"},
                   time=now, last_loss=now-30*m.DAY, transaction=2, revoked=False)
        m.reclaim_ready(row, row, now)
        for change in (dict(last_loss=0), dict(last_loss=row["last_loss"]+1),
                       dict(time=now-32*m.DAY),dict(revoked=True),dict(transaction=1),
                       dict(archives={}),dict(pairs={}),dict(review=dict(review,hold=["a"*64])),
                       dict(review=dict(review,remove=["b"*64])),dict(review=dict(review,reserve_bytes=201))):
            with self.assertRaises(Refused):
                m.reclaim_ready(dict(row, **change), row, now)

    def test_compaction_rehearsal(self):
        import rehearsal
        with patch("builtins.input", return_value="yes"):
            rehearsal.rehearse()

    def test_strict_frames(self):
        stream = BytesIO()
        send(stream, self.req)
        self.assertEqual(receive(BytesIO(stream.getvalue())), self.req)
        for frame in (b'{"v":1,"v":1}\n', b'{"x": 3}\n', b'{}', b'a'*262145):
            with self.assertRaises(Refused):
                receive(BytesIO(frame))
        for bad in (dict(v=2), dict(v=True), dict(id="../x"), dict(extra=True),
                    dict(writer=self.trust["signer"]), dict(name="other"), dict(source="/tmp/x")):
            with self.assertRaises(Refused):
                validate_request(dict(self.req, **bad), self.trust, "app")

    def test_attestation(self):
        valid = signed("receipt", self.body, self.signer)
        self.assertEqual(receipt(valid, self.trust, "app"), self.body)
        with self.assertRaises(Refused):
            verify(valid, "authorize", self.trust["signer"])
        with self.assertRaises(Refused):
            verify(valid, "receipt", self.req["writer"])
        for key, change in (("repository", "9"*64), ("archive", "9"*64), ("after", 7)):
            tampered = decode(encode(valid))
            tampered["message"]["body"][key] = change
            with self.assertRaises(Refused):
                receipt(tampered, self.trust, "app")
        for bad in (dict(after=-1), dict(issued=0)):
            with self.assertRaises(Refused):
                receipt(signed("receipt", dict(self.body, **bad), self.signer), self.trust, "app")
        for expiry in (0, time.time()+3600):
            with self.assertRaises(Refused):
                fresh(dict(self.req, expires=expiry))

    def test_escrow_lost_reply_and_retry(self):
        items = []
        vault = "v"*26
        secret = dict(password="test-password")

        def op(args, data=None, **kwargs):
            self.assertNotIn("test-password", str(args))
            if args[2] == "list":
                return encode(items)
            if args[2] == "create":
                items.append(dict(json.loads(data), vault=dict(id=vault), id="i"*26))
                raise Refused("lost response")
            self.assertEqual(args[2:4], ["get", "i"*26])
            return encode(items[0])

        with patch("workstation.run", op):
            with self.assertRaises(Refused):
                store_item(vault, "example", secret, self.root)
            self.assertEqual(store_item(vault, "example", secret, self.root), ("i"*26, secret))
            self.assertNotIn("test-password", (self.root / "vault.json").read_text())
            self.assertEqual(len(items), 1)
            with self.assertRaises(Refused):
                store_item(vault, "example", dict(password="different"), self.root)
            items.append(items[0])
            with self.assertRaises(Refused):
                store_item(vault, "example", secret, self.root)

    def test_public_profile_and_interactive_gate(self):
        config = dict(hostAddress="fixture", storageKey=self.trust["pin22"],
                      maintenanceItem="a"*26, trust=self.trust)
        path = self.root / "profile"
        path.write_bytes(encode(config))
        with patch("sys.stdin.isatty", return_value=False):
            with self.assertRaisesRegex(Refused, "terminal"):
                select_keys(profile(path), self.root)
        path.write_bytes(encode(dict(config, storageKey="/home/admin/private-key")))
        with self.assertRaises(Refused):
            profile(path)
        path.write_bytes(encode(dict(config, storageKey=self.trust["signer"])))
        with self.assertRaises(Refused):
            profile(path)

    def test_pinned_vault_public_field_and_agent_proof(self):
        cfg = dict(storageKey=self.trust["pin22"], signingKey=self.trust["signer"],
                   trust=self.trust, maintenanceItem="m"*26)
        with (patch("sys.stdin.isatty", return_value=True),
              patch("sys.stdout.isatty", return_value=True),
              patch.dict(os.environ, {"SSH_AUTH_SOCK": "fixture", "PATH": os.environ["PATH"]}, clear=True),
              patch("builtins.input", side_effect=AssertionError("unexpected confirmation")),
              patch("workstation.run") as invoke):
            for invalid in (b"", cfg["signingKey"].encode(), b"invalid", b"\n".join([cfg["storageKey"].encode()]*2)):
                invoke.return_value = invalid
                with self.assertRaises(Refused):
                    select_keys(cfg, self.root)
                invoke.assert_called_once_with(["op", "read", "op://"+"v"*26+"/"+"m"*26+"/public key"])
                invoke.reset_mock()
            field = (cfg["storageKey"]+" comment\n").encode()
            invoke.side_effect = [field, b"", Refused("denied")]
            with self.assertRaisesRegex(Refused, "receipt signer"):
                select_keys(cfg, self.root)
            invoke.reset_mock()
            invoke.side_effect = [field, b"", b""]
            select_keys(cfg, self.root)
            self.assertEqual([c.args[0][:2] for c in invoke.call_args_list],
                             [["op","read"], ["ssh-add","-T"], ["ssh-add","-T"]])

    def test_recovery_choices_and_consent(self):
        rows = [dict(name="app", id="a"), dict(name="app", id="b"), dict(name="vm", id="c")]
        with patch("builtins.input", side_effect=["0","4","1,2","3,2"]):
            self.assertEqual(workstation.choose_rows(rows, True), [rows[2], rows[1]])
        with patch("builtins.input", return_value=""):
            with self.assertRaises(Refused):
                workstation.choose_rows(rows, True)
            with self.assertRaises(Refused):
                workstation.approve("Proceed?")

    def test_batch_checks_every_selection_before_import(self):
        cfg = dict(trust=self.trust, hostAddress="replacement")
        records, catalogs = [], {}
        for name, digit in [("vm", "2"), ("app", "1")]:
            req = dict(self.req, name=name, id=digit*32)
            repo = digit*64
            records.append((digit*26, req, dict(repository=repo, key="key", password="test")))
            point = f"lab--prod--{name}--backup-guests-1700000000000000000-1"
            catalogs[repo] = {point: digit*64, point+".checkpoint": "f"*64}
        gate = threading.Barrier(2, timeout=10)

        def storage(remote, path):
            gate.wait()
            return ("2" if "/vm-" in path else "1")*64

        def check(call, req, data, catalog, point):
            gate.wait()
            if req["name"] == "app":
                raise Refused("bad image")
            return "r", "e"*64

        with (patch.object(workstation, "vault_records", return_value=records),
              patch.object(workstation, "storage_config", side_effect=storage),
              patch.object(workstation, "inventory", side_effect=lambda call, url, repo: (repo, catalogs[repo])),
              patch.object(workstation, "borg", return_value=b"key"),
              patch.object(workstation, "inspect_point", side_effect=check) as inspect,
              patch.object(workstation, "original_size", return_value="1 MiB"),
              patch.object(workstation, "relay") as relay,
              patch("builtins.input", side_effect=["2,1"])):
            with self.assertRaisesRegex(Refused, "bad image"):
                workstation.recover(cfg, self.root, None, None, interactive=True)
            self.assertCountEqual([c.args[1]["name"] for c in inspect.call_args_list], ["vm", "app"])
            relay.assert_not_called()

    def test_blank_host_bootstrap(self):
        # Real Borg, age and SSH signatures. Replace the storage provider,
        # workstation relay, vault and human prompts with disposable fixtures.
        cfg = dict(trust=self.trust, maintenanceItem="m"*26, storageKey=self.trust["pin22"])
        target = self.root / "repository"
        password = "a"*64
        def local(*args, **kwargs):
            return host.borg(self.root / "cache", None, password, *args, **kwargs)
        local("init", "--encryption=repokey-blake2", str(target))
        repo, _ = host.inventory(local, str(target))
        sid = self.req["id"]
        req = dict(self.req, existing=repo)
        remote = host.url(req)
        exported = local("key", "export", str(target), "-").decode()
        data = dict(host="lab", service="app", schema=1, service_id=sid, repository=repo,
                    maintenance_item=cfg["maintenanceItem"], remote="borg-1.4",
                    encryption="repokey-blake2", url=remote, absolute_path="/home/borg/app-"+sid[:12],
                    password=password, key=exported, source="lab/app", kind="fixture", pin23=self.trust["pin23"])
        item = dict(id="i"*26, title="Incus Borg "+sid, vault=dict(id=self.trust["vault"]),
                    fields=[dict(label="recovery", type="CONCEALED", value=encode(data).decode())])
        def op(args, **kwargs):
            return encode([item] if args[2] == "list" else item)
        with patch.object(workstation, "run", op):
            self.assertEqual(workstation.vault_records(cfg, sid)[0][2], data)
            with self.assertRaises(Refused):
                workstation.vault_records(cfg, "0"*32)
            with self.assertRaises(Refused):
                workstation.vault_records(dict(cfg, maintenanceItem="o"*26), sid)
        image = "incus-image--sha256-" + req["image"]
        point = "lab--prod--app--backup-guests-123-456"
        meta = dict(root_image=req["image"], image_archive=image, configuration_revision=req["revision"])
        manifest = dict(project="prod", host="lab", instance="app", instance_type="container",
                        recovery_point="backup-guests-123-456", recovery_metadata=meta,
                        binding=dict(service_id=sid, repository_id=repo, revision=req["revision"], image=req["image"]))
        props = {"user.service.kind":"fixture", "user.service.repository":"lab/app",
                 "user.service.revision":req["revision"]}
        record = dict(properties=props, fingerprint=req["image"], instance_type="container")
        for archive, filename, material in [(image,"image.json",record),(point,"manifest.json",manifest)]:
            local("create","--stdin-name",filename,str(target)+"::"+archive,"-",data=encode(material))
        original = host.borg
        def adapter(base, transport, pw, *args, **kwargs):
            return original(base, None, pw, *(a.replace(remote, str(target)) for a in args), **kwargs)
        def read(*args):
            return adapter(self.root/"cache",None,password,*args)
        with self.assertRaises(Refused):
            workstation.inspect_point(read,req,data,{point:"1"*64},point)
        ctx = {k:req[k] for k in ("id","name","trust","existing","source")}
        directory = self.root/"fresh"
        directory.mkdir()
        opid = directory/"operation"
        opid.write_text(req["operation"])
        key, pins, secret = [directory/n for n in ("key","pins","passphrase")]
        def bind(service):
            return channel.pop()
        channel = []
        def link(cfg, name, exchange):
            left, right = socket.socketpair()
            with ThreadPoolExecutor(1) as pool, left:
                channel.append(left)
                # Close the client before joining. Darwin rejects shutdown
                # when the recovery worker has already closed its end.
                with right, right.makefile("rwb", buffering=0) as client:
                    left.settimeout(30)
                    right.settimeout(30)
                    future = pool.submit(host.recover, directory, ctx, req["writer"], key, pins, secret, opid)
                    exchange(client, client)
                future.result()
        code = []
        def intercept(stream):
            hello = receive(stream)
            code.append(hashlib.sha256(encode(hello)).hexdigest()[:16])
            return hello
        def answer(prompt):
            return code[0] if "code shown" in prompt else ("1" if "Select rows" in prompt else "y")
        with (patch.object(Path, "home", return_value=self.root),
              patch.object(workstation,"signed",side_effect=lambda kind,body,key: signed(kind,body,self.signer)),
              patch.object(workstation,"relay",link), patch.object(host,"bind_server",bind),
              patch.object(host,"restricted_checks"), patch.object(workstation,"check_access"),
              patch.object(workstation,"writer_instructions"),
              patch.object(workstation,"storage_config",return_value=repo),
              patch.object(workstation,"transaction",side_effect=[1,2]),
              patch.object(workstation,"run",side_effect=lambda args,**kw: op(args) if args[0]=="op" else run(args,**kw)),
              patch.object(workstation,"receive",intercept), patch("builtins.input",answer),
              patch.object(host,"borg",adapter),patch.object(workstation,"borg",adapter)):
            workstation.recover(dict(cfg,hostAddress="replacement"),self.root,None,None,interactive=True)
            self.assertEqual(secret.read_text().strip(),password)
            host.recover(directory,ctx,req["writer"],key,pins,secret,opid)
            with self.assertRaises(Refused):
                host.check_saved(directory,ctx,self.trust["pin23"])
        self.assertEqual(set(host.inventory(local,str(target))[1]),{image,point})
        import maintenance
        saved = self.root / ".local/state/backup-admin/lab" / sid / "receipt.json"
        proof = receipt(decode(saved.read_bytes()), self.trust, "app")
        with (patch.object(workstation, "check_access"),
              patch.object(workstation, "storage_config", return_value=repo),
              patch.object(workstation, "transaction", return_value=2),
              patch.object(maintenance, "borg", adapter)):
            row = maintenance.snapshot(workstation, cfg, self.root, proof["item"], req, data, proof, False)
            self.assertEqual(row["pairs"], {point: image})
            self.assertNotIn(password.encode(), encode(row))

    def test_ephemeral_encryption(self):
        secret = run(["age-keygen"])
        recipient = run(["age-keygen", "-y"], data=secret).decode().strip()
        cipher = run(["age", "-a", "-r", recipient], data=b"synthetic secret")
        self.assertNotIn(b"synthetic secret", cipher)
        path = self.root / "ciphertext"
        path.write_bytes(cipher)
        self.assertEqual(run(["age", "-d", "-i", "-", path], data=secret), b"synthetic secret")
        with self.assertRaises(Refused):
            run(["age", "-d", "-i", "-", path], data=run(["age-keygen"]))


os.umask(0o077)
unittest.main()
