//! Per-instance registry and staged enrollment. The host holds only the writer key.
use super::*;
use backup_guests::{lifecycle, policy::Policy};
use std::io::{IsTerminal, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
const CONFIG: &str = "/etc/backup-guests-instances.json";
const ROOT: &str = "/var/lib/incus-backup/instances";
type Result<T> = std::result::Result<T, String>;

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub workers: usize,
    #[serde(default = "default_read_workers", rename = "verificationWorkers")]
    pub read_workers: usize,
    pub bbr: bool,
    pub incremental: bool,
    #[serde(default)]
    pub incremental_rotation: bool,
    #[serde(default = "default_grace")]
    pub grace_seconds: u64,
    #[serde(default = "enabled")]
    pub scheduling: bool,
    pub windows: BTreeMap<String, String>,
    #[serde(default)]
    enrollment: Option<Enrollment>,
}
#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    trust: BTreeMap<String, String>,
    #[serde(rename = "adoptExisting")]
    adopt_existing: Vec<String>,
}
fn default_read_workers() -> usize {
    4
}
fn default_grace() -> u64 {
    10800
}
fn enabled() -> bool {
    true
}
pub fn settings() -> Result<Option<Settings>> {
    let data = match fs::read(CONFIG) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let config: Settings = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    if !(1..=4).contains(&config.workers) {
        return Err("expected one to four upload workers".into());
    }
    if !(1..=4).contains(&config.read_workers) {
        return Err("expected one to four verification workers".into());
    }
    if config.windows.len() != 4
        || backup_guests::policy::WINDOWS
            .iter()
            .any(|w| !config.windows.contains_key(*w))
    {
        return Err("expected all four backup windows".into());
    }
    Ok(Some(config))
}
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    schema: u8,
    pub name: String,
    id: String,
    uuid: String,
    kind: String,
    volumes: Vec<(String, String, String)>,
    repo: Option<String>,
    endpoint: Option<String>,
    retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reservation_revision: Option<(String, String)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    attested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation: Option<String>,
}
fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn private(path: &Path, dir: bool) -> Result<()> {
    let m = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if m.uid() != 0 || m.mode() & 0o077 != 0 || if dir { !m.is_dir() } else { !m.is_file() } {
        return Err(format!(
            "{} must be private and owned by root",
            path.display()
        ));
    }
    Ok(())
}
impl Enrollment {
    fn value(&self, field: &str) -> Result<&str> {
        self.trust
            .get(field)
            .map(String::as_str)
            .ok_or_else(|| format!("missing enrollment {field}"))
    }
}

impl Binding {
    fn protocol(&self, cfg: &Enrollment, instance: Option<&PlannedInstance>) -> Result<String> {
        self.exchange(
            cfg,
            instance,
            if instance.is_some() {
                "start"
            } else {
                "verify"
            },
        )
    }
    fn exchange(
        &self,
        cfg: &Enrollment,
        instance: Option<&PlannedInstance>,
        mode: &str,
    ) -> Result<String> {
        use std::process::Stdio;
        let helper =
            option_env!("ENROLLMENT_HOST").ok_or("signed enrollment requires the packaged host")?;
        if cfg.value("host")? != host_name()?
            || self
                .endpoint
                .as_ref()
                .is_some_and(|s| Some(s) != cfg.trust.get("storage"))
        {
            return Err("host or storage identity changed".into());
        }
        let mut data = serde_json::json!({"trust":cfg.trust,"name":self.name,"id":self.id,"existing":self.repo});
        if let Some(g) = &self.generation {
            data["generation"] = g.clone().into();
        }
        if matches!(mode, "recover" | "rotate") {
            data["source"] = lifecycle::config()
                .map_err(|e| e.to_string())?
                .repository
                .into();
        }
        if let Some(i) = instance {
            data["kind"] = self.kind.clone().into();
            data["revision"] = i.identity["user.service.revision"].clone().into();
            data["image"] = i.identity["volatile.base_image"].clone().into();
            data["source"] = lifecycle::config()
                .map_err(|e| e.to_string())?
                .repository
                .into();
        }
        use std::os::unix::process::CommandExt;
        let parent = std::process::id();
        let mut command = Command::new(helper);
        // The root wizard owns the per-service guard. A helper must never
        // outlive it and continue to accept an approved escrow request.
        // SAFETY: only async-signal-safe syscalls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        let mut child = command
            .env(
                "BACKUP_ENROLL_RUNNER",
                std::env::current_exe().map_err(|e| e.to_string())?,
            )
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        serde_json::to_writer(child.stdin.take().unwrap(), &data).map_err(|e| e.to_string())?;
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let id = String::from_utf8(out.stdout).map_err(|_| "invalid enrollment response")?;
        if !out.status.success() || (instance.is_some() && !hex(id.trim(), 64)) {
            if matches!(mode, "audit" | "revoked" | "compact" | "prune-policy") {
                return Err(format!(
                    "{} maintenance session ended without a verified release",
                    self.name
                ));
            }
            return Err(format!(
                "{} signed enrollment incomplete or invalid",
                self.name
            ));
        }
        Ok(id.trim().into())
    }
}

