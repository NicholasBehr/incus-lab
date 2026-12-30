//! A socket-activated process runs as the category owner. Pin every import
//! before the worker unlinks anything, then grant owner write on those FDs only.
use super::*;
use std::{
    ffi::CString,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        io::{AsRawFd, FromRawFd},
        net::UnixStream,
    },
};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Target {
    pub path: String,
    pub inode: u64,
    pub size: u64,
    pub staged: bool,
}

fn pin(root: &fs::File, t: &Target) -> Result<fs::File> {
    check(transfer::safe(&t.path), "unsafe library path")?;
    let name = CString::new(t.path.as_bytes())?;
    // SAFETY: open_how consists entirely of integer fields.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    // SAFETY: both pointers and the directory descriptor live across openat2.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: openat2 returned a new, owned descriptor.
    let file = unsafe { fs::File::from_raw_fd(fd as i32) };
    let m = file.metadata()?;
    check(
        m.is_file()
            && m.dev() == root.metadata()?.dev()
            && m.ino() == t.inode
            && m.len() == t.size
            && m.uid() == root.metadata()?.uid()
            && m.nlink() == if t.staged { 2 } else { 1 }
            && (m.mode() & 0o7777 == 0o444 || (!t.staged && m.mode() & 0o7777 == 0o644)),
        "unexpected library file or link count",
    )?;
    Ok(file)
}

fn finish(file: &fs::File) -> Result<()> {
    let m = file.metadata()?;
    check(m.nlink() == 1, "staging or extra link remains")?;
    match m.mode() & 0o7777 {
        0o444 => file.set_permissions(fs::Permissions::from_mode(0o644))?,
        0o644 => (),
        _ => return Err("unexpected import permissions".into()),
    }
    file.sync_all()?;
    Ok(())
}

pub fn serve(k: &str) -> Result<()> {
    let uid = match k {
        "movies" => 1901,
        "tv" => 1902,
        _ => return Err("unknown category".into()),
    };
    let root = fs::File::open(format!("/data/{k}/media/{k}"))?;
    check(root.metadata()?.uid() == uid, "wrong library owner")?;
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut input, &mut line)?;
    let targets: Vec<Target> = serde_json::from_str(&line)?;
    let files = targets
        .iter()
        .map(|t| pin(&root, t))
        .collect::<Result<Vec<_>>>()?;
    out.write_all(b"R")?;
    out.flush()?;
    expect(&mut input, b'U')?;
    for file in files {
        finish(&file)?;
    }
    out.write_all(b"K")?;
    out.flush()?;
    Ok(())
}

fn expect(input: &mut impl Read, byte: u8) -> Result<()> {
    let mut buf = [0];
    input.read_exact(&mut buf)?;
    check(buf[0] == byte, "handoff refused")
}

pub fn retire(k: &str, targets: &[Target], unlink: impl FnOnce() -> Result<()>) -> Result<()> {
    let mut socket = UnixStream::connect(format!("/run/media-handoff-{k}.sock"))?;
    socket.set_read_timeout(Some(Duration::from_secs(60)))?;
    socket.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut message = serde_json::to_vec(targets)?;
    message.push(b'\n');
    socket.write_all(&message)?;
    expect(&mut socket, b'R')?;
    unlink()?;
    socket.write_all(b"U")?;
    expect(&mut socket, b'K')
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_verified_last_link_can_become_writable() -> Result<()> {
        let dir = env::temp_dir().join(format!("handoff-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let root = fs::File::open(&dir)?;
        let path = dir.join("movie");
        fs::write(&path, b"test")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
        let mut t = Target {
            path: "movie".into(),
            inode: path.metadata()?.ino(),
            size: 4,
            staged: true,
        };
        assert!(pin(&root, &t).is_err());
        fs::hard_link(&path, dir.join("stage"))?;
        let fd = pin(&root, &t)?;
        assert!(finish(&fd).is_err());
        fs::hard_link(&path, dir.join("extra"))?;
        assert!(pin(&root, &t).is_err());
        fs::remove_file(dir.join("stage"))?;
        assert!(finish(&fd).is_err());
        assert_eq!(fd.metadata()?.mode() & 0o777, 0o444);
        fs::remove_file(dir.join("extra"))?;
        t.staged = false;
        std::os::unix::fs::symlink(&path, dir.join("alias"))?;
        t.path = "alias".into();
        assert!(pin(&root, &t).is_err());
        t.path = "movie".into();
        t.inode += 1;
        assert!(pin(&root, &t).is_err());
        t.inode -= 1;
        finish(&pin(&root, &t)?)?;
        finish(&pin(&root, &t)?)?;
        assert_eq!(fd.metadata()?.mode() & 0o777, 0o644);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
