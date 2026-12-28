//! Initialize an empty external media filesystem or validate it without writes.
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::{chown, MetadataExt, PermissionsExt},
    path::Path,
    process::Command,
};

const MARKER: &str = ".incus-media-v1";
const SYNC: u32 = 1904;
const READER: u32 = 1905;

// Parents stay root-owned. Only the category owner can manage the library.
// Group write on incoming releases permits Linux protected hardlinks.
const LAYOUT: &[(&str, u32, u32, u32)] = &[
    ("", 0, 0, 0o711),
    (".incoming", SYNC, SYNC, 0o700),
    ("torrents", 0, 0, 0o711),
    ("torrents/movies", SYNC, 1901, 0o2770),
    ("torrents/tv", SYNC, 1902, 0o2770),
    ("media", 0, 0, 0o755),
    ("media/movies", 1901, READER, 0o2750),
    ("media/tv", 1902, READER, 0o2750),
];

fn ensure(ok: bool, msg: impl Into<String>) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(msg.into()))
    }
}

fn mount(info: &str, project: &str, source: &str, reader: bool) -> io::Result<()> {
    ensure(
        match project {
            "prod" => source == "library",
            "test" => {
                !source.is_empty()
                    && source != "library"
                    && source
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }
            _ => false,
        },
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
        let expected = format!("bulk/incus/custom/{project}_{source}");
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
                && fs.next() == Some(expected.as_str()),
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
            fs::read_dir(base)?.next().is_none(),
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

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    // The persistence guard has already checked this marker against Incus.
    if args.len() == 2 && args[1] == "check-service" {
        let marker = fs::read_to_string("/persist/.incus-service-volume")?;
        let project = marker.split(':').next().unwrap_or_default();
        let source = match project {
            "prod" => "library",
            "test" => "mc-library",
            _ => return Err(io::Error::other("unknown service project")),
        };
        mount(
            &fs::read_to_string("/proc/self/mountinfo")?,
            project,
            source,
            false,
        )?;
        return layout(
            Path::new("/data"),
            &format!("{project}:bulk:{source}\n"),
            false,
        );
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
        &format!("{project}:bulk:{source}\n"),
        action == "init",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_mount_only() {
        let line = "7 1 0:2 / /data rw,nosuid shared:1 - zfs bulk/incus/custom/test_mc-library rw";
        assert!(mount(line, "test", "mc-library", false).is_ok());
        assert!(mount(
            &line.replace("rw,nosuid", "ro,nosuid"),
            "test",
            "mc-library",
            true
        )
        .is_ok());
        assert!(mount(line, "test", "mc-library", true).is_err());
        assert!(mount(line, "default", "mc-library", false).is_err());
        assert!(mount(line, "prod", "mc-library", false).is_err());
        assert!(mount(
            &line.replace("test_mc-library", "prod_media"),
            "prod",
            "media",
            false
        )
        .is_err());
        assert!(mount(
            &line.replace("test_mc-library", "prod_library"),
            "prod",
            "library",
            false
        )
        .is_ok());
        for bad in [
            String::new(),
            line.replace("zfs", "ext4"),
            line.replace("bulk/incus", "fast/incus"),
            line.replace("test_mc-library", "test_other"),
            line.replace(" / /", " /sub /"),
            format!("{line}\n{line}"),
            format!("{line}\n{}", line.replace("/data", "/data/media")),
        ] {
            assert!(mount(&bad, "test", "mc-library", false).is_err());
        }
    }
}