impl Binding {
    fn from_instance(i: &PlannedInstance, id: String) -> Result<Self> {
        if !i.violations.is_empty() {
            return Err(i.violations.join("; "));
        }
        let get = |key: &str| {
            i.identity
                .get(key)
                .filter(|s| !s.is_empty())
                .cloned()
                .ok_or_else(|| format!("{} missing {key}", i.name))
        };
        Ok(Self {
            schema: 1,
            id,
            name: i.name.clone(),
            uuid: get("volatile.uuid")?,
            kind: get("user.service.kind")?,
            volumes: i
                .volumes
                .iter()
                .map(|v| (v.mount.clone(), v.pool.clone(), v.source.clone()))
                .collect(),
            repo: None,
            endpoint: None,
            retired: false,
            reservation_revision: None,
            attested: false,
            generation: None,
        })
    }
    pub fn identity(&self, i: &PlannedInstance) -> Result<backup_guests::journal::BackupIdentity> {
        self.validate_live(i)?;
        Ok(backup_guests::journal::BackupIdentity {
            service_id: self.id.clone(),
            repository_id: self.repo.clone().ok_or("incomplete enrollment")?,
            revision: i
                .identity
                .get("user.service.revision")
                .ok_or("missing revision")?
                .clone(),
            image: i
                .identity
                .get("volatile.base_image")
                .ok_or("missing image")?
                .clone(),
        })
    }
    pub fn reserved(&self) -> bool {
        self.uuid == format!("pending:{}", self.id)
    }
    pub fn retired(&self) -> bool {
        self.retired
    }
    pub fn retire(&mut self) -> Result<()> {
        self.retired = true;
        // Retirement must invalidate even a previously recovered generation.
        if self.uuid.starts_with("recovery:") {
            return Err("cannot retire pending recovery".into());
        }
        self.save()
    }
    pub fn path(&self) -> String {
        format!("borg/{}-{}", self.name, &self.id[..12])
    }
    fn credentials(&self) -> String {
        let base = format!("/var/lib/incus-backup-credentials/{}", self.id);
        self.generation
            .as_ref()
            .map_or_else(|| base.clone(), |g| format!("{base}/{g}"))
    }
    fn save(&self) -> Result<()> {
        let root = Path::new(ROOT);
        let tmp = root.join(format!(".{}-{}", self.id, std::process::id()));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut file, self).map_err(|e| e.to_string())?;
        file.sync_all()
            .and_then(|_| fs::rename(tmp, root.join(format!("{}.json", self.id))))
            .and_then(|_| fs::File::open(root)?.sync_all())
            .map_err(|e| e.to_string())
    }
    fn validate_live(&self, i: &PlannedInstance) -> Result<()> {
        let expected = Self::from_instance(i, self.id.clone())?;
        if self.retired
            || self.name != expected.name
            || self.uuid != expected.uuid
            || self.kind != expected.kind
            || self.volumes != expected.volumes
        {
            return Err(format!(
                "{} no longer matches enrolled instance or storage",
                self.name
            ));
        }
        Ok(())
    }
    pub fn policy(&self, i: &PlannedInstance) -> Result<Policy> {
        self.deployment(i).map(|(policy, ..)| policy)
    }
    fn deployment(
        &self,
        i: &PlannedInstance,
    ) -> Result<(Policy, Option<String>, lifecycle::upgrade::Policy)> {
        self.validate_live(i)?;
        let revision = i
            .identity
            .get("user.service.revision")
            .ok_or("missing pinned service revision")?;
        let config = lifecycle::config().map_err(|e| e.to_string())?;
        let image = i
            .identity
            .get("volatile.base_image")
            .filter(|id| hex(id, 64))
            .ok_or("missing immutable image")?;
        let metadata: serde_json::Value = query(&format!("/1.0/images/{image}?project=prod"))?;
        let props = &metadata["properties"];
        if metadata["fingerprint"] != *image
            || props["user.service.kind"] != self.kind
            || props["user.service.revision"] != *revision
            || props["user.service.repository"] != config.repository
        {
            return Err(format!(
                "{} deployment identity differs from pinned image",
                i.name
            ));
        }
        let spec = lifecycle::recovery_spec(&config, &self.kind, revision)
            .map_err(|e| format!("{} deployment at {revision}: {e}", self.name))?;
        if spec.unbacked_data != i.identity.contains_key("user.service.data-backup") {
            return Err("data protection differs from pinned guest".into());
        }
        if spec.instance_type != i.kind {
            return Err("pinned guest type differs from live instance".into());
        }
        let version = props["user.service.version"]
            .as_str()
            .filter(|s| {
                !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            })
            .map(str::to_owned);
        Ok((
            spec.backup.unwrap_or_else(Policy::legacy),
            version,
            spec.upgrade,
        ))
    }
    pub fn authorize_prune(&self, cfg: &Settings, proposed: &BTreeSet<String>) -> Result<()> {
        if proposed.is_empty() || cfg.enrollment.is_none() && !self.signed() {
            return Ok(());
        }
        if !self.signed() {
            return Err("complete signed enrollment before pruning".into());
        }
        let policy = self.exchange(
            cfg.enrollment
                .as_ref()
                .ok_or("signed enrollment required")?,
            None,
            "prune-policy",
        )?;
        let permitted: BTreeSet<String> =
            serde_json::from_str(&policy).map_err(|_| "invalid signed removal review")?;
        if !proposed.is_subset(&permitted) {
            return Err(format!("{} has unapproved removals. Review prune --plan and run maintenance audit before pruning",self.name));
        }
        Ok(())
    }
    pub fn signed(&self) -> bool {
        self.attested
    }
    pub fn try_client(
        &self,
        settings: &Settings,
        wait: bool,
        retry: bool,
    ) -> Result<Option<BorgClient>> {
        let client = self
            .client(settings)?
            .lock_repository(Path::new(&self.credentials()), wait && retry)?;
        if client.is_none() && !wait {
            return Err("repository busy with another operation. Check backup jobs or deploy jobs and retry after completion".into());
        }
        Ok(client)
    }
    pub fn available_client(&self, settings: &Settings) -> Result<BorgClient> {
        self.try_client(settings, false, false)?.ok_or(
            "repository busy. Check backup jobs or deploy jobs and retry after completion".into(),
        )
    }
    pub fn client(&self, settings: &Settings) -> Result<BorgClient> {
        if let Some(cfg) = &settings.enrollment {
            if self.attested
                || !cfg.adopt_existing.contains(&self.id)
                || Path::new(&self.credentials()).join("receipt.json").exists()
            {
                self.protocol(cfg, None)?;
            }
        } else if self.attested {
            return Err("signed enrollment requires configured trust anchors".into());
        }
        Ok(self
            .transport(settings)?
            .pinned(self.repo.as_deref().ok_or("unbound repository")?))
    }
    fn transport(&self, settings: &Settings) -> Result<BorgClient> {
        let dir = self.credentials();
        private(Path::new(&dir), true)?;
        for file in ["passphrase", "ssh-key", "known-hosts"] {
            private(&Path::new(&dir).join(file), false)?;
        }
        let endpoint = self
            .endpoint
            .as_deref()
            .ok_or_else(|| format!("{} enrollment incomplete", self.name))?;
        let (account, host) = endpoint.split_once('@').ok_or("expected account@host")?;
        if !name_is_safe(account)
            || account.starts_with('-')
            || host.starts_with('-')
            || host.is_empty()
            || !host.split('.').all(name_is_safe)
        {
            return Err("invalid backup endpoint".into());
        }
        let url = format!("ssh://{endpoint}:23/./{}", self.path());
        let mut ssh=format!("ssh -F /dev/null -i {dir}/ssh-key -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityAgent=none -o StrictHostKeyChecking=yes -o UserKnownHostsFile={dir}/known-hosts -o GlobalKnownHostsFile=/dev/null -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=3");
        if settings.bbr {
            let helper = option_env!("BACKUP_BBR").ok_or("BBR requires the packaged runner")?;
            ssh.push_str(&format!(
                " -o 'ProxyCommand={helper} %h %p' -o ProxyUseFdpass=yes"
            ));
        }
        Ok(BorgClient::new(&url)?
            .with_environment("INCUS_BACKUP_SERVICE", &self.name)
            .with_environment("BORG_RSH", &ssh)
            .with_environment("BORG_REMOTE_PATH", "borg-1.4")
            .with_environment("INCUS_BACKUP_BBR_HOST", host)
            .with_environment("BORG_PASSCOMMAND", &format!("cat {dir}/passphrase"))
            .with_environment(
                "BORG_BASE_DIR",
                &format!("/var/cache/incus-backup/{}", self.id),
            )
            .with_environment(
                "BORG_SECURITY_DIR",
                &format!("/var/lib/incus-backup/security/{}", self.id),
            ))
    }
}
pub fn all() -> Result<Vec<Binding>> {
    private(Path::new(ROOT), true)?;
    let mut records = Vec::new();
    let (mut paths, mut repos, mut names, mut uuids) = (
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    for entry in fs::read_dir(ROOT).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path
            .file_name()
            .unwrap()
            .as_encoded_bytes()
            .starts_with(b".")
        {
            continue;
        }
        private(&path, false)?;
        let b: Binding = serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        if b.schema != 1
            || !hex(&b.id, 32)
            || b.generation
                .as_ref()
                .is_some_and(|g| !hex(g, 32) || !b.attested)
            || !name_is_safe(&b.name)
            || path != Path::new(ROOT).join(format!("{}.json", b.id))
            || !paths.insert(b.path())
            || (b.repo.is_some() && b.reservation_revision.is_some() && !b.reserved())
            || ((b.retired || b.attested) && b.repo.is_none())
            || b.repo.is_some() != b.endpoint.is_some()
            || b.repo
                .as_ref()
                .is_some_and(|r| !hex(r, 64) || !repos.insert(r.clone()))
            || (!b.retired && (!names.insert(b.name.clone()) || !uuids.insert(b.uuid.clone())))
        {
            return Err("invalid or duplicate backup enrollment".into());
        }
        records.push(b);
    }
    records.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(records)
}
pub fn refresh(name: &str) -> Result<()> {
    let records = all()?;
    let old = &records[active(&records, name)?];
    let plan = selected_plan(Some(name))?;
    let i = &plan.instances[0];
    let mut updated = Binding::from_instance(i, old.id.clone())?;
    if updated.uuid != old.uuid || updated.kind != old.kind {
        return Err("unexpected instance replacement during rotation".into());
    }
    updated.endpoint = old.endpoint.clone();
    updated.repo = old.repo.clone();
    updated.attested = old.attested;
    updated.generation = old.generation.clone();
    updated.policy(i)?;
    if updated != *old {
        updated.save()?;
    }
    Ok(())
}
pub fn active(records: &[Binding], name: &str) -> Result<usize> {
    let index = records
        .iter()
        .position(|b| !b.retired && b.name == name)
        .ok_or_else(|| {
            format!("no active enrollment for {name}. On your workstation run backup enroll {name}")
        })?;
    if records[index].repo.is_none() {
        return Err(format!(
            "enrollment pending. Resume on your workstation with backup enroll {name}"
        ));
    }
    Ok(index)
}
pub fn selected(only: Option<&str>) -> Result<Vec<Binding>> {
    let mut list = all()?;
    list.retain(|b| b.repo.is_some() && only.is_none_or(|n| b.name == n));
    if list.is_empty() {
        return Err("no matching repositories enrolled".into());
    }
    Ok(list)
}
fn enrollment_store(name: &str) -> Result<JournalStore> {
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    store.require_no_lifecycle()?;
    if store
        .pending()?
        .iter()
        .any(|j| j.instance == name && !matches!(j.phase, Phase::Cleaned | Phase::Abandoned))
    {
        return Err("resolve pending backups before enrollment".into());
    }
    Ok(store)
}

// Acquired only while holding the journal lock. Never wait on another wizard.
fn wizard_guard(root: &Path, id: &str) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join(format!(".enroll-{id}")))
        .map_err(|e| e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|e| {
        if e.kind() == std::io::ErrorKind::WouldBlock {
            "another enrollment is already in progress for this service".to_string()
        } else {
            e.to_string()
        }
    })?;
    Ok(file)
}

