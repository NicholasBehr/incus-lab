use super::*;

pub(super) fn host() -> Result<String> {
    let host = fs::read_to_string("/proc/sys/kernel/hostname")?;
    Ok(name(host.trim().split('.').next().ok_or("Missing hostname")?)?.to_owned())
}
fn platform(system: &Path) -> Result<Value> {
    let manifest = value(system.join("etc/incus-platform.json")).map_err(|e| {
        format!(
            "Missing host platform manifest in {} ({e}). Use the manual boot procedure.",
            system.display()
        )
    })?;
    require(
        manifest["protocol"] == 1
            && manifest["host"] == host()?
            && manifest["secureBoot"].is_boolean(),
        "Wrong host or incompatible host management protocol",
    )?;
    Ok(manifest)
}
fn same_platform(old: &Value, new: &Value) -> Result<()> {
    for key in [
        "incus",
        "zfs",
        "stateVersion",
        "host",
        "secureBoot",
        "protocol",
    ] {
        require(!old[key].is_null() && old[key]==new[key],&format!("{key} compatibility boundary changed. Use the manual migration and recovery procedure."))?;
    }
    Ok(())
}
pub(super) fn compatible(from: &Path, target: &Path) -> Result<bool> {
    require(
        target.parent() == Some(Path::new("/nix/store"))
            && target.join("bin/switch-to-configuration").is_file(),
        "Invalid system path",
    )?;
    same_platform(&platform(from)?, &platform(target)?)?;
    for file in ["kernel", "initrd", "kernel-modules", "firmware"] {
        if fs::canonicalize(from.join(file))? != fs::canonicalize(target.join(file))? {
            return Ok(true);
        }
    }
    Ok(fs::read(from.join("kernel-params"))? != fs::read(target.join("kernel-params"))?)
}

// Incus list includes volatile counters. Pin only the guest identity, state
// and disk devices which must survive an update.
fn identity(rows: &Value) -> Result<Value> {
    let mut result = json!({});
    for row in rows.as_array().ok_or("Invalid Incus inventory")? {
        let id = name(s(&row["name"])?)?;
        let uuid = s(&row["config"]["volatile.uuid"])?;
        let status = s(&row["status"])?;
        require(
            matches!(status, "Running" | "Stopped") && !uuid.is_empty() && result[id].is_null(),
            "Incus guest changing state or invalid identity",
        )?;
        let disks = row["expanded_devices"]
            .as_object()
            .ok_or("Missing guest devices")?
            .iter()
            .filter(|(_, v)| v["type"] == "disk")
            .collect::<BTreeMap<_, _>>();
        result[id] = json!({"uuid":uuid,"status":status,"image":row["config"]["volatile.base_image"],
              "generation":row["config"]["volatile.uuid.generation"],
              "autostart":row["config"]["boot.autostart"], "disks":disks});
    }
    Ok(result)
}
pub(super) fn guests() -> Result<Value> {
    identity(&decode(read(
        "incus",
        &[
            "--force-local",
            "list",
            "--project",
            "prod",
            "--format=json",
        ],
    )?)?)
}

