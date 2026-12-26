use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    time::Duration,
};
type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

mod network;

const STAGE: &str = "/.gateway-install";

fn check(ok: bool, msg: &str) -> Result {
    if !ok {
        return Err(msg.into());
    }
    Ok(())
}

fn run(prog: &str, args: &[&str]) -> Result {
    check(
        Command::new(prog).args(args).status()?.success(),
        &format!("{prog} failed"),
    )
}

fn output(prog: &str, args: &[&str]) -> Result<String> {
    let o = Command::new(prog)
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()?;
    check(o.status.success(), &format!("{prog} failed"))?;
    Ok(String::from_utf8(o.stdout)?.trim().to_owned())
}

fn read(p: &str) -> Result<String> {
    Ok(fs::read_to_string(p)?.trim().to_owned())
}

fn digest(p: &str) -> Result<String> {
    Ok(output("sha256sum", &[p])?
        .split_whitespace()
        .next()
        .ok_or("empty checksum")?
        .to_string())
}

fn prompt(msg: &str) -> Result<String> {
    print!("{msg} ");
    io::stdout().flush()?;
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s != "localhost"
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn parent(root: &str) -> Result<&'static str> {
    for dev in ["sda", "vda"] {
        if root.strip_prefix(&format!("/dev/{dev}")).is_some_and(|n| {
            !n.starts_with('0') && n.parse::<u32>().is_ok() && n.bytes().all(|b| b.is_ascii_digit())
        }) {
            return Ok(dev);
        }
    }
    Err("expected a plain partition on /dev/sda or /dev/vda".into())
}

fn disk(devname: &str) -> Result<String> {
    check(matches!(devname, "sda" | "vda"), "unsupported disk")?;
    let sectors = read(&format!("/sys/block/{devname}/size"))?;
    check(
        sectors.parse::<u64>()? >= 19531250,
        "disk must be at least 10 GB",
    )?;
    Ok(sectors)
}

fn choose<'a>(what: &str, choices: &[&'a str], check_only: bool) -> Result<&'a str> {
    match choices {
        [] => Err(format!("no eligible {what}").into()),
        [only] => Ok(only),
        _ => {
            let msg = format!("Select {what} [{}]", choices.join(", "));
            check(
                !check_only,
                &format!("{msg} requires interactive installation"),
            )?;
            let answer = prompt(&msg)?;
            choices
                .iter()
                .copied()
                .find(|c| *c == answer)
                .ok_or_else(|| "invalid selection".into())
        }
    }
}

// The Debian partition is identified by PARTUUID. A separate target must
// have a stable whole-disk identifier across kexec as well as the same size.
fn disk_identity(dev: &str, source: &str) -> Result<String> {
    let size = disk(dev)?;
    if dev == source {
        return Ok(size);
    }
    let path = format!("/dev/{dev}");
    let mut ids = Vec::new();
    for entry in fs::read_dir("/dev/disk/by-id")? {
        let link = entry?.path();
        if fs::canonicalize(&link).is_ok_and(|p| p == Path::new(&path)) {
            ids.push(link);
        }
    }
    ids.sort();
    let id = ids
        .first()
        .ok_or("missing target disk identifier")?
        .to_str()
        .ok_or("invalid disk id")?;
    check(!id.contains(char::is_whitespace), "invalid disk identifier")?;
    Ok(format!("{size} {id}"))
}

fn blank_disk(dev: &str) -> Result {
    let info = output(
        "lsblk",
        &[
            "-nr",
            "-o",
            "TYPE,FSTYPE,PTTYPE,MOUNTPOINTS",
            &format!("/dev/{dev}"),
        ],
    )?;
    check(
        info == "disk",
        "additional disk has partitions, mounts or filesystem signatures",
    )
}

