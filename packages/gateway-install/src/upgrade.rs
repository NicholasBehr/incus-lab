// Reuse the offline installer's store without booting it or running disko.
use super::*;
use std::fs::File;
const PROFILE: &str = "/nix/var/nix/profiles/system";

fn import(target: &str) -> Result {
    let tmp = output("mktemp", &["-d", "/run/gateway.XXXXXXXX"])?;
    let store = format!("{tmp}/nix/store");
    let lower = format!("{tmp}/payload");
    for dir in [
        &store,
        &lower,
        &format!("{tmp}/upper"),
        &format!("{tmp}/work"),
    ] {
        fs::create_dir_all(dir)?;
    }
    run(
        "mount",
        &[
            "-t",
            "squashfs",
            "-o",
            "loop,ro,nodev,nosuid,noexec",
            "nix-store.squashfs",
            &lower,
        ],
    )?;
    let result = (|| -> Result {
        let opts = format!("lowerdir={lower},upperdir={tmp}/upper,workdir={tmp}/work");
        run("mount", &["-t", "overlay", "-o", &opts, "overlay", &store])?;
        let db = format!("local?root={tmp}");
        let result = (|| -> Result {
            let registration = File::open(format!("{store}/nix-path-registration"))?;
            check(
                Command::new("nix-store")
                    .args(["--store", &db, "--load-db"])
                    .stdin(registration)
                    .status()?
                    .success(),
                "payload registration failed",
            )?;
            run(
                "nix",
                &[
                    "--extra-experimental-features",
                    "nix-command",
                    "copy",
                    "--from",
                    &db,
                    "--no-check-sigs",
                    target,
                ],
            )
        })();
        run("umount", &[&store])?;
        result
    })();
    run("umount", &[&lower])?;
    if result.is_ok() {
        fs::remove_dir_all(tmp)?;
    }
    result
}

pub(super) fn upgrade(check_only: bool) -> Result {
    // The source store is a temporary, read-only release. Never GC it.
    env::set_var("NIX_CONFIG", "min-free = 0\nsubstituters =");
    let version = read("/etc/gateway-version")?;
    let hostname = read("/etc/hostname")?;
    check(
        valid(&hostname) && Path::new("/var/lib/gateway/console.hash").is_file(),
        "unrecognized gateway",
    )?;
    check(
        Path::new(network::FILE).is_file(),
        "missing persistent gateway network configuration",
    )?;
    println!("Preserving network configuration, console password and Tailscale identity.");
    let lock = File::create("/run/gateway-upgrade.lock")?;
    lock.try_lock()?;
    run("sha256sum", &["--check", "SHA256SUMS"])?;
    let root = output("findmnt", &["-no", "SOURCE", "/"])?;
    let dev = parent(&root)?;
    check(
        root == format!("/dev/{dev}3")
            && output("findmnt", &["-n", "-o", "SOURCE", "-M", "/boot"])? == format!("/dev/{dev}2"),
        "unexpected gateway mounts",
    )?;
    let target = read(&format!("system-{dev}"))?;
    check(
        target.starts_with("/nix/store/")
            && !target[11..].contains('/')
            && target.contains("-nixos-system-"),
        "invalid system path",
    )?;
    let old = fs::canonicalize(PROFILE)?;
    let active = fs::canonicalize("/run/current-system")?;
    let next = read("VERSION")?;
    println!("Gateway {hostname}: {version} -> {next}");
    if old == Path::new(&target) {
        println!(
            "{}",
            if old == active {
                "Already running this generation."
            } else {
                "Already staged. Reboot to activate."
            }
        );
        return Ok(());
    }
    check(
        old == active,
        "another generation is pending, inspect the system profile",
    )?;
    if check_only {
        return Ok(());
    }
    check(
        prompt(&format!(
            "Keep local state and stage the next boot? Type UPGRADE {hostname} to continue:"
        ))? == format!("UPGRADE {hostname}"),
        "cancelled",
    )?;
    import(&target)?;
    check(
        read(&format!("{target}/etc/gateway-version"))? == next,
        "version mismatch",
    )?;
    let set = |path: &str| run("nix-env", &["-p", PROFILE, "--set", path]);
    let boot = |path: &str| run(&format!("{path}/bin/switch-to-configuration"), &["boot"]);
    set(&target)?;
    if let Err(error) = boot(&target) {
        let previous = old.to_str().ok_or("invalid previous system path")?;
        set(previous)?;
        boot(previous)?;
        return Err(error);
    }
    println!("Staged. Reboot when ready. The previous generation remains in GRUB.");
    Ok(())
}
