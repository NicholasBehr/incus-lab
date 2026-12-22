//! Hold the runner's locks until Borg and every adopted child have terminated.
use crate::protocol::*;
use std::{
    collections::HashSet,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::{CommandExt, ExitStatusExt},
    },
    process::Child,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

static CANCELLED: AtomicBool = AtomicBool::new(false);
extern "C" fn cancel(_: libc::c_int) {
    CANCELLED.store(true, Ordering::Relaxed);
}

fn pidfd(pid: libc::pid_t) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open returns a new descriptor on success.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32 };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn stop_tree(child: &mut Child) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    if child.try_wait()?.is_none() {
        // SAFETY: until reaped, this leader owns the group ID.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGTERM);
        }
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait()?;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let mut notified = HashSet::new();
    let children = format!("/proc/self/task/{}/children", std::process::id());
    loop {
        // SAFETY: this single-threaded supervisor is the sole reaper.
        match unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } {
            -1 => {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::ECHILD) => return Ok(()),
                    Some(libc::EINTR) => continue,
                    _ => return Err(err),
                }
            }
            0 => {}
            _ => continue,
        }
        // Detached SSH masters can adopt further descendants when terminated.
        let signal = if Instant::now() >= deadline {
            libc::SIGKILL
        } else {
            libc::SIGTERM
        };
        for pid in fs::read_to_string(&children)?.split_whitespace() {
            let pid = pid.parse::<i32>().map_err(io::Error::other)?;
            if pid > 0 && notified.insert((pid, signal)) {
                // SAFETY: target only our own children, never recycled groups.
                unsafe {
                    libc::kill(pid, signal);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn watch(child: &mut Child, parent: OwnedFd) -> Result<i32> {
    let task = pidfd(child.id() as i32)?;
    let mut fds = [&parent, &task].map(|fd| libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    });
    while !CANCELLED.load(Ordering::Relaxed) {
        // SAFETY: poll writes only to this pair of initialized descriptors.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, 250) } < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        if fds[0].revents != 0 {
            break;
        }
        if fds[1].revents != 0 {
            let status = child.wait()?;
            return Ok(status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or_default()));
        }
    }
    Ok(1)
}

pub fn supervise(args: &[String]) -> Result<()> {
    let [parent, program, rest @ ..] = args else {
        return Err("expected owner pid and Borg command".into());
    };
    let parent = parent.parse::<i32>()?;
    // SAFETY: no pointers. The handler only updates a lock-free atomic.
    unsafe {
        require(parent > 0 && libc::getppid() == parent, "runner exited")?;
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            if libc::signal(sig, cancel as *const () as libc::sighandler_t) == libc::SIG_ERR {
                return Err(io::Error::last_os_error().into());
            }
        }
        if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) < 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    let owner = pidfd(parent)?;
    require(
        unsafe { libc::getppid() } == parent && !CANCELLED.load(Ordering::Relaxed),
        "runner exited",
    )?;
    let mut cmd = Command::new(program);
    cmd.args(rest).process_group(0);
    // SAFETY: only a syscall between fork and exec. Keep inherited journal
    // locks open here, and close them on exec in Borg and every helper.
    unsafe {
        cmd.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    // SAFETY: one-shot helper. The supervisor must not keep Borg's pipes alive.
    unsafe {
        libc::close(0);
        libc::close(1);
    }
    let result = watch(&mut child, owner);
    stop_tree(&mut child)?;
    std::process::exit(result?)
}