// The planned identity is never accepted for capture. Only the supervisor
// can exchange it for the newly observed Incus UUID after successful creation.
fn deployment(name: &str, image: Option<&str>) -> Result<PlannedInstance> {
    let Some(image) = image else {
        return Ok(selected_plan(Some(name))?.instances.remove(0));
    };
    if !run_plan(Some(name))?.instances.is_empty() {
        return Err("service already exists. Use deploy resume NAME".into());
    }
    let config = lifecycle::config().map_err(|e| e.to_string())?;
    let (spec, kind, revision) =
        lifecycle::image_spec(&config, PROJECT, image).map_err(|e| e.to_string())?;
    Ok(PlannedInstance {
        name: name.into(),
        kind: spec.instance_type,
        status: "Reserved".into(),
        identity: BTreeMap::from([
            ("volatile.uuid".into(), "pending".into()),
            ("volatile.base_image".into(), image.into()),
            ("user.service.kind".into(), kind),
            ("user.service.revision".into(), revision),
        ])
        .into_iter()
        .chain(
            spec.unbacked_data
                .then(|| ("user.service.data-backup".into(), "false".into())),
        )
        .collect(),
        volumes: spec
            .volumes
            .into_iter()
            .filter(|(role, _)| !spec.unbacked_data || role != "data")
            .map(|(device, v)| PlannedVolume {
                mount: format!("/{device}"),
                source: format!("{name}-{device}"),
                pool: v.pool,
                device,
            })
            .collect(),
        excluded_devices: vec![],
        violations: vec![],
    })
}
fn planned(name: &str, image: Option<&str>, id: &str) -> Result<PlannedInstance> {
    let mut i = deployment(name, image)?;
    if image.is_some() {
        i.identity
            .insert("volatile.uuid".into(), format!("pending:{id}"));
    }
    Ok(i)
}
pub fn provision(name: &str, image: &str, completed: bool) -> Result<()> {
    let cfg = settings()?.ok_or("missing per-instance settings")?;
    let records = all()?;
    let mut b = records[active(&records, name)?].clone();
    if !b.attested || !b.reserved() || cfg.enrollment.is_none() {
        return Err("signed pre-provisioning enrollment required".into());
    }
    let i = planned(name, (!completed).then_some(image), &b.id)?;
    if i.identity.get("volatile.base_image").map(String::as_str) != Some(image)
        || b.reservation_revision.as_ref()
            != Some(&(
                i.identity
                    .get("user.service.revision")
                    .ok_or("missing revision")?
                    .clone(),
                image.into(),
            ))
    {
        return Err("provisioning image or revision changed".into());
    }
    if completed {
        b.uuid = i
            .identity
            .get("volatile.uuid")
            .ok_or("missing Incus UUID")?
            .clone();
        b.reservation_revision = None;
    }
    b.policy(&i)?;
    if completed {
        b.save()
    } else {
        b.client(&cfg)?.preflight()
    }
}

pub enum EnrollmentOutcome {
    Complete,
    Reserved,
}

/// Existing services retain their instance, volumes and old off-host history.
pub fn onboard(name: &str, preview: bool) -> Result<()> {
    if !name_is_safe(name) {
        return Err("invalid service name".into());
    }
    let cfg = settings()?.ok_or("enable per-instance enrollment before onboarding")?;
    let trust = cfg
        .enrollment
        .as_ref()
        .ok_or("onboarding requires signed workstation enrollment")?;
    load_environment()?;
    let live = deployment(name, None)?;
    let candidate = Binding::from_instance(&live, "0".repeat(32))?;
    let policy = candidate.policy(&live)?;
    check_capacity(&live)?;
    println!(
        "Existing service    prod/{name}   {}   {}",
        live.kind, live.status
    );
    for volume in &live.volumes {
        println!("  {}  {}/{}", volume.mount, volume.pool, volume.source);
    }
    println!(
        "Destination         {}
Schedule            {} {}
Retention           {}",
        trust.value("storage")?,
        policy.mode,
        policy.windows.join(", "),
        policy.retention.flags()?.join(" ").replace("--keep-", "")
    );
    println!(
        "Existing history stays separate. The first full backup briefly stops a running guest."
    );
    if Path::new(ROOT).try_exists().map_err(|e| e.to_string())? {
        if let Some(b) = all()?.iter().find(|b| b.name == name && !b.retired) {
            b.validate_live(&live)?;
            println!("Repository          {}", b.path());
            if b.repo.is_some() && !b.attested {
                return Err("existing pilot binding requires reviewed adoption".into());
            }
        }
    }
    if preview {
        return Ok(());
    }
    private_terminal()?;
    if std::env::var_os("BACKUP_CONSOLE").is_some() {
        println!("1/3  Enroll and verify escrow on this terminal");
    } else {
        println!(
            "1/3  Enroll and verify escrow. On the workstation run backup-admin enroll {name}"
        );
    }
    enroll(&[name.to_string()], None)?;
    let records = all()?;
    let binding = &records[active(&records, name)?];
    if !binding.attested || deployment(name, None)? != live {
        return Err("deployment changed during onboarding".into());
    }
    let id = binding.identity(&live)?;
    let journals = JournalStore::inspect(Path::new("/var/lib/incus-backup/journals"))?;
    if last_matching_capture(&journals, &live, &id).is_none() {
        println!("2/3  First verified backup");
        if std::env::var_os("BACKUP_CONSOLE").is_some() {
            // The first upload may take hours. Keep it alive across SSH loss
            // and let a repeated onboard check the completed pair.
            if !Command::new("/run/current-system/sw/bin/backup")
                .args(["run", name])
                .status()
                .map_err(|e| e.to_string())?
                .success()
            {
                return Err(format!(
                    "Check backup jobs, then resume with backup enroll {name}"
                ));
            }
        } else {
            run_command(&cli::scope("run", &[name.to_string()])?)?;
        }
    } else {
        println!("2/3  Existing capture found. Checking before taking any further action.")
    }
    println!("3/3  Confirm remote recovery pair");
    status(Some(name), false, true, "migration")?;
    if std::env::var_os("BACKUP_INITIAL_AUDIT").is_some()
        && std::env::var_os("BACKUP_CONSOLE").is_some()
    {
        eprintln!("BACKUP/1 initial {}", binding.id);
        let mut answer = String::new();
        std::io::stdin()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        match answer.as_str() {
            "audit\n" => return independent_maintenance(&["audit".into(), binding.id.clone()]),
            "done\n" => (),
            _ => {
                return Err(
                    "First inventory interrupted. Check backup inventory on your workstation."
                        .into(),
                )
            }
        }
    }
    Ok(())
}

/// Cancel only a local reservation with no possible provider-side effects.
pub fn cancel(name: &str, preview: bool) -> Result<()> {
    if !name_is_safe(name) {
        return Err("invalid service name".into());
    }
    let check = || -> Result<_> {
        let lock = enrollment_store(name)?;
        let b = all()?
            .into_iter()
            .find(|b| !b.retired && b.name == name)
            .ok_or("no active reservation")?;
        let guard = wizard_guard(Path::new(ROOT), &b.id)?;
        if !b.reserved()
            || b.repo.is_some()
            || b.attested
            || !run_plan(Some(name))?.instances.is_empty()
        {
            return Err("only an unprovisioned local reservation can be cancelled".into());
        }
        if Path::new(&b.credentials())
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Err("writer preparation started. Preserve the reservation and reconcile storage access and escrow before retrying".into());
        }
        Ok((b, lock, guard))
    };
    let prior = check()?.0;
    println!("Unused reservation for {name}   {}", prior.path());
    if preview {
        return Ok(());
    }
    private_terminal()?;
    approve(&format!("Cancel the unused local reservation for {name}?"))?;
    let (b, _lock, _guard) = check()?;
    if prior != b {
        return Err("reservation changed during approval".into());
    }
    let root = Path::new(ROOT);
    let saved = root.join(format!(".cancelled-{}", b.id));
    if saved.try_exists().map_err(|e| e.to_string())? {
        return Err("cancellation record already exists".into());
    }
    fs::rename(root.join(format!("{}.json", b.id)), saved)
        .and_then(|_| fs::File::open(root)?.sync_all())
        .map_err(|e| e.to_string())?;
    println!("Cancelled {name}. Reservation evidence retained.");
    Ok(())
}

