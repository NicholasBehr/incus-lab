"""Independent third disposable VM. No Incus registry, agent or writer inputs."""
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile


def check(root, record, sid, source):
    service = record["service"]
    repo = root / source / "borg" / (service+"-"+sid[:12])
    assert repo.is_dir() and not repo.is_symlink()
    home = root / (source+"-reader-"+sid)
    home.mkdir()

    def borg(*args):
        env = dict(HOME=str(home), BORG_BASE_DIR=str(home), PATH=os.environ["PATH"],
                   BORG_PASSPHRASE=record["password"])
        return subprocess.check_output(["borg", *(arg.replace("@repo",str(repo)) for arg in args)],
                                       env=env, stderr=subprocess.DEVNULL)

    catalog = json.loads(borg("list","--json","--consider-checkpoints","@repo"))
    assert catalog["repository"]["id"]==record["repository"]
    assert borg("key","export","@repo","-").split()==record["key"].encode().split()
    archives = {r["name"]:r["id"] for r in catalog["archives"]}
    assert len(archives)==len(catalog["archives"])
    points = sorted(a for a in archives if a.startswith("backup-guests-lab--prod--"+service+"--"))
    assert points and not any(a.startswith("enroll-") for a in archives)
    image_refs = set()
    for point in points:
        manifest = json.loads(borg("extract","--stdout","@repo::"+point,"manifest.json"))
        binding = manifest["binding"]
        assert binding["service_id"] == sid and binding["repository_id"] == record["repository"]
        assert manifest["instance"] == service and not manifest["root_included"]
        assert {v["mount"] for v in manifest["volumes"]} == {"/persist", "/persist-data"}
        image = manifest["recovery_metadata"]["image_archive"]
        assert image=="incus-image--sha256-"+binding["image"] and image in archives
        image_refs.add(image)
    assert set(archives)==set(points)|image_refs
    if source=="after":
        borg("check","--verify-data","@repo")
        for image in image_refs:
            meta = json.loads(borg("extract","--stdout","@repo::"+image,"image.json"))
            assert image == "incus-image--sha256-"+meta["fingerprint"]
    return archives, points, borg


def verify(root):
    for source in ("provider","after","vault"):
        directory = root/source
        directory.mkdir()
        subprocess.run(["tar","-xf","/offsite/"+source+".tar","-C",directory,
                        "vault" if source=="vault" else "borg"],check=True)
    seen, live, retired = set(), set(), []
    for path in (root/"vault/vault").iterdir():
        item = json.loads(path.read_bytes())
        record = json.loads(item["fields"][0]["value"])
        sid, service = record["service_id"], record["service"]
        assert item["title"]=="Incus Borg "+sid
        assert sid not in seen and record["repository"] not in seen
        seen.update((sid,record["repository"]))
        old, points, before = check(root,record,sid,"provider")
        new, current, after = check(root,record,sid,"after")
        assert old.items() <= new.items()
        if old==new:
            retired.append(service)
            assert after("extract","--stdout","@repo::"+points[-1],"volumes/persist/marker")==b"primary\n"
            print("Retired history",sid,len(points),"points intact",flush=True)
            continue
        assert len(current) >= len(points)+2 and service not in live
        live.add(service)
        latest = "@repo::"+current[-1]
        assert "volumes/persist/sentinel" not in before("list","--short","@repo::"+points[-1]).decode().splitlines()
        assert after("extract","--stdout",latest,"volumes/persist/sentinel")==("restored-"+service+"\n").encode()
        for volume in ("persist","persist-data"):
            expected = hashlib.sha256((service+"/"+volume).encode()).hexdigest()
            assert after("extract","--stdout",latest,"volumes/"+volume+"/identity")== (expected+"\n").encode()
        print("Verified",sid,len(points),"old points plus",len(current)-len(points),
              "including",current[-1],new[current[-1]],flush=True)
    assert retired==["hostlab-restore-container"] and len(live)==3 and retired[0] in live
    print("All four histories and three independent scheduled sentinel extractions passed")


if __name__=="__main__":
    if not __debug__:
        raise SystemExit("test assertions must be enabled")
    os.umask(0o077)
    assert socket.gethostname()=="loss-reader" and os.geteuid()==0
    assert not Path("/var/lib/incus-backup").exists() and not Path("/var/lib/incus-backup-credentials").exists()
    assert subprocess.check_output(["findmnt","-no","SOURCE","--mountpoint","/offsite"]).strip()==b"incus_offsite"
    with tempfile.TemporaryDirectory() as directory:
        verify(Path(directory))
