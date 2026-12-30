"""Boot the common initrd with synthetic machine identities and disposable disks."""

import json
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def run(*args, **kwargs):
    return subprocess.check_output(args, **kwargs).decode().strip()


def boot(inputs, driver, identity):
    initrd, appender, kernel, qemu = map(Path, inputs)
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        image = work / "initrd"
        shutil.copyfile(initrd / "initrd", image)
        # Redirect the generated appender to a synthetic installation.
        script = (appender / "bin/append-initrd-secrets").read_text()
        assert script.count("/persist/hostid") == 1
        (work / "append").write_text(script.replace("/persist/hostid", "./hostid"))
        (work / "append").chmod(0o700)
        missing = subprocess.run(
            ["./append", image], cwd=work, check=False, capture_output=True
        )
        if missing.returncode == 0 or b"hostid" not in missing.stderr:
            raise RuntimeError("Appender did not reject a missing host ID")
        (work / "hostid").write_bytes(int(identity, 16).to_bytes(4, "little"))
        run("./append", image, cwd=work)

        # Supply a disposable pool before the real import, then check the
        # actual reset-root unit removed a write and preserved its sibling.
        overlay = work / "overlay"
        overlay.mkdir()

        def hook(unit, phase, body):
            drop = overlay / f"etc/systemd/system.control/{unit}.service.d/fixture.conf"
            drop.parent.mkdir(parents=True)
            drop.write_text(
                f"[Service]\nStandardOutput=tty\nStandardError=tty\nTTYPath=/dev/ttyS0\nExecStart{phase}=/bin/sh -e /{unit}\n"
            )
            (overlay / unit).write_text(body)

        hook(
            "zfs-import-fast",
            "Pre",
            """
echo "IMPORT-ID=$(hostid)"
udevadm settle
modprobe zfs
zpool create -m none fast /dev/disk/by-id/*synthetic
zfs create -o mountpoint=none fast/host
for dataset in root persist nix; do
    zfs create -o mountpoint=legacy fast/host/$dataset
done
zfs snapshot fast/host/root@blank
mkdir /probe
for dataset in root persist; do
    mount -t zfs fast/host/$dataset /probe
    touch /probe/marker
    umount /probe
done
zpool export fast
""",
        )
        hook(
            "reset-root",
            "Post",
            """
mount -t zfs fast/host/root /probe
test ! -e /probe/marker
umount /probe
mount -t zfs fast/host/persist /probe
test -f /probe/marker
echo "RESET-OK=$(hostid)"
poweroff -ff
""",
        )
        with image.open("ab") as out:
            subprocess.run(
                ["cpio", "-o", "-H", "newc", "--quiet"],
                cwd=overlay,
                input="".join(
                    f"{p.relative_to(overlay)}\n" for p in sorted(overlay.rglob("*"))
                ).encode(),
                stdout=out,
                check=True,
            )
        with (work / "disk").open("wb") as disk:
            disk.truncate(512 * 1024**2)
        cmd = [
            qemu / "bin/qemu-system-x86_64",
            "-accel",
            "tcg",
            "-cpu",
            "max",
            "-m",
            "1024",
            "-nic",
            "none",
            "-display",
            "none",
            "-serial",
            "stdio",
            "-no-reboot",
            "-kernel",
            kernel / "bzImage",
            "-initrd",
            image,
            "-append",
            "console=ttyS0 panic=1 rd.systemd.show_status=yes",
            "-drive",
            "if=none,id=test,file=disk,format=raw",
            "-device",
            f"{driver},drive=test,serial=synthetic",
        ]
        try:
            log = run(*cmd, cwd=work, timeout=150, stderr=subprocess.STDOUT)
        except subprocess.TimeoutExpired as err:
            raise RuntimeError(
                (err.output or b"").decode(errors="replace")[-3000:]
            ) from err
        if (
            "Successfully imported fast" not in log
            or f"RESET-OK={identity}" not in log
            or f"IMPORT-ID={identity}" not in log
        ):
            raise RuntimeError(log[-3000:])
        print(driver, identity, "passed", flush=True)


if __name__ == "__main__":
    reports = [
        json.loads(
            run(
                "nix",
                "eval",
                "--impure",
                "--json",
                "--file",
                HERE,
                "--argstr",
                "profile",
                profile,
                "report",
            )
        )
        for profile in ("physical", "vm")
    ]
    assert reports[0].pop("installer") != reports[1].pop("installer")
    assert reports[0] == reports[1]
    print(reports[0], flush=True)
    inputs = run(
        "nix-build",
        "--no-out-link",
        "--max-jobs",
        "1",
        "--cores",
        "1",
        HERE,
        "--argstr",
        "profile",
        "vm",
        "-A",
        "bootInputs",
    ).splitlines()
    boot(inputs, "virtio-blk-pci", "12345678")
    boot(inputs, "nvme", "789abcde")