fn select_disk(source: &'static str, check_only: bool) -> Result<&'static str> {
    let mut choices = vec![source];
    for entry in fs::read_dir("/sys/block")? {
        let path = entry?.path();
        if !path.join("device").exists()
            || path.ends_with(source)
            || fs::read_to_string(path.join("device/type"))
                .unwrap_or_default()
                .trim()
                == "5"
        {
            continue;
        }
        let dev = match path.file_name().and_then(|n| n.to_str()) {
            Some("sda") => "sda",
            Some("vda") => "vda",
            _ => return Err("unsupported additional disk".into()),
        };
        blank_disk(dev)?;
        disk_identity(dev, source)?;
        choices.push(dev);
    }
    choose("installation disk", &choices, check_only)
}

fn param(name: &str) -> Result<String> {
    read("/proc/cmdline")?
        .split_whitespace()
        .find_map(|v| v.strip_prefix(name))
        .map(str::to_owned)
        .ok_or_else(|| "missing installer parameter".into())
}

fn prepare(args: &[String]) -> Result {
    check(
        args.is_empty() || args == ["--check"] || args == ["--fresh"],
        "usage: gateway-install [--check | --fresh]",
    )?;
    env::set_var(
        "PATH",
        "/run/current-system/sw/bin:/usr/sbin:/usr/bin:/sbin:/bin",
    );
    check(output("id", &["-u"])? == "0", "run as root")?;
    // Decide once. An upgrade error must never enter the destructive path.
    let check_only = args == ["--check"];
    if args != ["--fresh"]
        && Path::new("/etc/gateway-version").try_exists()?
        && Path::new("/run/current-system").try_exists()?
        && Path::new("/var/lib/gateway/console.hash").try_exists()?
    {
        return upgrade(check_only);
    }
    println!(
        "Fresh installation erases the entire selected disk, including any existing Tailscale identity."
    );
    check(
        output("systemd-detect-virt", &["--vm"])? == "kvm",
        "expected KVM",
    )?;
    check(
        read("/proc/sys/kernel/kexec_load_disabled")? == "0"
            && read("/sys/kernel/kexec_loaded")? == "0",
        "kexec unavailable or already loaded",
    )?;
    if Path::new("/sys/kernel/security/lockdown").exists() {
        check(
            read("/sys/kernel/security/lockdown")?.contains("[none]"),
            "kernel lockdown active",
        )?;
    }
    let mem = read("/proc/meminfo")?
        .split_whitespace()
        .nth(1)
        .ok_or("missing MemTotal")?
        .parse::<u64>()?;
    check(mem >= 800000, "requires a 1 GiB VM or larger")?;
    check(
        fs::metadata("nix-store.squashfs")?.len() <= 535 * 1024 * 1024,
        "compressed store exceeds the tested installer memory budget",
    )?;
    let root = output("findmnt", &["-no", "SOURCE", "/"])?;
    let source = parent(&root)?;
    run("lsblk", &["-o", "NAME,SIZE,TYPE,FSTYPE,MOUNTPOINTS"])?;
    let dev = select_disk(source, check_only)?;
    let identity = disk_identity(dev, source)?;
    println!("Selected disk /dev/{dev}");
    if dev != source {
        println!("The source /dev/{source} will retain Debian and a root-only staging copy including the password hash. Select /dev/{dev} in firmware after installation.");
    }
    check(
        output("findmnt", &["-no", "FSTYPE", "/"])? == "ext4",
        "expected plain ext4 root",
    )?;
    let uuid = output("blkid", &["-s", "PARTUUID", "-o", "value", &root])?;
    check(
        uuid.len() == 36 && uuid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
        "expected GPT partition UUID",
    )?;
    let network = network::discover(check_only)?;
    let current = read("/proc/sys/kernel/hostname")?;
    let default = if valid(&current) { &current } else { "" };
    println!("Default hostname: {default}");
    run("sha256sum", &["--check", "SHA256SUMS"])?;
    check(
        !Path::new(STAGE).exists(),
        "staging directory already exists, inspect it first",
    )?;
    let available = output("df", &["-B1", "--output=avail", "/"])?;
    let free = available
        .lines()
        .last()
        .ok_or("missing free space")?
        .trim()
        .parse::<u64>()?;
    check(
        free > fs::metadata("nix-store.squashfs")?.len() + 64 * 1024 * 1024,
        "insufficient staging space on /",
    )?;
    if check_only {
        return Ok(());
    }
    check(
        prompt(&format!(
            "Proceed with a fresh install on /dev/{dev}? Type INSTALL:"
        ))? == "INSTALL",
        "cancelled",
    )?;
    let answer = prompt(&format!(
        "Gateway hostname [{default}] (one lowercase DNS label):"
    ))?;
    let name = if answer.is_empty() { default } else { &answer };
    check(valid(name), "invalid hostname")?;
    println!("Set a strong password for the installed root console. SSH will be disabled.");
    let hash = output(
        "./lib/ld-linux-x86-64.so.2",
        &["--library-path", "./lib", "./openssl", "passwd", "-6"],
    )?;
    check(
        hash.starts_with("$6$") && !hash.contains(char::is_whitespace),
        "invalid password hash",
    )?;
    let confirmation = format!("ERASE /dev/{dev} {name}");
    println!("All partitions on /dev/{dev} will be destroyed. Verify console and rescue access.");
    check(
        prompt(&format!("Type {confirmation} to continue:"))? == confirmation,
        "cancelled",
    )?;
    // Only the small kernel and initrd pass through kexec. The next kernel
    // reads this copy from Debian before disko can touch the partition table.
    fs::create_dir(STAGE)?;
    fs::set_permissions(STAGE, fs::Permissions::from_mode(0o700))?;
    let result = (|| -> Result {
        let image = format!("{STAGE}/nix-store.squashfs");
        fs::copy("nix-store.squashfs", &image)?;
        let sum = digest(&image)?;
        check(
            read("SHA256SUMS")?
                .lines()
                .any(|l| l == format!("{sum}  nix-store.squashfs")),
            "staging copy mismatch",
        )?;
        let manifest = format!("{STAGE}/manifest");
        fs::write(
            &manifest,
            format!("{identity}\n{name}\n{hash}\n{sum}\n{network}"),
        )?;
        run("sync", &[])?;
        let line = format!(
            "--command-line={} gateway.disk={dev} gateway.part={} gateway.digest={}",
            read("params")?,
            uuid,
            digest(&manifest)?
        );
        run(
            "./lib/ld-linux-x86-64.so.2",
            &[
                "--library-path",
                "./lib",
                "./kexec",
                "-l",
                "kernel",
                "--initrd=initrd",
                &line,
            ],
        )?;
        Ok(())
    })();
    if result.is_err() {
        fs::remove_dir_all(STAGE)?;
    }
    result?;
    println!("Kernel loaded. Follow the VPS console until the gateway login prompt.");
    run("systemctl", &["kexec"])
}

fn validate(dir: &str) -> Result<(String, String, String)> {
    let path = format!("{dir}/manifest");
    check(
        digest(&path)? == param("gateway.digest=")?,
        "manifest mismatch",
    )?;
    let data = read(&path)?;
    let fields: Vec<_> = data.splitn(5, '\n').collect();
    let source = fs::canonicalize(format!("/dev/disk/by-partuuid/{}", param("gateway.part=")?))?;
    let source = parent(&source.to_string_lossy())?;
    check(
        fields.len() == 5
            && fields[4].starts_with("[Match]\n")
            && fields[0] == disk_identity(&param("gateway.disk=")?, source)?
            && valid(fields[1])
            && fields[2].starts_with("$6$"),
        "invalid install manifest",
    )?;
    check(
        digest(&format!("{dir}/nix-store.squashfs"))? == fields[3],
        "RAM image checksum failed",
    )?;
    Ok((
        fields[1].into(),
        fields[2].into(),
        format!("{}\n", fields[4]),
    ))
}

fn stage() -> Result {
    let uuid = param("gateway.part=")?;
    check(
        uuid.len() == 36 && uuid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
        "bad partition UUID",
    )?;
    let path = format!("/dev/disk/by-partuuid/{uuid}");
    for _ in 0..150 {
        if Path::new(&path).exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    check(
        Path::new(&format!("/dev/{}", param("gateway.disk=")?)).exists(),
        "disk changed",
    )?;
    fs::create_dir("/debian")?;
    run(
        "mount",
        &[
            "-t",
            "ext4",
            "-o",
            "ro,noload,nosuid,nodev,noexec",
            &path,
            "/debian",
        ],
    )?;
    for file in ["manifest", "nix-store.squashfs"] {
        fs::copy(
            format!("/debian{STAGE}/{file}"),
            format!("/sysroot/iso/{file}"),
        )?;
    }
    run("umount", &["/debian"])?;
    validate("/sysroot/iso")?;
    println!("Verified Gateway payload in RAM");
    Ok(())
}

fn install() -> Result {
    let (name, hash, network) = validate("/iso")?;
    check(
        output("findmnt", &["-no", "FSTYPE", "/iso"])? == "tmpfs",
        "payload must reside in tmpfs",
    )?;
    // Recheck the digest and storage after switch-root, before destructive I/O.
    check(
        read("/proc/swaps")?.lines().count() == 1,
        "unexpected active swap",
    )?;
    let dev = param("gateway.disk=")?;
    let source = fs::canonicalize(format!("/dev/disk/by-partuuid/{}", param("gateway.part=")?))?;
    if parent(&source.to_string_lossy())? != dev {
        blank_disk(&dev)?;
    }
    println!("Installing {name} to /dev/{dev}");
    run(&format!("/etc/gateway-disko-{dev}"), &[])?;
    check(
        output("findmnt", &["-no", "SOURCE", "/mnt"])? == format!("/dev/{dev}3"),
        "unexpected target",
    )?;
    fs::create_dir_all("/mnt/etc/systemd/network")?;
    fs::write(format!("/mnt{}", network::FILE), network)?;
    fs::write("/mnt/etc/hostname", format!("{name}\n"))?;
    fs::create_dir_all("/mnt/var/lib/gateway")?;
    fs::set_permissions("/mnt/var/lib/gateway", fs::Permissions::from_mode(0o700))?;
    fs::write("/mnt/var/lib/gateway/console.hash", format!("{hash}\n"))?;
    fs::set_permissions(
        "/mnt/var/lib/gateway/console.hash",
        fs::Permissions::from_mode(0o600),
    )?;
    let system = fs::canonicalize(format!("/etc/gateway-system-{dev}"))?;
    env::set_var("NIX_CONFIG", "substituters =");
    run(
        "nixos-install",
        &[
            "--no-root-passwd",
            "--no-channel-copy",
            "--system",
            system.to_str().ok_or("bad system path")?,
        ],
    )?;
    run("sync", &[])?;
    println!("Gateway installation complete for {name}");
    run("systemctl", &["--no-block", "reboot"])
}

fn main() -> Result {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("prepare") => prepare(&args[1..]),
        Some("stage") => stage(),
        Some("install") => install(),
        _ => Err("unknown phase".into()),
    }
}

#[test]
fn hostnames() {
    for name in [
        "",
        "A",
        "-a",
        "a-",
        "a.b",
        "a b",
        "a/b",
        "localhost",
        &"a".repeat(64),
    ] {
        assert!(!valid(name))
    }
    for name in ["a", "exit-nl-1", &"a".repeat(63)] {
        assert!(valid(name))
    }
}

#[test]
fn disk_names() {
    assert_eq!(parent("/dev/vda2").unwrap(), "vda");
    assert_eq!(parent("/dev/sda12").unwrap(), "sda");
    for invalid in [
        "/dev/sda",
        "/dev/vda0",
        "/dev/sdb1",
        "/dev/mapper/root",
        "/dev/vda2p1",
    ] {
        assert!(parent(invalid).is_err());
    }
}

mod upgrade;
use upgrade::upgrade;

#[test]
fn automatic_selection() {
    assert_eq!(choose("disk", &["sda"], true).unwrap(), "sda");
    assert!(choose("disk", &[], false).is_err());
    assert!(choose("WAN", &["wan0", "wan1"], true).is_err());
}
