"""Synthetic forward releases for the disposable live deployment scripts."""

import io
import json
import tarfile


def revisions(run, repo, folder):
    commits = []
    for version in ("1.0.1", "1.0.2"):
        (folder / "VERSION").write_text(version + "\n")
        run(
            "git",
            "-C",
            repo,
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@invalid",
            "commit",
            "-am",
            version,
        )
        commits.append(run("git", "-C", repo, "rev-parse", "HEAD").strip())
    return commits


def images(mutate, incus, work, metadata, rootfs, kind, commits):
    result = []
    for index, rev in enumerate(commits, 1):
        alias = f"fixture-step-{kind}-{index}"
        archive = work / f"{alias}.tar.xz"
        with tarfile.open(metadata) as source, tarfile.open(archive, "w:xz") as target:
            for member in source.getmembers():
                if member.name.lstrip("./") != "service-source-revision":
                    target.addfile(member, source.extractfile(member) if member.isfile() else None)
            content = (rev + "\n").encode()
            item = tarfile.TarInfo("./service-source-revision")
            item.size = len(content)
            target.addfile(item, io.BytesIO(content))
        mutate(
            "image",
            "import",
            archive,
            rootfs,
            "--alias",
            alias,
            f"user.service.kind={kind}",
            "user.service.repository=synthetic/fixture",
            f"user.service.revision={rev}",
            f"user.service.version=1.0.{index}",
            f"user.service.artifact-{index + 1}=verified",
        )
        rows = json.loads(incus("image", "list", "--format=json"))
        result.append(
            next(i["fingerprint"] for i in rows if any(a["name"] == alias for a in i["aliases"]))
        )
    return result
