//! A read phase ends before approval, mutation or revalidation. Never reuse a
//! manifest across these boundaries, even for a repository with the same URL.
use crate::archive::{BorgClient, Item, Manifest, RepositoryList};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, ChildStdout, Stdio};

#[derive(Deserialize)]
#[serde(untagged)]
enum Response {
    Item(Item),
    Metadata(String),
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
    fn receive<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, String> {
        let mut line = String::new();
        self.output
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        serde_json::from_str(&line).map_err(|e| format!("Borg reader response: {e}"))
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
        let Some(helper) = option_env!("BORG_READ_HELPER") else {
            // Standalone Cargo builds have only the public Borg CLI.
            let (id, archives) = self.cli_inventory(checkpoints)?;
            return read(&mut Reader {
                client: self,
                id,
                archives,
                session: None,
            });
        };
        let mut command = self.command(helper);
        command.arg("list");
        if checkpoints {
            command.arg("--consider-checkpoints");
        }
        let mut child = command
            .arg(&self.repository)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("start Borg reader: {e}"))?;
        let mut session = Session {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
        };
        let result = (move || {
            let listed: RepositoryList = session.receive()?;
            let (id, archives) = listed.validate()?;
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
                Ok(manifest)
            })
            .collect()
    }

    pub fn inspect(
        &mut self,
        name: &str,
        file: &str,
        layout: bool,
        verify: bool,
    ) -> Result<Inspection, String> {
        if !self.archives.contains_key(name) {
            return Err(format!("missing Borg archive {name}"));
        }
        if let Some(session) = &mut self.session {
            serde_json::to_writer(&mut session.input, &(name, file, layout, verify))
                .map_err(|e| e.to_string())?;
            session.input.write_all(b"\n").map_err(|e| e.to_string())?;
            let mut items = Vec::new();
            loop {
                match session.receive().map_err(|e| format!("{name}: {e}"))? {
                    Response::Item(item) => items.push(item),
                    Response::Metadata(metadata) => return Ok(Inspection { metadata, items }),
                }
            }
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
