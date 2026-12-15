//! Explicit removal of one service's historical Borg archives. Shared images
//! are collected only when no remaining managed recovery point references them.
use crate::archive::{BorgClient, Manifest};
use crate::recovery::{fingerprint, validate_manifest};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::process::{Command, Stdio};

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
        let (repository_id, archives) = self.repository_inventory(true)?;
        let mut points = BTreeMap::new();
        let mut retained_images = BTreeSet::new();
        for archive in archives.keys() {
            if !archive.contains("--prod--")
                && !archive.contains("--test--")
                && !archive.contains("--backup-guests-")
            {
                continue;
            }
            let manifest: Manifest = serde_json::from_slice(&self.run(
                &[
                    "extract",
                    "--stdout",
                    &format!("{}::{archive}", self.repository),
                    "manifest.json",
                ],
                None,
            )?)
            .map_err(|e| format!("read removal manifest {archive}: {e}"))?;
            // Checkpoints and malformed identities fail closed before deletion.
            validate_manifest(&manifest, archive)?;
            if manifest.host == host && manifest.project == project && manifest.instance == service
            {
                points.insert(archive.clone(), manifest);
            } else {
                retained_images.insert(manifest.recovery_metadata.image_archive);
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
            self.retained_image(value)?;
        }
        // A read during concurrent repository writes must never produce an approval.
        if self.repository_inventory(true)? != (repository_id.clone(), archives.clone()) {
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
        let helper = option_env!("BORG_REMOVE_HELPER")
            .ok_or("backup removal requires the packaged Borg adapter (build through Nix)")?;
        let mut child = Command::new(helper)
            .arg("delete")
            .arg(&self.repository)
            .args(approved.points.keys())
            .args(&approved.images)
            .envs(&self.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("start Borg deletion: {e}"))?;
        let written = serde_json::to_writer(
            child.stdin.as_mut().ok_or("missing deletion input")?,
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
                "Borg deletion failed: {}",
                String::from_utf8_lossy(&result.stderr).trim()
            ));
        }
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
}