pub fn enroll(args: &[String], image: Option<&str>) -> Result<EnrollmentOutcome> {
    let settings = settings()?.ok_or("per-instance repositories are disabled")?;
    if !matches!(args.len(), 1 | 3) || !name_is_safe(&args[0]) {
        return Err("usage: backup-guests enroll NAME [ACCOUNT@HOST REPOSITORY_ID]".into());
    }
    if settings.enrollment.is_some() && args.len() != 1 {
        return Err("signed enrollment does not allow manual repository completion".into());
    }
    if image.is_some() && settings.enrollment.is_none() {
        return Err("configure signed enrollment before creating a protected service".into());
    }
    let name = &args[0];
    let store = enrollment_store(name)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(ROOT)
        .map_err(|e| e.to_string())?;
    let mut records = all()?;
    let mut target = deployment(name, image)?;
    let mut b = match records.iter().position(|b| !b.retired && b.name == *name) {
        Some(index) => records.remove(index),
        None if args.len() == 1 => {
            let id = fs::read_to_string("/proc/sys/kernel/random/uuid")
                .map_err(|e| e.to_string())?
                .trim()
                .replace('-', "");
            if !hex(&id, 32) {
                return Err("invalid generated UUID".into());
            }
            Binding::from_instance(&target, id)?
        }
        _ => return Err("reserve the service identity first with enroll NAME".into()),
    };
    if image.is_some() {
        target
            .identity
            .insert("volatile.uuid".into(), format!("pending:{}", b.id));
        if b.uuid == "pending" {
            b.uuid = target.identity["volatile.uuid"].clone();
        }
        if b.reservation_revision.as_ref().is_some_and(|(rev, fp)| {
            rev != &target.identity["user.service.revision"]
                || fp != &target.identity["volatile.base_image"]
        }) {
            return Err("reservation belongs to another deployment".into());
        }
    }
    let i = &target;
    let policy = b.policy(i)?;
    if Path::new(ROOT)
        .join(format!(".cancelled-{}", b.id))
        .try_exists()
        .map_err(|e| e.to_string())?
        || records
            .iter()
            .any(|r| r.path() == b.path() || r.id == b.id || (!r.retired && r.uuid == b.uuid))
    {
        return Err("service identity or path collision".into());
    }
    println!(
        "Service     {name}\nService ID  {}\nRepository  {}\nSchedule    {} {}\nRetention   {}",
        b.id,
        b.path(),
        policy.mode,
        policy.windows.join(", "),
        policy.retention.flags()?.join(" ").replace("--keep-", "")
    );
    if b.repo.is_some() && (b.attested || settings.enrollment.is_none()) {
        b.client(&settings)?;
        if args.len() > 1 {
            return Err("cannot replace an existing enrollment".into());
        }
        if b.attested {
            println!("Already enrolled. Signed receipt verified. Use the vault item for service ID {} for recovery.", b.id);
        } else {
            println!("Already enrolled. Use recovery-export {name} in a private terminal to refresh escrow.");
        }
        return Ok(EnrollmentOutcome::Complete);
    }
    let guard = wizard_guard(Path::new(ROOT), &b.id)?;
    let deployment = (
        i.identity["user.service.revision"].clone(),
        i.identity["volatile.base_image"].clone(),
    );
    if b.reservation_revision
        .as_ref()
        .is_some_and(|old| old != &deployment)
    {
        return Err("deployment changed since reservation. Inspect the pending enrollment".into());
    }
    if settings.enrollment.is_none() && Path::new(&b.credentials()).join("operation").exists() {
        return Err("signed reservation requires configured trust anchors".into());
    }
    let adopting = b.repo.is_some();
    if adopting {
        if !settings
            .enrollment
            .as_ref()
            .is_some_and(|cfg| cfg.adopt_existing.contains(&b.id))
        {
            return Err(
                "explicitly list this existing service ID for adoption before retrying".into(),
            );
        }
    } else {
        b.reservation_revision = Some(deployment);
        b.save()?;
    }
    let reservation = b.clone();
    drop(store);
    if !std::io::stdin().is_terminal() && args.len() == 1 {
        if image.is_some() {
            eprintln!("Reserved {name}. Run deploy resume {name} in a private terminal for workstation escrow. No service provisioned.");
            return Ok(EnrollmentOutcome::Reserved);
        }
        println!("Reserved. On your workstation run backup enroll {name} in a private terminal to provision credentials and escrow the key.");
        return Ok(EnrollmentOutcome::Complete);
    }
    private_terminal()?;
    if let Some(cfg) = &settings.enrollment {
        if adopting && b.endpoint.as_ref() != cfg.trust.get("storage") {
            return Err("adoption cannot change the storage endpoint".into());
        }
        b.prepare_writer()?;
        let action = if adopting {
            "Adoption will take a fresh, full backup and briefly stop a running guest."
        } else {
            "Start independent repository enrollment."
        };
        println!("{action}");
        println!("Release encrypted key and passphrase for {name} to the configured signer only.\nSigner  {}\nVault   {}\nStorage {}",
            cfg.value("signer")?,cfg.value("vault")?,cfg.value("storage")?);
        approve(&format!("Allow signed enrollment for {name}?"))?;
        let repo = b.protocol(cfg, Some(i))?;
        b.repo = Some(repo);
        b.endpoint = Some(cfg.value("storage")?.into());
        b.attested = true;
    } else if args.len() == 1 {
        b.onboard(&settings)?;
    } else {
        if !hex(&args[2], 64) {
            return Err("invalid repository ID".into());
        }
        b.show_authorization()?;
        confirm_authorization()?;
        b.endpoint = Some(args[1].clone());
        b.repo = Some(args[2].clone());
    }
    if records.iter().any(|r| r.repo == b.repo) {
        return Err("duplicate repository ID".into());
    }
    if !adopting
        && !b
            .client(&settings)?
            .repository_inventory(true)?
            .1
            .is_empty()
    {
        return Err("initial repository must be empty".into());
    }
    if image.is_none() {
        b.reservation_revision = None;
    }
    if settings.enrollment.is_none() {
        confirm_export()?;
        b.escrow(&settings, i)?;
        if prompt("After saving and checking the recovery item in 1Password, type the last 12 characters of its repository ID")?!=b.repo.as_ref().unwrap()[52..]{
        return Err("escrow not confirmed. Enrollment remains pending".into())
    }
    }
    // Release in reverse order, then compare the complete reservation and
    // deployment again under both locks. Another wizard cannot silently win.
    drop(guard);
    let _store = enrollment_store(name)?;
    let _guard = wizard_guard(Path::new(ROOT), &b.id)?;
    let current = all()?;
    if !current.contains(&reservation)
        || current.iter().any(|r| r.id != b.id && r.repo == b.repo)
        || planned(name, image, &b.id)? != *i
        || b.policy(i)? != policy
        || self::settings()?.as_ref() != Some(&settings)
    {
        return Err(
            "reservation, repository or deployment changed. Inspect before retrying enrollment"
                .into(),
        );
    }
    b.save()?;
    if image.is_some() {
        println!("Escrow verified. Ready to provision {name}.");
    } else {
        if std::env::var_os("BACKUP_CONSOLE").is_some() {
            println!("Enrollment verified.");
        } else {
            println!("Enrolled. Run backup run {name} for the first verified recovery point.");
        }
    }
    Ok(EnrollmentOutcome::Complete)
}

fn private_terminal() -> Result<()> {
    if unsafe { libc::geteuid() } != 0
        || !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
    {
        return Err("recovery material requires root in a private interactive terminal".into());
    }
    Ok(())
}
fn approve(question: &str) -> Result<()> {
    match prompt(&format!("{question} [y/N]"))?
        .to_ascii_lowercase()
        .as_str()
    {
        "y" | "yes" => Ok(()),
        _ => Err("cancelled".into()),
    }
}

fn prompt(label: &str) -> Result<String> {
    print!("{label} > ");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut input = String::new();
    std::io::stdin()
        .read_line(&mut input)
        .map_err(|e| e.to_string())?;
    if input.trim().is_empty() {
        return Err("enrollment cancelled".into());
    }
    Ok(input.trim().into())
}
fn create_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| e.to_string())?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(|e| e.to_string())
}
fn confirm_authorization() -> Result<()> {
    if prompt("Type confirm after checking the exact append-only entry on the server")? != "confirm"
    {
        return Err("authorization not confirmed".into());
    }
    Ok(())
}

fn storage_box_entry(path: &str, public: &[u8]) -> Result<String> {
    if !path.strip_prefix("borg/").is_some_and(name_is_safe) {
        return Err("unsafe repository path".into());
    }
    // Use only the algorithm and blob derived by ssh-keygen. A key comment
    // is arbitrary text and must never become part of the authorization.
    let invalid = "expected one Ed25519 public key";
    let line = std::str::from_utf8(public).map_err(|_| invalid)?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let mut fields = line.split_ascii_whitespace();
    if line.contains(['\r', '\n']) || fields.next() != Some("ssh-ed25519") {
        return Err(invalid.into());
    }
    let blob = fields.next().ok_or(invalid)?;
    if !blob
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
    {
        return Err(invalid.into());
    }
    Ok(format!(
        r#"restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/{path}" ssh-ed25519 {blob}"#
    ))
}

impl Binding {
    fn show_authorization(&self) -> Result<()> {
        let dir = self.credentials();
        private(Path::new(&dir), true)?;
        let key = Path::new(&dir).join("ssh-key");
        private(&key, false)?;
        let public = Command::new("ssh-keygen")
            .args(["-y", "-f"])
            .arg(&key)
            .output()
            .map_err(|e| e.to_string())?;
        if !public.status.success() {
            return Err("cannot read public key".into());
        }
        let entry = storage_box_entry(&self.path(), &public.stdout)?;
        println!(
            "1. From a separate workstation, confirm the Storage Box login starts in /home\n\
             and create the borg directory there if needed. Keep maintenance access off-host.\n\
             In .ssh/authorized_keys (OpenSSH, port 23), install this entire line once.\n\
             Preserve unrelated entries. Never add this key unrestricted or on port 22.\n\n\
             {entry}\n"
        );
        Ok(())
    }

