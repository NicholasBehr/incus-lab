//! Explicit removal of one service's historical Borg archives. Shared images
//! are collected only when no remaining managed recovery point references them.
use crate::archive::{BorgClient, Manifest};
use crate::recovery::fingerprint;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::process::Stdio;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Removal {
    pub host: String,
    pub project: String,
    pub service: String,
    pub repository_id: String,
    pub archives: BTreeMap<String, String>,
    pub points: BTreeMap<String, Manifest>,
    pub images: BTreeSet<String>,
}

impl BorgClient {
    pub fn plan_removal(
        &self,
        host: &str,
        project: &str,
        service: &str,
    ) -> Result<Removal, String> {
        let safe = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        };
        if project != "prod" || !safe(host) || !safe(service) {
            return Err("backup removal requires prod and a valid host/service identity".into());
        }
        let (repository_id, archives, points, images) = self.with_reader(true, |reader| {
            let archives = reader.archives.clone();
            let mut points = BTreeMap::new();
            let mut retained_images = BTreeSet::new();
            let selected: Vec<_> = archives
                .keys()
                .filter(|name| {
                    name.contains("--prod--")
                        || name.contains("--test--")
                        || name.contains("--backup-guests-")
                })
                .cloned()
                .collect();
            // Checkpoints and malformed identities fail closed before deletion.
            for chunk in selected.chunks(crate::reader::MANIFEST_BATCH) {
                for (archive, manifest) in chunk.iter().zip(reader.manifests(chunk)?) {
                    if manifest.host == host
                        && manifest.project == project
                        && manifest.instance == service
                    {
                        points.insert(archive.clone(), manifest);
                    } else {
                        retained_images.insert(manifest.recovery_metadata.image_archive);
                    }
                }
            }
            if points.is_empty() {
                return Err(format!(
                    "no Borg recovery points for {host}/{project}/{service}"
                ));
            }
            let images: BTreeSet<_> = points
                .values()
                .map(|p| p.recovery_metadata.image_archive.clone())
                .filter(|image| archives.contains_key(image) && !retained_images.contains(image))
                .collect();
            for image in &images {
                let value = image
                    .strip_prefix("incus-image--sha256-")
                    .ok_or("invalid image reference")?;
                if !fingerprint(value) {
                    return Err("invalid image reference".into());
                }
                reader.image(value, false)?;
            }
            Ok((reader.id.clone(), archives, points, images))
        })?;
        // The packaged reader holds Borg's shared lock throughout planning.
        // Independent CLI extracts need a second listing to detect drift.
        if option_env!("BORG_READ_HELPER").is_none()
            && self.repository_inventory(true)? != (repository_id.clone(), archives.clone())
        {
            return Err("Borg repository changed while planning removal; retry".into());
        }
        Ok(Removal {
            host: host.into(),
            project: project.into(),
            service: service.into(),
            repository_id,
            archives,
            points,
            images,
        })
    }

    /// A small adapter checks the approved native archive IDs under Borg's own
    /// exclusive delete lock, then invokes Borg's normal multi-archive deletion.
    /// This avoids bypass-lock and the race with another host adding image refs.
    pub fn remove_archives(&self, approved: &Removal) -> Result<(), String> {
        self.verify_data()?;
        if self.plan_removal(&approved.host, &approved.project, &approved.service)? != *approved {
            return Err("Borg repository changed after approval; removal refused".into());
        }
        let mut args = vec!["delete", &self.repository];
        args.extend(
            approved
                .points
                .keys()
                .chain(approved.images.iter())
                .map(String::as_str),
        );
        self.guarded_mutation(&args, approved)?;
        let mut expected = approved.archives.clone();
        for name in approved.points.keys().chain(approved.images.iter()) {
            expected.remove(name);
        }
        if self.repository_inventory(true)? != (approved.repository_id.clone(), expected) {
            return Err(
                "Borg repository changed after deletion; inspect committed archive history".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn guarded_mutation(
        &self,
        args: &[&str],
        approved: &impl Serialize,
    ) -> Result<Vec<u8>, String> {
        let helper = option_env!("BORG_REMOVE_HELPER")
            .ok_or("backup mutation requires the packaged Borg adapter (build through Nix)")?;
        let mut child = self
            .command(helper)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("start Borg mutation: {e}"))?;
        let written = serde_json::to_writer(
            child.stdin.as_mut().ok_or("missing mutation input")?,
            approved,
        )
        .map_err(|e| e.to_string());
        if let Some(mut input) = child.stdin.take() {
            let _ = input.flush();
        }
        let result = child.wait_with_output().map_err(|e| e.to_string())?;
        written?;
        if !result.status.success() {
            return Err(format!(
                "Borg {} failed: {}",
                args[0],
                String::from_utf8_lossy(&result.stderr).trim()
            ));
        }
        Ok(result.stderr)
    }
}
