//! One-shot local relay and per-connection OpenSSH fd passing.
use crate::protocol::*;
use std::{
    mem::{size_of, size_of_val},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
};
const DIRECTORY: &str = "/run/backup-enroll";
pub type Session = io::BufReader<UnixStream>;

fn wait(fds: &mut [libc::pollfd], seconds: i32) -> io::Result<()> {
    // SAFETY: poll operates on this slice for its actual length.
    match unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, seconds * 1000) } {
        -1 => Err(io::Error::last_os_error()),
        0 => Err(io::ErrorKind::TimedOut.into()),
        _ => Ok(()),
    }
}
fn pollfd(fd: RawFd, events: i16) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

pub fn relay(args: &[String]) -> Result<()> {
    let [service] = args else {
        return Err("expected service name or --list".into());
    };
    if service == "--list" {
        let entries = match fs::read_dir(DIRECTORY) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        let mut services = vec![];
        for entry in entries {
            let entry = entry?;
            if let Ok(service) = entry.file_name().into_string() {
                if name(&service).is_ok() && entry.file_type()?.is_socket() {
                    services.push(service)
                }
            }
        }
        services.sort();
        for service in services {
            println!("{service}")
        }
        return Ok(());
    }
    let mut stream = UnixStream::connect(Path::new(DIRECTORY).join(name(service)?))
        .map_err(|_| "No matching host enrollment session")?;
    let mut fds = [
        pollfd(0, libc::POLLIN),
        pollfd(stream.as_raw_fd(), libc::POLLIN),
    ];
    let mut remaining = 2 * 1024 * 1024;
    let mut buf = [0u8; 16384];
    loop {
        wait(&mut fds, 86500)?;
        for item in &fds {
            if item.revents == 0 {
                continue;
            }
            require(remaining > 0, "relay limit exceeded")?;
            // SAFETY: direct reads avoid buffering bytes past a poll boundary.
            let n =
                unsafe { libc::read(item.fd, buf.as_mut_ptr().cast(), remaining.min(buf.len())) };
            if n < 0 {
                return Err(io::Error::last_os_error().into());
            }
            if n == 0 {
                return Ok(());
            }
            remaining -= n as usize;
            if item.fd == 0 {
                stream.write_all(&buf[..n as usize])?
            } else {
                let mut out = io::stdout().lock();
                out.write_all(&buf[..n as usize])?;
                out.flush()?;
            }
        }
    }
}

pub fn console() -> bool {
    std::env::var_os("BACKUP_CONSOLE").is_some_and(|v| !v.is_empty())
}

struct Address(PathBuf);
impl Drop for Address {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn bind(service: &str, timeout: u64) -> Result<Session> {
    let directory = Path::new(DIRECTORY);
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        other => other?,
    }
    let meta = directory.symlink_metadata()?;
    require(
        meta.uid() == 0 && meta.is_dir() && meta.mode() & 0o022 == 0,
        "unsafe runtime directory",
    )?;
    // SAFETY: this helper runs single-threaded. Copy both NSS values before
    // any other NSS lookup can invalidate the returned static structures.
    let uid = unsafe {
        libc::getpwnam(c"admin".as_ptr())
            .as_ref()
            .ok_or("missing admin user")?
            .pw_uid
    };
    let gid = unsafe {
        libc::getgrnam(c"backup-session-list".as_ptr())
            .as_ref()
            .map(|g| g.gr_gid)
    };
    let mode = if let Some(gid) = gid {
        std::os::unix::fs::chown(directory, Some(0), Some(gid))?;
        0o750
    } else {
        0o711
    };
    fs::set_permissions(directory, fs::Permissions::from_mode(mode))?;
    let path = directory.join(name(service)?);
    // Caller holds the exclusive wizard guard for exactly this service.
    match fs::remove_file(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        other => other?,
    }
    let listener = UnixListener::bind(&path)?;
    let address = Address(path);
    fs::set_permissions(&address.0, fs::Permissions::from_mode(0o600))?;
    std::os::unix::fs::chown(&address.0, Some(uid), Some(0))?;
    if console() {
        eprintln!("BACKUP/1 ready {service}")
    } else {
        eprintln!("Ready for the matching backup-admin command on the trusted workstation.")
    }
    wait(&mut [pollfd(listener.as_raw_fd(), libc::POLLIN)], 1800)?;
    listener.set_nonblocking(true)?;
    let (socket, _) = listener.accept()?;
    let mut creds = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of_val(&creds) as libc::socklen_t;
    // SAFETY: both output pointers point at writable buffers of the requested sizes.
    if unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut creds).cast(),
            &mut len,
        )
    } < 0
    {
        return Err(io::Error::last_os_error().into());
    }
    require(
        len as usize == size_of_val(&creds) && creds.uid == uid,
        "expected the local admin relay",
    )?;
    socket.set_read_timeout(Some(Duration::from_secs(timeout)))?;
    socket.set_write_timeout(Some(Duration::from_secs(timeout)))?;
    Ok(io::BufReader::new(socket))
}

