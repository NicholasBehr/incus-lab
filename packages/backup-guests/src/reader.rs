//! A read phase ends before approval, mutation or revalidation. Never reuse a
//! manifest across these boundaries, even for a repository with the same URL.
use crate::archive::{BorgClient, Item, Manifest, RepositoryList};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(untagged)]
enum Response {
    Item(Item),
    Metadata(String),
    InvalidImage { invalid_image: bool },
}

pub(crate) struct Inspection {
    pub metadata: String,
    pub items: Vec<Item>,
}

struct Session {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Session {
    /// Only an empty response plus the adapter's explicit transport exit
    /// permits another attempt. The inventory and caller run exactly once.
    fn start(
        mut command: impl FnMut() -> Command,
        mut pause: impl FnMut(Duration),
    ) -> Result<(Child, Self, RepositoryList, usize), String> {
        let mut delays = [1, 3].into_iter();
        loop {
            let mut child = command()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .map_err(|e| format!("start Borg reader: {e}"))?;
            let mut session = Self {
                input: child.stdin.take().unwrap(),
                output: BufReader::new(child.stdout.take().unwrap()),
            };
            let header = session.receive_optional();
            if let Ok(Some((listed, remaining))) = header {
                return Ok((child, session, listed, remaining));
            }
            drop(session);
            let status = child.wait().map_err(|e| e.to_string())?;
            header?; // Parsing and I/O errors are never retryable.
            if status.code() != Some(75) {
                return Err(Self::EOF.into());
            }
            let Some(delay) = delays.next() else {
                return Err("Borg reader connection interrupted after three attempts".into());
            };
            eprintln!("backup-guests: retrying Borg reader connection in {delay}s");
            pause(Duration::from_secs(delay));
        }
    }

    const EOF: &'static str = "Borg reader stopped before completing its response. See the Borg error above. For a lock timeout, check for active clients and retry after they finish.";

    fn receive_optional<T: serde::de::DeserializeOwned>(&mut self) -> Result<Option<T>, String> {
        let mut line = String::new();
        if self
            .output
            .read_line(&mut line)
            .map_err(|e| e.to_string())?
            == 0
        {
            return Ok(None);
        }
        serde_json::from_str(&line)
            .map(Some)
            .map_err(|e| format!("Borg reader response: {e}"))
    }

    fn receive<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, String> {
        self.receive_optional()?.ok_or_else(|| Self::EOF.into())
    }
}

pub(crate) struct Reader<'a> {
    client: &'a BorgClient,
    pub id: String,
    pub archives: BTreeMap<String, String>,
    session: Option<Session>,
}

impl BorgClient {
    pub(crate) fn with_reader<T>(
        &self,
        checkpoints: bool,
        read: impl FnOnce(&mut Reader) -> Result<T, String>,
    ) -> Result<T, String> {
        let check_id = |id: &str| {
            if self
                .expected_id
                .as_deref()
                .is_some_and(|expected| expected != id)
            {
                Err("Borg repository ID differs from enrollment".to_string())
            } else {
                Ok(())
            }
        };
        let Some(helper) = option_env!("BORG_READ_HELPER") else {
            // Standalone Cargo builds have only the public Borg CLI.
            let (id, archives) = self.cli_inventory(checkpoints)?;
            check_id(&id)?;
            return read(&mut Reader {
                client: self,
                id,
                archives,
                session: None,
            });
        };
        let (mut child, mut session, listed, mut remaining) = Session::start(
            || {
                let mut command = self.command(helper);
                command.args(["list", "--lock-wait", "10"]);
                if checkpoints {
                    command.arg("--consider-checkpoints");
                }
                command.arg(&self.repository);
                command
            },
            std::thread::sleep,
        )?;
        let result = (move || {
            let id = listed.validate_header()?;
            let mut archives = BTreeMap::new();
            while remaining > 0 {
                let entries: Vec<crate::archive::ArchiveEntry> = session.receive()?;
                if entries.is_empty() || entries.len() > remaining.min(256) {
                    return Err("invalid Borg inventory batch".into());
                }
                remaining -= entries.len();
                RepositoryList::extend(&mut archives, entries)?;
            }
            check_id(&id)?;
            read(&mut Reader {
                client: self,
                id,
                archives,
                session: Some(session),
            })
        })();
        // Closing stdin releases the shared lock. Never accept partial results.
        let status = child.wait().map_err(|e| e.to_string())?;
        let value = result?;
        if !status.success() {
            return Err(format!("Borg reader failed: {status}"));
        }
        Ok(value)
    }
}

pub(crate) const MANIFEST_BATCH: usize = 128;