fn space(path: &str, min: u64) -> Result<()> {
    let free = read("df", &["-B1", "--output=avail", path])?;
    let bytes = free
        .lines()
        .last()
        .ok_or("Missing disk usage")?
        .trim()
        .parse::<u64>()?;
    require(
        bytes >= min,
        &format!("Insufficient free space at {path}. Need {min} bytes."),
    )?;
    println!("{path:<12} {:>7.2} GiB free", bytes as f64 / 1073741824.0);
    Ok(())
}
fn mounted(path: &str) -> Result<()> {
    let options = read("findmnt", &["-n", "-o", "OPTIONS", "-M", path])
        .map_err(|_| format!("Missing mount {path}"))?;
    require(
        options.split(',').any(|option| option == "rw"),
        &format!("Mount {path} must be writable"),
    )
}
fn disks(manifest: &Value) -> Result<()> {
    let host = value("/etc/incus-host.json")?;
    require(
        host["host"] == manifest["host"],
        "Incorrect host capabilities",
    )?;
    let pools = host["pools"].as_array().ok_or("Missing pools")?;
    require(pools.contains(&json!("fast")), "Missing fast pool")?;
    for pool in pools {
        let pool = name(s(pool)?)?;
        require(
            read("zpool", &["list", "-H", "-o", "health", pool])? == "ONLINE",
            &format!("Pool {pool} is unhealthy"),
        )?;
    }
    read("zfs", &["list", "-H", "-o", "name", "fast/host/root@blank"])
        .map_err(|_| "Missing fast/host/root@blank")?;
    for path in ["/persist", "/nix"] {
        mounted(path)?;
        space(path, 2 << 30)?;
    }
    let esps: &[&str] = if manifest["secureBoot"] == true {
        let flag =
            fs::read("/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c")?;
        require(
            flag.get(4) == Some(&1) && Path::new("/persist/secureboot/keys").is_dir(),
            "Secure Boot enforcement or signing keys missing",
        )?;
        &["/boot", "/boot1", "/boot2", "/boot3"]
    } else {
        &["/boot"]
    };
    for path in esps {
        mounted(path)?;
        space(path, 64 << 20)?;
    }
    Ok(())
}
pub(super) fn quiet() -> Result<()> {
    let jobs = read(
        "systemctl",
        &[
            "list-units",
            "--no-legend",
            "--plain",
            "--state=active,activating,deactivating",
            "backup-console-*.service",
            "guest-image-sync.service",
            "backup-guests*.service",
            "nixos-rebuild*.service",
        ],
    )?;
    require(
        jobs.is_empty(),
        &format!("Host jobs in progress. Retry after they finish.\n{jobs}"),
    )
}

pub(super) fn system_health() -> Result<()> {
    let system = current()?;
    let platform = platform(&system)?;
    println!("Host {}   system {}", host()?, system.display());
    let rev = revision_for(&system);
    if rev != "unknown" {
        println!("Revision {rev}");
    }
    transaction::automatic::policy()?;
    disks(&platform)?;
    read("systemctl", &["is-active", "incus.service"])?;
    if system
        .join("etc/systemd/system/tailscaled.service")
        .exists()
    {
        read("systemctl", &["is-active", "tailscaled.service"])?;
        let status = decode(read("tailscale", &["status", "--json"])?)?;
        require(status["BackendState"] == "Running", "Tailscale is offline")?;
    }
    let timers = system.join("etc/systemd/system/timers.target.wants");
    for entry in fs::read_dir(timers)? {
        let entry = entry?;
        let unit = entry.file_name();
        let unit = unit.to_str().ok_or("Invalid timer")?;
        if unit.starts_with("backup-guests") || unit == "guest-image-sync.timer" {
            read("systemctl", &["is-active", unit])
                .map_err(|_| format!("Timer inactive {unit}"))?;
        }
    }
    println!("Host boot, storage, Incus and declared timers checked.");
    Ok(())
}

pub(super) fn doctor(locked: Option<&str>) -> Result<()> {
    system_health()?;
    if locked.is_none() {
        require(
            !Path::new("/var/lib/incus-backup/journals/.lifecycle").try_exists()?,
            "Unresolved lifecycle marker. Reconcile first.",
        )?;
    }
    let live = guests()?;
    if live != json!({}) {
        let mut cmd = Command::new(RUNNER);
        cmd.env("INCUS_HOST_PREFLIGHT", "1")
            .arg(if locked.is_none() { "doctor" } else { "health" });
        if let Some(id) = locked {
            cmd.env("INCUS_HOST_HEALTH_OWNER", id);
        }
        checked(&mut cmd)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_incompatible_platform_changes() {
        let original = json!({"host":"test","secureBoot":false,"protocol":1,"stateVersion":"26.11","incus":"1","zfs":"2"});
        same_platform(&original, &original).unwrap();
        for key in [
            "host",
            "secureBoot",
            "protocol",
            "stateVersion",
            "incus",
            "zfs",
        ] {
            let mut changed = original.clone();
            changed[key] = json!("other");
            assert!(same_platform(&original, &changed).is_err());
        }
    }
    #[test]
    fn detect_changed_guests_and_volumes() {
        let mut rows = json!([{"name":"app","config":{"volatile.uuid":"a"},"status":"Running","expanded_devices":{"persist":{"type":"disk","source":"old"}}}]);
        let old = identity(&rows).unwrap();
        rows[0]["expanded_devices"]["persist"]["source"] = json!("new");
        assert_ne!(old, identity(&rows).unwrap());
        rows[0]["status"] = json!("Starting");
        assert!(identity(&rows).is_err());
    }
}
