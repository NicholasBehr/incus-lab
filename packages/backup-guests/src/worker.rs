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

impl BorgClient {
    pub(crate) fn start_worker(&mut self) -> Result<(), String> {
        let (Some(program), Some(directory)) = (option_env!("BORG_WORKER"), &self.ssh_directory)
        else {
            return Ok(());
        };
        let socket = directory.0.join("worker");
        let process = Command::new(program)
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
            let mut c = Command::new(program);
            c.envs(&self.environment);
            c
        }
    }
}