impl Reader<'_> {
    pub(crate) fn validate_binding(&self, manifest: &Manifest) -> Result<(), String> {
        if manifest
            .binding
            .as_ref()
            .is_some_and(|b| b.repository_id != self.id)
            || (self.client.expected_id.is_some() && manifest.binding.is_none())
        {
            return Err("manifest does not belong to this repository".into());
        }
        Ok(())
    }
    /// Pipeline the archive, item and manifest fetches over Borg RPC. Bound
    /// each request so neither side has to buffer an entire long history.
    pub(crate) fn manifests(&mut self, chunk: &[String]) -> Result<Vec<Manifest>, String> {
        self.read_manifests(chunk, false)
    }

    pub(crate) fn read_manifests(
        &mut self,
        chunk: &[String],
        shallow: bool,
    ) -> Result<Vec<Manifest>, String> {
        // Drain this bounded response before validating individual entries.
        // Rejecting an early manifest must not break the helper's output pipe.
        let mut records = Vec::with_capacity(chunk.len());
        if let Some(session) = &mut self.session {
            serde_json::to_writer(
                &mut session.input,
                &serde_json::json!({"manifests":chunk,"shallow":shallow}),
            )
            .map_err(|e| e.to_string())?;
            session.input.write_all(b"\n").map_err(|e| e.to_string())?;
        }
        for name in chunk {
            let metadata = if let Some(session) = &mut self.session {
                session
                    .receive::<String>()
                    .map_err(|e| format!("manifest {name}: {e}"))?
            } else {
                self.inspect(name, "manifest.json", false, false)?.metadata
            };
            records.push(metadata);
        }
        chunk
            .iter()
            .zip(records)
            .map(|(name, metadata)| {
                let manifest =
                    serde_json::from_str(&metadata).map_err(|e| format!("manifest {name}: {e}"))?;
                crate::recovery::validate_manifest(&manifest, name)?;
                self.validate_binding(&manifest)?;
                Ok(manifest)
            })
            .collect()
    }

    pub(crate) fn prefetch_images(&mut self, names: &[String]) -> Result<(), String> {
        if let Some(session) = &mut self.session {
            if names.len() > 1 {
                serde_json::to_writer(&mut session.input, &serde_json::json!({"images": names}))
                    .map_err(|e| e.to_string())?;
                session.input.write_all(b"\n").map_err(|e| e.to_string())?;
                if !session.receive::<bool>()? {
                    return Err("image prefetch failed".into());
                }
            }
        }
        Ok(())
    }

    /// Read both metadata files while walking the full layout once. Standalone
    /// Cargo builds keep the normal Borg CLI extraction and listing checks.
    pub(crate) fn restore_inspection(
        &mut self,
        name: &str,
    ) -> Result<(Inspection, String), String> {
        if self.session.is_none() {
            let inspection = self.inspect(name, "manifest.json", true, false)?;
            let instance = self.inspect(name, "config/instance.json", false, false)?;
            return Ok((inspection, instance.metadata));
        }
        let mut inspection = self.inspect(name, "restore", true, false)?;
        let (manifest, instance): (String, String) = serde_json::from_str(&inspection.metadata)
            .map_err(|e| format!("invalid restore metadata: {e}"))?;
        inspection.metadata = manifest;
        Ok((inspection, instance))
    }

    pub fn inspect(
        &mut self,
        name: &str,
        file: &str,
        layout: bool,
        verify: bool,
    ) -> Result<Inspection, String> {
        self.inspect_against(name, file, layout, verify, None, None)
    }
    pub(crate) fn inspect_against(
        &mut self,
        name: &str,
        file: &str,
        layout: bool,
        verify: bool,
        baseline: Option<(&str, Option<&str>)>,
        source: Option<(&std::path::Path, bool)>,
    ) -> Result<Inspection, String> {
        if !self.archives.contains_key(name) {
            return Err(format!("missing Borg archive {name}"));
        }
        if let Some(session) = &mut self.session {
            serde_json::to_writer(
                &mut session.input,
                &(
                    name,
                    file,
                    layout,
                    verify,
                    baseline,
                    source.map(|s| s.0),
                    source.is_some_and(|s| s.1),
                ),
            )
            .map_err(|e| e.to_string())?;
            session.input.write_all(b"\n").map_err(|e| e.to_string())?;
            let mut items = Vec::new();
            loop {
                match session.receive().map_err(|e| format!("{name}: {e}"))? {
                    Response::Item(item) => items.push(item),
                    Response::InvalidImage { invalid_image } => {
                        let reason = if invalid_image {
                            "unsafe image archive contents: payload or file order differs from Incus image record"
                        } else {
                            "invalid Borg reader response"
                        };
                        return Err(format!("{name}: {reason}"));
                    }
                    Response::Metadata(metadata) => return Ok(Inspection { metadata, items }),
                }
            }
        }
        if source.is_some() {
            return Err("Snapshot comparison requires packaged Borg reader".into());
        }
        let target = format!("{}::{name}", self.client.repository);
        let metadata = String::from_utf8(
            self.client
                .run(&["extract", "--stdout", &target, file], None)?,
        )
        .map_err(|e| e.to_string())?;
        let mut items = Vec::new();
        if layout {
            let bytes = self.client.run(&["list", "--json-lines", &target], None)?;
            for item in serde_json::Deserializer::from_slice(&bytes).into_iter::<Item>() {
                items.push(item.map_err(|e| e.to_string())?);
            }
        }
        if verify {
            self.client.run(&["extract", "--dry-run", &target], None)?;
        }
        Ok(Inspection { metadata, items })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helper(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn reader_retries_transport_only_before_header() {
        let mut delays = Vec::new();
        let mut scripts = [
            "exit 75",
            "exit 75",
            r#"echo '[{"archives":[],"encryption":{"mode":"repokey"},"repository":{"id":"x"}},0]'; exit 75"#,
        ].into_iter();
        let (mut child, session, _, count) = Session::start(
            || helper(scripts.next().unwrap()),
            |delay| delays.push(delay.as_secs()),
        )
        .unwrap();
        drop(session);
        assert_eq!(child.wait().unwrap().code(), Some(75));
        assert_eq!(count, 0);
        assert_eq!(delays, [1, 3]);
    }

    #[test]
    fn reader_rejects_malformed_and_non_transient_failures_without_retry() {
        for script in ["echo broken; exit 75", "exit 2", "exit 0"] {
            assert!(Session::start(|| helper(script), |_| panic!("unexpected retry")).is_err());
        }
        let mut delays = Vec::new();
        assert!(
            Session::start(|| helper("exit 75"), |delay| delays.push(delay.as_secs())).is_err()
        );
        assert_eq!(delays, [1, 3]);
    }
}
