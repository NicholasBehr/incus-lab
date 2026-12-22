//! Only multi-operation commands benefit from preloading. A worker belongs to
//! exactly one BorgClient and cannot be shared across credential contexts.
use crate::archive::BorgClient;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

pub(crate) struct Worker {
    process: Child,
    socket: PathBuf,
    program: &'static str,
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let _ = self.process.wait();
    }
}

fn supervised(program: &str, repository_lock: Option<&std::sync::Arc<std::fs::File>>) -> Command {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let Some(supervisor) = option_env!("BORG_SUPERVISOR") else {
        return Command::new(program);
    };
    let mut command = Command::new(supervisor);
    command.arg(std::process::id().to_string()).arg(program);
    let mut locks = crate::journal::fleet_locks();
    locks.extend(repository_lock.cloned());
    // Isolate the supervisor from terminal signals. It observes runner death
    // by pidfd even on SIGKILL and reaps orphaned Borg and SSH descendants.
    // SAFETY: only async-signal-safe syscalls in the forked child. The Arc
    // holds the descriptor open until spawn and we only change the child copy.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 || libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            for file in &locks {
                if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command
}

impl BorgClient {
    pub(crate) fn start_worker(&mut self) -> Result<(), String> {
        let (Some(program), Some(directory)) = (option_env!("BORG_WORKER"), &self.ssh_directory)
        else {
            return Ok(());
        };
        let socket = directory.0.join("worker");
        let process = supervised(program, self.repository_lock.as_ref())
            .arg("serve")
            .arg(&socket)
            .envs(&self.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("start Borg worker: {e}"))?;
        let mut worker = Worker {
            process,
            socket,
            program,
        };
        let mut ready = [0; 6];
        worker
            .process
            .stdout
            .take()
            .ok_or("missing worker handshake pipe")?
            .read_exact(&mut ready)
            .map_err(|e| format!("Borg worker startup: {e}"))?;
        if &ready != b"ready\n" {
            return Err("invalid Borg worker handshake".into());
        }
        self.worker = Some(worker);
        Ok(())
    }

    pub(crate) fn command(&self, program: &str) -> Command {
        if let Some(worker) = &self.worker {
            let mode = if Some(program) == option_env!("BORG_READ_HELPER") {
                "read"
            } else if Some(program) == option_env!("BORG_CREATE_HELPER") {
                "create"
            } else if Some(program) == option_env!("BORG_REMOVE_HELPER") {
                "remove"
            } else {
                "native"
            };
            let mut c = Command::new(worker.program);
            c.arg(&worker.socket).arg(mode);
            c
        } else {
            let mut c = supervised(program, self.repository_lock.as_ref());
            c.envs(&self.environment);
            c
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    #[test]
    fn supervisor_reaps_command_and_descendants_on_termination() {
        if option_env!("BORG_SUPERVISOR").is_none() {
            return;
        }
        let mut guard = supervised("sh", None)
            .args(["-c", "sleep 15 & echo $$ $!; wait"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(guard.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let pids: Vec<libc::pid_t> = line
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(pids.len(), 2);
        let start = std::time::Instant::now();
        // SAFETY: the unreaped supervisor is our child and its PID is still reserved.
        assert_eq!(
            unsafe { libc::kill(guard.id() as libc::pid_t, libc::SIGTERM) },
            0
        );
        assert!(!guard.wait().unwrap().success());
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        for pid in pids {
            assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
        }
    }
}