    fn prepare_writer(&self) -> Result<()> {
        let dir = std::path::PathBuf::from(self.credentials());
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| e.to_string())?;
        private(&dir, true)?;
        let key = dir.join("ssh-key");
        if !key.try_exists().map_err(|e| e.to_string())? {
            if self.repo.is_some() || dir.join("operation").exists() {
                return Err("missing reserved writer key".into());
            }
            let status = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", &self.path(), "-f"])
                .arg(&key)
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("could not generate the restricted SSH key".into());
            }
        }
        private(&key, false)
    }
    fn onboard(&mut self, settings: &Settings) -> Result<()> {
        self.prepare_writer()?;
        let dir = std::path::PathBuf::from(self.credentials());
        self.show_authorization()?;
        let endpoint = prompt("2. Restricted SSH account (USER@HOST)")?;
        let (user, host) = endpoint.split_once('@').ok_or("expected USER@HOST")?;
        if !name_is_safe(user)
            || user.starts_with('-')
            || host.starts_with('-')
            || !host.split('.').all(name_is_safe)
        {
            return Err("invalid SSH account or host".into());
        }
        let scanned = Command::new("ssh-keyscan")
            .args(["-T", "10", "-t", "ed25519", "-p", "23", host])
            .output()
            .map_err(|e| e.to_string())?;
        let keys = String::from_utf8(scanned.stdout).map_err(|e| e.to_string())?;
        let lines = keys
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .collect::<BTreeSet<_>>();
        let keys = format!("{}\n", lines.first().copied().unwrap_or_default());
        if !scanned.status.success()
            || lines.len() != 1
            || !keys.starts_with(&format!("[{host}]:23 ssh-ed25519 "))
        {
            return Err("expected one Ed25519 host key on port 23".into());
        }
        let pin = dir.join("known-hosts");
        let scan = dir.join("candidate-host-key");
        fs::write(&scan, keys.as_bytes()).map_err(|e| e.to_string())?;
        let info = Command::new("ssh-keygen")
            .arg("-lf")
            .arg(&scan)
            .output()
            .map_err(|e| e.to_string())?;
        let fingerprint =
            prompt("3. Paste the SHA256 host fingerprint from an independent provider source")?;
        if !info.status.success()
            || String::from_utf8_lossy(&info.stdout)
                .split_whitespace()
                .nth(1)
                != Some(&fingerprint)
        {
            return Err("host fingerprint mismatch".into());
        }
        if pin.try_exists().map_err(|e| e.to_string())? {
            if fs::read(&pin).map_err(|e| e.to_string())? != keys.as_bytes() {
                return Err("host pin changed".into());
            }
        } else {
            create_secret(&pin, keys.as_bytes())?;
        }
        let pass = dir.join("passphrase");
        if !pass.try_exists().map_err(|e| e.to_string())? {
            let mut random = [0u8; 32];
            fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut random))
                .map_err(|e| e.to_string())?;
            let secret = random
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>();
            create_secret(&pass, format!("{secret}\n").as_bytes())?;
        }
        self.endpoint = Some(endpoint);
        let intent = dir.join("initialization");
        let url = self.endpoint.as_ref().unwrap();
        if intent.try_exists().map_err(|e| e.to_string())? {
            if fs::read_to_string(&intent).map_err(|e| e.to_string())? != *url {
                return Err("reserved endpoint changed".into());
            }
        } else {
            create_secret(&intent, url.as_bytes())?;
        }
        fs::File::open(&dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| e.to_string())?;
        let client = self.transport(settings)?;
        let saved = dir.join("repository-id");
        if !saved.try_exists().map_err(|e| e.to_string())? {
            if prompt("4. Confirm server-enforced append-only restrictions and type init to create the new encrypted repository")?!="init"{return Err("initialization cancelled".into())}
            client.initialize_empty().map_err(|e|format!("{e}\nIf initialization already committed, independently check the repository ID and resume with enroll NAME USER@HOST ID."))?;
            let (id, archives) = client.repository_inventory(true)?;
            if !archives.is_empty() {
                return Err("new repository is not empty".into());
            }
            create_secret(&saved, id.as_bytes())?;
        } else {
            confirm_authorization()?;
        }
        let id = fs::read_to_string(saved).map_err(|e| e.to_string())?;
        if !hex(&id, 64) {
            return Err("invalid saved repository identity".into());
        }
        self.repo = Some(id);
        Ok(())
    }
    fn escrow(&self, settings: &Settings, i: &PlannedInstance) -> Result<()> {
        private_terminal()?;
        let dir = std::path::PathBuf::from(self.credentials());
        let client = self.client(settings)?;
        let export = client.recovery_key()?;
        let record = serde_json::to_string(self).map_err(|e| e.to_string())?;
        let pass = fs::read_to_string(dir.join("passphrase")).map_err(|e| e.to_string())?;
        let pin = fs::read_to_string(dir.join("known-hosts")).map_err(|e| e.to_string())?;
        let endpoint = self.endpoint.as_ref().unwrap();
        let repo = self.repo.as_ref().unwrap();
        let revision = i
            .identity
            .get("user.service.revision")
            .ok_or("missing deployment revision")?;
        let image = i
            .identity
            .get("volatile.base_image")
            .ok_or("missing image")?;
        let source = lifecycle::config().map_err(|e| e.to_string())?.repository;
        println!("Borg recovery  {}  {}", self.name, self.path());
        println!(
            "Service ID  {}\nHost  {}\nKind  {}",
            self.id,
            host_name()?,
            self.kind
        );
        println!("Source  {source} @ {revision}\nImage  {image}");
        for (mount, pool, volume) in &self.volumes {
            println!("Volume  {mount}  {pool}/{volume}");
        }
        println!(
            "Repository  ssh://{endpoint}:23/./{}\nRepository ID  {repo}\nRemote command  borg-1.4",
            self.path()
        );
        println!(
            "Host pin  {}\nPassphrase  {}\n{export}",
            pin.trim_end(),
            pass.trim_end()
        );
        println!("Registry record  {record}");
        println!("Keep the separate full-access SSH identity and its account in a linked maintenance item. Use that login with the pinned repository path for maintenance. Reissue the restricted backup key if lost.");
        Ok(())
    }
}
fn confirm_export() -> Result<()> {
    if prompt("Use a private terminal without recording. Type show to display secrets for your 1Password recovery item")? != "show" {
        return Err("recovery display cancelled".into());
    }
    Ok(())
}
pub fn export(name: &str) -> Result<()> {
    private_terminal()?;
    let settings = settings()?.ok_or("per-instance repositories disabled")?;
    if settings.enrollment.is_some() {
        return Err("signed mode requires independent vault recovery".into());
    }
    confirm_export()?;
    let _store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    let records = all()?;
    let binding = &records[active(&records, name)?];
    let plan = selected_plan(Some(name))?;
    binding.validate_live(&plan.instances[0])?;
    binding.escrow(&settings, &plan.instances[0])
}

