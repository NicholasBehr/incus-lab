//! Initialize an empty service-owned media filesystem or validate it without writes.
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::{chown, MetadataExt, PermissionsExt},
    path::Path,
    process::Command,
};

const MARKER: &str = ".incus-media-v2";
const SYNC: u32 = 1904;
const READER: u32 = 1905;

// Each SFTP jail is a single filesystem for protected hardlinks.
const LAYOUT: &[(&str, u32, u32, u32)] = &[
    ("", 0, 0, 0o711),
    (".incoming", SYNC, SYNC, 0o700),
    ("movies", 0, 0, 0o755),
    ("movies/torrents", 0, 0, 0o755),
    ("movies/media", 0, 0, 0o755),
    ("movies/torrents/movies", SYNC, 1901, 0o2750),
    ("movies/media/movies", 1901, READER, 0o2750),
    ("tv", 0, 0, 0o755),
    ("tv/torrents", 0, 0, 0o755),
    ("tv/media", 0, 0, 0o755),
    ("tv/torrents/tv", SYNC, 1902, 0o2750),
    ("tv/media/tv", 1902, READER, 0o2750),
];
mod pair;

fn ensure(ok: bool, msg: impl Into<String>) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(msg.into()))
    }
}

fn mount(info: &str, project: &str, source: &str, reader: bool) -> io::Result<()> {
    ensure(
        matches!(project, "prod" | "test")
            && source.strip_suffix("-data").is_some_and(|name| {
                !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }),
        "invalid project or media source",
    )?;
    let mut found = false;
    for line in info.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let Some(path) = fields.get(4) else { continue };
        ensure(!path.starts_with("/data/"), "nested mount under /data")?;
        if *path != "/data" {
            continue;
        }
        let mode = if reader { "ro" } else { "rw" };
        let expected =
            ["fast", "bulk"].map(|pool| format!("{pool}/incus/custom/{project}_{source}"));
        let mut fs = line
            .split_once(" - ")
            .map(|(_, s)| s)
            .unwrap_or("")
            .split_whitespace();
        ensure(
            !found
                && fields[3] == "/"
                && fields
                    .get(5)
                    .is_some_and(|s| s.split(',').any(|o| o == mode))
                && fs.next() == Some("zfs")
                && fs
                    .next()
                    .is_some_and(|device| expected.iter().any(|name| name == device)),
            "wrong /data mount, source or access mode",
        )?;
        found = true;
    }
    ensure(found, "missing /data mount")
}

fn no_acl(path: &Path) -> io::Result<()> {
    let output = Command::new(option_env!("GETFACL").unwrap_or("getfacl"))
        .args(["-cps", "--"])
        .arg(path)
        .output()?;
    ensure(
        output.status.success() && output.stdout.is_empty(),
        format!("unexpected ACL or unreadable {}", path.display()),
    )
}