fn handoff(channel: RawFd, fd: RawFd) -> io::Result<()> {
    let mut byte = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    // SAFETY: usize storage provides cmsghdr alignment on Linux. CMSG_SPACE
    // includes the required padding for one descriptor. The buffers and both
    // descriptors stay live throughout this synchronous sendmsg call.
    unsafe {
        let bytes = libc::CMSG_SPACE(size_of::<RawFd>() as _) as usize;
        let mut control = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = bytes;
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as _) as usize;
        libc::CMSG_DATA(header).cast::<RawFd>().write_unaligned(fd);
        if libc::sendmsg(channel, &msg, libc::MSG_NOSIGNAL) != 1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn bbr(args: &[String]) -> Result<()> {
    let [host, port] = args else {
        return Err("expected host and port".into());
    };
    require(
        port == "23" && host == &std::env::var("INCUS_BACKUP_BBR_HOST")?,
        "Unexpected backup SSH destination",
    )?;
    let addr = (host.as_str(), 23)
        .to_socket_addrs()?
        .find_map(|addr| match addr {
            SocketAddr::V4(ip) => Some(ip),
            _ => None,
        })
        .ok_or("no IPv4 endpoint")?;
    let addr = libc::sockaddr_in {
        sin_family: libc::AF_INET as _,
        sin_port: addr.port().to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(addr.ip().octets()),
        },
        sin_zero: [0; 8],
    };
    // SAFETY: own the new socket immediately. Apply BBR before the handshake.
    let fd = unsafe {
        libc::socket(
            libc::AF_INET,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let socket = unsafe { TcpStream::from_raw_fd(fd) };
    // SAFETY: option and address are valid for the supplied lengths.
    unsafe {
        if libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_CONGESTION,
            c"bbr".as_ptr().cast(),
            4,
        ) < 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if libc::connect(fd, (&raw const addr).cast(), size_of_val(&addr) as _) < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(err.into());
            }
            wait(&mut [pollfd(fd, libc::POLLOUT)], 15)?;
            if let Some(err) = socket.take_error()? {
                return Err(err.into());
            }
        }
    }
    socket.set_nonblocking(false)?;
    let mut buf = [0u8; 32];
    let mut len = buf.len() as libc::socklen_t;
    // SAFETY: the option buffer has len bytes and remains live for getsockopt.
    if unsafe {
        libc::getsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_CONGESTION,
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    } < 0
    {
        return Err(io::Error::last_os_error().into());
    }
    require(
        buf.starts_with(b"bbr\0"),
        "BBR unavailable on the backup socket",
    )?;
    handoff(1, fd)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_destinations_fail_before_connecting() {
        assert!(relay(&["../admin".to_owned()]).is_err());
        assert!(bbr(&["foo".to_owned(), "22".to_owned()]).is_err());
    }
}