// Resolve a missed calendar event by civil date, including 23/25-hour days.
// A later verified capture covers every earlier missed window for this ID.
pub fn nominal(clock: &str) -> Result<u128> {
    window_bounds(
        clock,
        UNIX_EPOCH.elapsed().map_err(|e| e.to_string())?.as_nanos(),
    )
    .map(|v| v.0)
}
fn calendar_time(day: &str, clock: &str) -> Result<u128> {
    let output = Command::new("date")
        .env("TZ", "Europe/Zurich")
        .args(["--date", &format!("{day} {clock}"), "+%s"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("invalid backup window time".into());
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u128>()
        .map(|v| v * 1_000_000_000)
        .map_err(|e| e.to_string())
}
fn window_bounds(clock: &str, now: u128) -> Result<(u128, u128)> {
    let date = |day: &str| calendar_time(day, clock);
    let today = date("today")?;
    if today <= now {
        Ok((today, date("tomorrow")?))
    } else {
        Ok((date("yesterday")?, today))
    }
}

mod report;
pub use report::status;
pub(crate) use report::JobIndex;

fn require_recoverable(b: &Binding, records: &[Binding]) -> Result<()> {
    if b.reserved()
        || (b.retired
            && !(b.attested && b.generation.is_some() && b.uuid == format!("recovery:{}", b.id)))
    {
        return Err("retired repository needs a fresh writer. Use recover-host".into());
    }
    if records
        .iter()
        .any(|r| r.id != b.id && !r.retired && r.name == b.name)
    {
        return Err("name belongs to another live identity".into());
    }
    Ok(())
}

pub fn migration(args: &[String]) -> Result<()> {
    let (limit, tail) = match args {
        [op, rest @ ..] if op == "baseline" => (None, rest),
        [op, value, rest @ ..] if op == "check" => (
            Some(
                value
                    .parse::<u64>()
                    .map_err(|_| "expected maximum gap in seconds")?,
            ),
            rest,
        ),
        _ => {
            return Err(
                "expected migration baseline [NAME] or migration check MAX_GAP_SECONDS [NAME]"
                    .into(),
            )
        }
    };
    let only = match tail {
        [] => None,
        [n] if name_is_safe(n) => Some(n.as_str()),
        _ => return Err("expected one optional service name".into()),
    };
    load_environment()?;
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    store.require_no_lifecycle()?;
    let journals = store.pending()?;
    if journals
        .iter()
        .any(|j| !matches!(j.phase, Phase::Cleaned | Phase::Abandoned))
    {
        return Err("resolve all pending captures before cutover".into());
    }
    let cfg = settings()?;
    if cfg.is_some() != limit.is_some() {
        return Err(
            "baseline needs the shared configuration. Check needs signed per-instance mode".into(),
        );
    }
    let plan = selected_plan(only)?;
    if plan.instances.is_empty() {
        return Err("empty production scope".into());
    }
    let host = host_name()?;
    let mut shared = None;
    let records = if cfg.is_some() {
        status(only, false, false, "migration")?;
        all()?
    } else {
        shared = Some(BorgClient::new(&borg_repository()?)?.repository_inventory(false)?);
        vec![]
    };
    let checks = fleet::map(
        &plan.instances,
        cfg.as_ref().map_or(1, |c| c.read_workers),
        |i| -> Result<()> {
            if !i.violations.is_empty() {
                return Err(i.violations.join(", "));
            }
            let uuid = i.identity.get("volatile.uuid").ok_or("missing UUID")?;
            let mut points = journals
                .iter()
                .filter(|j| {
                    j.instance_kind == i.kind && matches_capture(j, &i.name, uuid, &i.volumes)
                })
                .collect::<Vec<_>>();
            points.sort_by_key(|j| backup_time(j));
            let old = points
                .iter()
                .rev()
                .find(|j| j.binding.is_none())
                .ok_or("missing completed shared capture")?;
            let archive = |j: &Journal| format!("{host}--prod--{}--{}", i.name, j.recovery_point);
            let stamp =
                |j: &Journal| backup_time(j).ok_or_else(|| "invalid capture timestamp".to_string());
            let start = stamp(old)?;
            let date = |t: u128| lifecycle::restore::capture_time((t / 1_000_000_000) as u64);
            if let (Some(settings), Some(seconds)) = (&cfg, limit) {
                let b = &records[active(&records, &i.name)?];
                if !b.signed() {
                    return Err("signed enrollment required for cutover".into());
                }
                let id = b.identity(i)?;
                let (_, catalog) = b.client(settings)?.repository_inventory(false)?;
                let mut new = points
                    .iter()
                    .filter(|j| j.binding.as_ref() == Some(&id) && backup_time(j) > Some(start));
                let first = new
                    .next()
                    .ok_or("no signed point after the shared capture")?;
                let first_time = stamp(first)?;
                let gap = (first_time - start).div_ceil(1_000_000_000);
                println!(
                    "{}  Last shared {}  First signed {}  Gap {}s  Limit {}s",
                    i.name,
                    date(start),
                    date(first_time),
                    gap,
                    seconds
                );
                if gap > seconds as u128 {
                    return Err("cutover gap exceeds limit".into());
                }
                if !catalog.contains_key(&archive(first)) {
                    return Err("first signed point no longer present".into());
                }
                let policy = b.policy(i)?;
                if !new.any(|j| {
                    backup_time(j) > Some(first_time)
                        && catalog.contains_key(&archive(j))
                        && (policy.windows.is_empty()
                            || j.window
                                .as_ref()
                                .is_some_and(|w| policy.windows.contains(w)))
                }) {
                    return Err(
                        "missing follow-up point in a declared window (or second manual capture)"
                            .into(),
                    );
                }
            } else if let Some((repo, archives)) = &shared {
                let key = archive(old);
                let image = i
                    .identity
                    .get("volatile.base_image")
                    .ok_or("missing image")?;
                if !archives.contains_key(&format!("incus-image--sha256-{image}")) {
                    return Err("shared image absent".into());
                }
                let id = archives.get(&key).ok_or("shared capture absent")?;
                println!(
                    "{}  {}  Repository {repo}  Archive {key}  ID {id}",
                    i.name,
                    date(start)
                );
            }
            Ok(())
        },
    );
    let mut failed = false;
    for (i, result) in plan.instances.iter().zip(checks) {
        if let Err(e) = result {
            failed = true;
            eprintln!("{}  {e}", i.name)
        }
    }
    if failed {
        return Err("migration checks incomplete. Preserve both histories".into());
    }
    println!("Capture checks passed. Independently confirm isolated restore, alerts and rollback access.");
    Ok(())
}

pub fn rotate_writer(name: &str, plan: bool) -> Result<()> {
    let settings = settings()?.ok_or("requires per-instance enrollment")?;
    let cfg = settings
        .enrollment
        .as_ref()
        .ok_or("requires signed enrollment")?;
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    store.require_no_lifecycle()?;
    if store
        .pending()?
        .iter()
        .any(|j| !matches!(j.phase, Phase::Cleaned | Phase::Abandoned))
    {
        return Err("resolve pending captures before rotating a writer".into());
    }
    let records = all()?;
    let old = &records[active(&records, name)?];
    let instance = &selected_plan(Some(name))?.instances[0];
    old.policy(instance)?;
    old.protocol(cfg, None)?;
    let repo = old.repo.as_deref().ok_or("unbound repository")?;
    println!("Rotate the append-only SSH writer for {}. Repository and encryption key stay unchanged.\nRemove only this current authorization:",old.path());
    println!(
        "{}",
        storage_box_entry(
            &old.path(),
            &fs::read(Path::new(&old.credentials()).join("ssh-key.pub"))
                .map_err(|e| e.to_string())?
        )?
    );
    if plan {
        return Ok(());
    }
    private_terminal()?;
    let _guard = wizard_guard(Path::new(ROOT), &old.id)?;
    approve("Prepare a replacement and block host writes during the handoff?")?;
    let intent = Path::new(ROOT).join(format!(
        ".rotate-{}-{}",
        old.id,
        old.generation.as_deref().unwrap_or("initial")
    ));
    if !intent.try_exists().map_err(|e| e.to_string())? {
        let nonce = fs::read_to_string("/proc/sys/kernel/random/uuid")
            .map_err(|e| e.to_string())?
            .trim()
            .replace('-', "");
        create_secret(&intent, nonce.as_bytes())?;
    }
    private(&intent, false)?;
    let generation = fs::read_to_string(&intent).map_err(|e| e.to_string())?;
    if !hex(&generation, 32) || old.generation.as_ref() == Some(&generation) {
        return Err("invalid rotation generation".into());
    }
    let mut new = old.clone();
    new.generation = Some(generation);
    new.repo = None;
    new.prepare_writer()?;
    new.repo = old.repo.clone();
    let operation = format!(
        "rotate-writer-{}-{}",
        old.id,
        UNIX_EPOCH.elapsed().map_err(|e| e.to_string())?.as_nanos()
    );
    store.begin_lifecycle(&operation, &["rotate-writer".into(), name.into()])?;
    let change = || -> Result<()> {
        if std::env::var_os("BACKUP_CONSOLE").is_some() {
            let key = fs::read_to_string(Path::new(&new.credentials()).join("ssh-key.pub"))
                .map_err(|e| e.to_string())?;
            eprintln!(
                "BACKUP/1 replace {} {}",
                old.id,
                key.split_whitespace().nth(1).ok_or("missing writer")?
            );
            approve("Writer change verified. Check denial on both ports?")?;
        } else {
            println!("Exclusion {operation}. Replace only the old line above with the following restricted entry.");
            new.show_authorization()?;
            approve("Old entry removed and replacement installed?")?;
        }
        old.exchange(cfg, None, "deny")?;
        if std::env::var_os("BACKUP_CONSOLE").is_some() {
            println!("Old writer denied on both ports. Verifying the replacement.");
        } else {
            println!(
                "Old writer denied on both ports. Run backup-admin rotate-writer on the workstation."
            );
        }
        if new.exchange(cfg, None, "rotate")? != repo {
            return Err("rotation repository mismatch".into());
        }
        new.client(&settings)?.preflight()?;
        if all()? != records
            || self::settings()?.as_ref() != Some(&settings)
            || &selected_plan(Some(name))?.instances[0] != instance
        {
            return Err("rotation target changed".into());
        }
        new.save()
    };
    if let Err(e) = change() {
        return Err(format!("{e}. {}", store.lifecycle_guidance(&operation)));
    }
    store.resolve_lifecycle(&operation)?;
    println!("Replacement activated. Run backup doctor {name} and renew the independent audit.");
    Ok(())
}

pub fn independent_maintenance(args: &[String]) -> Result<()> {
    let [mode, rest @ ..] = args else {
        return Err("expected maintenance audit|revoked|compact [SERVICE_ID]".into());
    };
    if !matches!(mode.as_str(), "audit" | "revoked" | "compact") || rest.len() > 1 {
        return Err("invalid maintenance action or service ID".into());
    }
    private_terminal()?;
    let cfg = settings()?
        .and_then(|s| s.enrollment)
        .ok_or("signed enrollment required")?;
    // Finish the menu before acquiring the lifecycle lock. Recheck the chosen
    // identity and eligibility under the lock, even if the list has changed.
    let eligible = |b: &Binding| {
        b.attested
            && b.repo.is_some()
            && b.retired == (mode == "revoked")
            && !b.reserved()
            && !b.uuid.starts_with("recovery:")
    };
    let selected;
    let id = if let Some(id) = rest.first() {
        if !hex(id, 32) {
            return Err("invalid service ID".into());
        }
        id
    } else {
        let mut choices: Vec<_> = all()?.into_iter().filter(eligible).collect();
        choices.sort_by_key(Binding::path);
        if choices.is_empty() {
            return Err(format!("no eligible services for {mode}"));
        }
        for (index, b) in choices.iter().enumerate() {
            println!("{:3}  {}", index + 1, b.path());
        }
        let index = prompt(&format!("Select a service number for {mode}"))?
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or("invalid service number")?;
        selected = choices
            .get(index)
            .ok_or("invalid service number")?
            .id
            .clone();
        &selected
    };
    // Allow review and cancellation before acquiring the lifecycle lock.
    // The host hint is advisory. Recheck eligibility and identity below.
    let last_check = |binding: &Binding| {
        binding
            .repo
            .as_deref()
            .and_then(backup_guests::archive::RepositoryCheck::load)
    };
    let reviewed = if mode == "audit" && std::env::var_os("BACKUP_CONSOLE").is_some() {
        let b = all()?
            .into_iter()
            .find(|b| b.id == *id && eligible(b))
            .ok_or("no active signed service for audit")?;
        let check = last_check(&b);
        let (time, digest) = check
            .as_ref()
            .map_or((0, "-"), |c| (c.time, c.catalog.as_str()));
        eprintln!("BACKUP/1 review {id} {time} {digest}");
        let mut answer = String::new();
        std::io::stdin()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        if answer != "proceed\n" {
            return Err("audit cancelled before maintenance".into());
        }
        Some((b, check))
    } else {
        None
    };
    let store = JournalStore::open(Path::new("/var/lib/incus-backup/journals"))?;
    store.require_no_lifecycle()?;
    if store
        .pending()?
        .iter()
        .any(|j| !matches!(j.phase, Phase::Cleaned | Phase::Abandoned))
    {
        return Err("resolve pending backups before maintenance".into());
    }
    let binding = all()?
        .into_iter()
        .find(|b| b.id == *id)
        .ok_or("unknown service ID")?;
    if reviewed.is_some_and(|(b, check)| b != binding || check != last_check(&binding)) {
        return Err(
            "service or verification evidence changed during review. Retry the audit".into(),
        );
    }
    if !eligible(&binding) {
        return Err(
            "expected an active signed service for audit or retired service for revocation".into(),
        );
    }
    let _guard = wizard_guard(Path::new(ROOT), id)?;
    binding.protocol(&cfg, None)?;
    let operation = format!(
        "maintenance-{}-{}",
        id,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos()
    );
    store.begin_lifecycle(
        &operation,
        &["maintenance".into(), mode.clone(), id.clone()],
    )?;
    eprintln!(
        "Maintenance exclusion {operation} for {}. Interrupted sessions require inspection.",
        binding.name
    );
    if mode == "revoked" && std::env::var_os("BACKUP_CONSOLE").is_some() {
        eprintln!("BACKUP/1 revoke {id}");
        approve("Writer removed. Check denial on both ports?")
            .map_err(|e| format!("{e}. {}", store.lifecycle_guidance(&operation)))?;
    }
    if let Err(error) = binding.exchange(&cfg, None, mode) {
        return Err(format!("{error}. {}", store.lifecycle_guidance(&operation)));
    }
    store.resolve_lifecycle(&operation)?;
    println!("Signed maintenance evidence acknowledged. Exclusion released.");
    Ok(())
}

pub fn recover(args: &[String]) -> Result<()> {
    let [name, id, repo] = args else {
        return Err("expected recover-host NAME SERVICE_ID REPOSITORY_ID".into());
    };
    if !name_is_safe(name) || !hex(id, 32) || !hex(repo, 64) {
        return Err("invalid service or repository identity".into());
    }
    private_terminal()?;
    let settings = settings()?.ok_or("per-instance backups required")?;
    let cfg = settings
        .enrollment
        .as_ref()
        .ok_or("configure signed enrollment first")?;
    let store = enrollment_store(name)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(ROOT)
        .map_err(|e| e.to_string())?;
    let check = || -> Result<Option<Binding>> {
        if !run_plan(Some(name))?.instances.is_empty() {
            return Err("recovery requires an absent service".into());
        }
        let mut previous = None;
        for row in all()? {
            if row.id == *id {
                if !row.retired
                    || row.name != *name
                    || row.repo.as_ref() != Some(repo)
                    || row.endpoint.as_ref() != cfg.trust.get("storage")
                {
                    return Err("cannot replace active or mismatched identity".into());
                }
                previous = Some(row);
            } else if row.repo.as_ref() == Some(repo)
                || (row.name == *name && (!row.retired || row.id[..12] == id[..12]))
            {
                return Err("repository, path or live service conflict".into());
            }
        }
        Ok(previous)
    };
    let previous = check()?;
    if let Some(old) = &previous {
        if old.uuid.starts_with("recovery:") {
            old.client(&settings)?.preflight()?;
            println!("Already imported. Continue with supervised restore.");
            return Ok(());
        }
    }
    let guard = wizard_guard(Path::new(ROOT), id)?;
    let pending = Path::new(ROOT).join(format!(".recover-{id}"));
    if !pending.try_exists().map_err(|e| e.to_string())? {
        let nonce = fs::read_to_string("/proc/sys/kernel/random/uuid")
            .map_err(|e| e.to_string())?
            .trim()
            .replace('-', "");
        create_secret(&pending, format!("{name} {repo} {nonce}").as_bytes())?;
    }
    private(&pending, false)?;
    let intent = fs::read_to_string(&pending).map_err(|e| e.to_string())?;
    let generation = intent
        .strip_prefix(&format!("{name} {repo} "))
        .filter(|g| hex(g, 32))
        .ok_or("different pending import")?;
    let mut b = Binding {
        schema: 1,
        name: name.clone(),
        id: id.clone(),
        uuid: format!("recovery:{id}"),
        kind: String::new(),
        volumes: vec![],
        repo: None,
        endpoint: Some(cfg.value("storage")?.into()),
        retired: true,
        reservation_revision: None,
        attested: true,
        generation: Some(generation.into()),
    };
    drop(store);
    println!(
        "Recovery for {name}  {id}\nRepository {repo}  {}",
        cfg.value("storage")?
    );
    approve(&format!(
        "Previous host fenced and old writer revoked. Start recovery for {name}?"
    ))?;
    b.prepare_writer()?;
    b.repo = Some(repo.clone());
    if b.exchange(cfg, None, "recover")? != *repo {
        return Err("unexpected recovery repository".into());
    }
    let receipt: serde_json::Value = serde_json::from_slice(
        &fs::read(Path::new(&b.credentials()).join("receipt.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let req = &receipt["message"]["body"]["request"];
    b.kind = req["kind"].as_str().ok_or("missing service kind")?.into();
    let config = lifecycle::config().map_err(|e| e.to_string())?;
    if req["source"] != config.repository {
        return Err("wrong source".into());
    }
    lifecycle::recovery_spec(
        &config,
        &b.kind,
        req["revision"].as_str().ok_or("missing revision")?,
    )
    .map_err(|e| e.to_string())?;
    b.client(&settings)?.preflight()?;
    drop(guard);
    let _store = enrollment_store(name)?;
    let _guard = wizard_guard(Path::new(ROOT), id)?;
    if check()? != previous || self::settings()?.as_ref() != Some(&settings) {
        return Err("recovery target changed".into());
    }
    b.save()?;
    fs::remove_file(pending).map_err(|e| e.to_string())?;
    println!("Imported {name} for supervised restore only. Run backup-guests restore prod {name} ARCHIVE --service-id {id} --plan");
    Ok(())
}

fn restore_enrolled(
    b: &Binding,
    records: &[Binding],
    cfg: &Settings,
    args: &[String],
    menu: bool,
) -> Result<()> {
    require_recoverable(b, records)?;
    let client = b.client(cfg)?;
    client.preflight()?;
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    client.configure_recovery(&mut command);
    if menu {
        command.env("INCUS_RESTORE_CATALOG", &b.id);
    }
    command
        .args(args)
        .status()
        .map_err(|e| e.to_string())?
        .success()
        .then_some(())
        .ok_or("restore did not complete".into())
}

// The existing restore worker verifies the entire approved plan and fences
// the old root. Refresh the local Incus UUID only after it returns success,
// still under the supervising lifecycle lock.
pub fn restore(args: &[String]) -> Result<()> {
    let named = args.starts_with(&["restore".into(), "prod".into()])
        && args.len() >= 3
        && !args[2].starts_with('-');
    let menu =
        args.len() == 3 || args.len() == 4 && matches!(args[3].as_str(), "--list" | "--plan");
    let point = args.get(3).map(String::as_str).unwrap_or_default();
    if named && menu && std::env::var_os("INCUS_RESTORE_CATALOG").is_none() {
        if let Some(cfg) = settings()? {
            load_environment()?;
            let records = all()?;
            let b = &records[active(&records, &args[2])?];
            return restore_enrolled(b, &records, &cfg, args, true);
        }
    }
    // A shutdown snapshot and the earlier safety backup are distinct
    // captures. Only offer the recorded fallback for the accepted upgrade.
    if named
        && point.starts_with("pre-upgrade-")
        && backup_guests::local::lifecycle_point(point)
        && (args.len() == 4 || args.len() == 5 && args[4] == "--plan")
        && settings()?.is_some()
        && !lifecycle::restore::can_clone(&args[2], point)
    {
        let name = &args[2];
        let plan = selected_plan(Some(name))?;
        let instance = plan.instances.first().ok_or("service missing")?;
        let guest =
            lifecycle::query(PROJECT, &format!("instances/{name}")).map_err(|e| e.to_string())?;
        let cfg = &guest["config"];
        let records = all()?;
        let binding = &records[active(&records, name)?];
        let journals = JournalStore::inspect(Path::new("/var/lib/incus-backup/journals"))?;
        let journal = rotation_source(&journals, instance, &binding.identity(instance)?)
            .filter(|j| {
                cfg["user.service.accepted-trial"] == point
                    && cfg["user.service.recovery-point"] == point
                    && j.binding
                        .as_ref()
                        .is_some_and(|b| cfg["user.service.previous-image"] == b.image)
            })
            .ok_or("no verified safety backup for this shutdown point")?;
        println!("Local rollback unavailable. The earlier Borg safety backup {} covers protected volumes only. Later writes may differ.",journal.recovery_point);
        let mut resolved = args[..3].to_vec();
        resolved.extend([
            format!("{}--prod--{name}--{}", host_name()?, journal.recovery_point),
            "--service-id".into(),
            binding.id.clone(),
        ]);
        resolved.extend_from_slice(&args[4..]);
        return restore(&resolved);
    }
    if named
        && (point == "--latest"
            || backup_guests::local::rolling_point(point) && settings()?.is_some())
    {
        if args.len() > 5 || args.get(4).is_some_and(|v| v != "--plan") {
            return Err("expected restore prod NAME POINT [--plan]".into());
        }
        let name = &args[2];
        let records = all()?;
        let binding = &records[active(&records, name)?];
        require_recoverable(binding, &records)?;
        let latest = if point == "--latest" {
            let plan = selected_plan(Some(name))?;
            let instance = plan.instances.first().ok_or("service missing")?;
            let journals = JournalStore::inspect(Path::new("/var/lib/incus-backup/journals"))?;
            Some(
                latest_matching_point(&journals, instance, &binding.identity(instance)?)
                    .ok_or("no completed point for this deployment")?
                    .clone(),
            )
        } else {
            None
        };
        let key = latest.as_ref().map_or(point, |j| &j.recovery_point);
        let mut resolved = args[..3].to_vec();
        if backup_guests::rolling::read(name, key).is_ok_and(|r| {
            latest.as_ref().is_none_or(|j| j == &r.journal)
                && r.journal.binding.as_ref().is_some_and(|b| {
                    b.service_id == binding.id && binding.repo.as_ref() == Some(&b.repository_id)
                })
                && r.check().is_ok()
        }) && lifecycle::restore::can_clone(name, key)
        {
            println!("Using local ZFS snapshots for {key}");
            resolved.push(key.to_owned());
            resolved.extend_from_slice(&args[4..]);
            return lifecycle::restore::run(&resolved).map_err(|e| e.to_string());
        }
        println!("Local clone unavailable. Using the matching Borg archive for {key}");
        resolved.extend([
            format!("{}--prod--{name}--{key}", host_name()?),
            "--service-id".into(),
            binding.id.clone(),
        ]);
        resolved.extend_from_slice(&args[4..]);
        return restore(&resolved);
    }
    if args.first().is_some_and(|v| v == "restore") && args.iter().any(|v| v == "--service-id") {
        if !(args.len() == 6 || (args.len() == 7 && args[6] == "--plan"))
            || args[1] != "prod"
            || args[4] != "--service-id"
            || args[3].starts_with('-')
        {
            return Err("expected restore prod NAME ARCHIVE --service-id FULL_ID [--plan]".into());
        }
        load_environment()?;
        let config = settings()?.ok_or("per-instance settings required")?;
        let records = all()?;
        let b = records
            .iter()
            .find(|b| b.name == args[2] && b.id == args[5])
            .ok_or("no matching repository")?;
        let selected = [&args[..4], &args[6..]].concat();
        return restore_enrolled(b, &records, &config, &selected, false);
    }
    let run = || lifecycle::restore::run(args).map_err(|e| e.to_string());
    if args.len() != 2 || args[0] != "--restore-worker" || settings()?.is_none() {
        return run();
    }
    lifecycle::require_supervisor().map_err(|e| e.to_string())?;
    let path = Path::new(&args[1]);
    private(path, false)?;
    let plan: serde_json::Value =
        serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let manifest: Manifest =
        serde_json::from_value(plan["point"]["manifest"].clone()).map_err(|e| e.to_string())?;
    let identity = manifest
        .binding
        .ok_or("restore requires an enrolled recovery point")?;
    let records = all()?;
    let binding = records
        .iter()
        .find(|b| b.id == identity.service_id && b.name == manifest.instance)
        .ok_or("restore the escrowed registry record and restricted credentials before recovery")?;
    require_recoverable(binding, &records)?;
    if binding.repo.as_ref() != Some(&identity.repository_id)
        || plan["repository_id"] != identity.repository_id
        || records
            .iter()
            .any(|b| !b.retired && b.name == manifest.instance && b.id != identity.service_id)
    {
        return Err("restore would cross service or repository identities".into());
    }
    if binding.retired && !plan["current"].is_null() {
        return Err("recovery import requires an absent instance".into());
    }
    if !plan["current"].is_null() {
        binding.validate_live(&selected_plan(Some(&manifest.instance))?.instances[0])?;
    }
    run()?;
    let live = selected_plan(Some(&manifest.instance))?;
    let mut updated = Binding::from_instance(&live.instances[0], binding.id.clone())?;
    if updated.kind != binding.kind {
        return Err("restored service kind differs from enrollment".into());
    }
    updated.repo = binding.repo.clone();
    updated.attested = binding.attested;
    updated.generation = binding.generation.clone();
    updated.endpoint = binding.endpoint.clone();
    updated.policy(&live.instances[0])?;
    updated.save()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_is_not_an_active_repository() {
        let binding = Binding {
            schema: 1,
            name: "app".into(),
            id: "a".repeat(32),
            uuid: "uuid".into(),
            kind: "app".into(),
            volumes: vec![],
            repo: None,
            endpoint: None,
            retired: false,
            reservation_revision: None,
            attested: false,
            generation: None,
        };
        assert!(active(std::slice::from_ref(&binding), "app")
            .unwrap_err()
            .contains("pending"));
        let mut record = binding;
        record.repo = Some("b".repeat(64));
        record.uuid = format!("pending:{}", record.id);
        assert!(require_recoverable(&record, &[]).is_err());
        record.retired = true;
        record.uuid = "old-instance".into();
        assert!(require_recoverable(&record, &[]).is_err());
        record.attested = true;
        record.generation = Some("d".repeat(32));
        assert!(require_recoverable(&record, &[]).is_err());
        record.uuid = format!("recovery:{}", record.id);
        require_recoverable(&record, &[]).unwrap();
        let mut other = record.clone();
        other.retired = false;
        other.id = "c".repeat(32);
        assert!(require_recoverable(&record, &[other]).is_err());
    }

    #[test]
    fn wizard_guard_is_per_service_and_released_on_cancel() {
        let root = std::env::temp_dir().join(format!("wizard-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let first = wizard_guard(&root, "a").unwrap();
        assert!(wizard_guard(&root, "a").is_err());
        let _second = wizard_guard(&root, "b").unwrap();
        drop(first);
        assert!(wizard_guard(&root, "a").is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn storage_box_limits_the_key_to_one_repository() {
        let path = "borg/t3-lab-123456abcdef";
        let entry = storage_box_entry(path, b"ssh-ed25519 ABC+/= arbitrary comment\n").unwrap();
        assert_eq!(
            entry,
            r#"restrict,command="borg-1.4 serve --append-only --restrict-to-repository /home/borg/t3-lab-123456abcdef" ssh-ed25519 ABC+/="#
        );
        assert_eq!(
            entry,
            storage_box_entry(path, b"ssh-ed25519 ABC+/=").unwrap()
        );
    }

    #[test]
    fn storage_box_rejects_unsafe_entries() {
        for path in [
            "borg/../other",
            "borg/a\" x",
            "borg/a\nb",
            "/home/borg",
            "borg/",
        ] {
            assert!(storage_box_entry(path, b"ssh-ed25519 ABC").is_err());
        }
        for key in [
            "ssh-rsa ABC",
            "ssh-ed25519",
            "ssh-ed25519 ABC\nssh-ed25519 DEF",
            "ssh-ed25519 ABC\rDEF",
            "ssh-ed25519 A\"B",
        ] {
            assert!(storage_box_entry("borg/app-123456abcdef", key.as_bytes()).is_err());
        }
    }
}