fn layout(base: &Path, identity: &str, init: bool) -> io::Result<()> {
    let marker = base.join(MARKER);
    if init && fs::symlink_metadata(&marker).is_err() {
        ensure(
            fs::read_dir(base)?
                .all(|entry| entry.is_ok_and(|e| e.file_name() == ".incus-service-volume")),
            "refusing non-empty unmarked media volume",
        )?;
        no_acl(base)?;
        for &(dir, uid, gid, mode) in LAYOUT {
            let path = base.join(dir);
            if !dir.is_empty() {
                fs::create_dir(&path)?;
            }
            chown(&path, Some(uid), Some(gid))?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
        let mut file = fs::File::create_new(&marker)?;
        file.write_all(identity.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(0o444))?;
        file.sync_all()?;
    }
    for &(dir, uid, gid, mode) in LAYOUT {
        let path = base.join(dir);
        let m = fs::symlink_metadata(&path)?;
        ensure(
            m.is_dir() && (m.uid(), m.gid(), m.mode() & 0o7777) == (uid, gid, mode),
            format!("invalid media directory {}", path.display()),
        )?;
        no_acl(&path)?;
    }
    let m = fs::symlink_metadata(&marker)?;
    ensure(
        m.is_file()
            && m.uid() == 0
            && m.gid() == 0
            && m.nlink() == 1
            && m.mode() & 0o7777 == 0o444
            && m.len() == identity.len() as u64
            && fs::read_to_string(&marker)? == identity,
        "invalid media marker",
    )
}

fn check_client(role: &str) -> io::Result<()> {
    let cat = match role {
        "radarr" => "movies",
        "sonarr" => "tv",
        _ => return Err(io::Error::other("invalid client")),
    };
    if !Path::new("/persist/library-keys/known_hosts").try_exists()? {
        return ensure(
            !Path::new(&format!("/persist/{role}/connections.json")).try_exists()?,
            "missing library credentials",
        );
    }
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    ensure(
        mounts.lines().any(|l| {
            l.split_whitespace().nth(4) == Some("/data")
                && l.contains(&format!(" - fuse.sshfs media-{role}@media-library:/ "))
        }),
        "missing or wrong SSHFS library",
    )?;
    for tree in ["media", "torrents"] {
        ensure(
            fs::symlink_metadata(format!("/data/{tree}/{cat}"))?.is_dir(),
            "wrong category",
        )?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    if args.get(1).is_some_and(|a| a == "pair") {
        return pair::run(&args[2..]);
    }
    if args.len() == 3 && args[1] == "check-client" {
        return check_client(&args[2]);
    }
    if args.len() == 3 && args[1] == "health" {
        if !fs::read_dir("/sys/class/net")?
            .any(|p| p.is_ok_and(|v| v.file_name().as_encoded_bytes().starts_with(b"e")))
        {
            return Ok(());
        }
        if args[2] == "media-library" {
            return ensure(
                Command::new("/run/current-system/sw/bin/systemctl")
                    .args(["is-active", "--quiet", "library-sftp"])
                    .status()?
                    .success(),
                "SFTP inactive",
            );
        }
        return check_client(&args[2]);
    }
    // The persistence guard has already checked this marker against Incus.
    if args.len() == 2 && args[1] == "check-service" {
        let marker = fs::read_to_string("/persist/.incus-service-volume")?;
        let mut fields = marker.split(':');
        let project = fields.next().unwrap_or_default();
        let name = fields.next().unwrap_or_default();
        let source = &format!("{name}-data");
        ensure(
            fs::read_to_string("/data/.incus-service-volume")?.trim_end()
                == format!("{project}:{name}:data:{source}"),
            "wrong service data marker",
        )?;
        mount(
            &fs::read_to_string("/proc/self/mountinfo")?,
            project,
            source,
            false,
        )?;
        return layout(Path::new("/data"), &format!("{project}:{source}\n"), true);
    }
    let [_, action, project, source] = args.as_slice() else {
        return Err(io::Error::other(
            "usage: media-storage init|check-writer|check-reader PROJECT VOLUME",
        ));
    };
    ensure(
        matches!(action.as_str(), "init" | "check-writer" | "check-reader"),
        "unknown media operation",
    )?;
    mount(
        &fs::read_to_string("/proc/self/mountinfo")?,
        project,
        source,
        action == "check-reader",
    )?;
    layout(
        Path::new("/data"),
        &format!("{project}:{source}\n"),
        action == "init",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_mount_only() {
        let line =
            "7 1 0:2 / /data rw,nosuid shared:1 - zfs bulk/incus/custom/test_mc-library-data rw";
        assert!(mount(line, "test", "mc-library-data", false).is_ok());
        assert!(mount(
            &line.replace("rw,nosuid", "ro,nosuid"),
            "test",
            "mc-library-data",
            true
        )
        .is_ok());
        assert!(mount(line, "test", "mc-library-data", true).is_err());
        assert!(mount(line, "default", "mc-library-data", false).is_err());
        assert!(mount(line, "prod", "mc-library-data", false).is_err());
        assert!(mount(
            &line.replace("test_mc-library-data", "prod_media"),
            "prod",
            "media",
            false
        )
        .is_err());
        assert!(mount(
            &line.replace("test_mc-library-data", "prod_library-data"),
            "prod",
            "library-data",
            false
        )
        .is_ok());
        assert!(mount(
            &line.replace("bulk/incus", "fast/incus"),
            "test",
            "mc-library-data",
            false
        )
        .is_ok());
        for bad in [
            String::new(),
            line.replace("zfs", "ext4"),
            line.replace("bulk/incus", "unknown/incus"),
            line.replace("test_mc-library-data", "test_other"),
            line.replace(" / /", " /sub /"),
            format!("{line}\n{line}"),
            format!("{line}\n{}", line.replace("/data", "/data/media")),
        ] {
            assert!(mount(&bad, "test", "mc-library-data", false).is_err());
        }
    }
}
