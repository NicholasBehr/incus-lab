//! Independent workstation inventory, signed review, and operator-only reclaim.
use crate::{console, protocol::*, workstation};
use std::{collections::BTreeMap, fmt::Write as _, os::unix::fs::OpenOptionsExt};

mod audit;
mod authorization;
mod evidence;
mod fixture;

pub use audit::stamp;
use audit::*;
pub use authorization::{check_entry, revoked, update, verify_entry};
pub use evidence::copy;
pub use fixture::{drill, rehearse};

const DAY: i64 = 86400;
type Catalog = BTreeMap<String, String>;
type Record = (String, Value, Value);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Status,
    Maintenance,
    Audit,
    Initial,
    Revoked,
    Compact,
}
impl Action {
    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "status" => Self::Status,
            "maintenance" => Self::Maintenance,
            "audit" => Self::Audit,
            "initial" => Self::Initial,
            "revoked" => Self::Revoked,
            "compact" => Self::Compact,
            _ => return Err("unknown maintenance action".into()),
        })
    }
    fn readonly(self) -> bool {
        matches!(self, Self::Status | Self::Maintenance)
    }
    fn mode(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Maintenance => "maintenance",
            Self::Audit | Self::Initial => "audit",
            Self::Revoked => "revoked",
            Self::Compact => "compact",
        }
    }
}

struct Operation<'a> {
    cfg: &'a Value,
    work: &'a Path,
    action: Action,
    file: Option<&'a Path>,
    console: bool,
    width: usize,
}

struct Inspection {
    row: Audit,
    issues: Vec<&'static str>,
    text: String,
    summary: Value,
}

struct Service<'a> {
    op: &'a Operation<'a>,
    item: &'a str,
    req: &'a Value,
    data: &'a Value,
    name: &'a str,
    sid: &'a str,
    repo: &'a str,
    root: PathBuf,
    proof: Value,
    chain: evidence::History,
    transport: Vec<String>,
    scratch: PathBuf,
    // Keep exclusion throughout inspection, confirmation, signing, and host release.
    _lock: fs::File,
}

impl<'a> Service<'a> {
    fn open(op: &'a Operation, record: &'a Record) -> Result<Self> {
        let (item, req, data) = record;
        let trust = &op.cfg["trust"];
        let sid = hexid(s(&req["id"])?, 32)?;
        let name = name(s(&req["name"])?)?;
        let repo = hexid(s(&data["repository"])?, 64)?;
        let root = evidence::state(op.cfg)?.join(sid);
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("lock"))?;
        lock.try_lock()
            .map_err(|_| "another workstation operation holds the service lock")?;
        let proof = receipt(&evidence::read(&root.join("receipt.json"))?, trust, name)?;
        require(
            proof["item"] == *item && proof["repository"] == repo && proof["request"]["id"] == sid,
            "receipt or escrow changed",
        )?;
        let chain = evidence::history(&root, trust, sid)?;
        let scratch = op.work.join(format!("inspect-{repo}"));
        fs::create_dir(&scratch)?;
        let pins = scratch.join("storage");
        fs::write(&pins, known(trust, 23)?)?;
        let transport = ssh(&op.work.join("storageKey.pub"), &pins, 23, true);
        Ok(Self {
            op,
            item,
            req,
            data,
            name,
            sid,
            repo,
            root,
            proof,
            chain,
            transport,
            scratch,
            _lock: lock,
        })
    }

    fn snapshot(&self) -> Result<Inventory> {
        let trust = &self.op.cfg["trust"];
        let path = format!("borg/{}", basename(self.req)?);
        let target = url(self.req)?;
        let base = self.op.work.join(self.repo);
        let client = Borg {
            base: &base,
            transport: &self.transport,
            password: s(&self.data["password"])?,
        };
        let remote =
            |cmd: &str| workstation::storage_command(&self.transport, s(&trust["storage"])?, cmd);
        let req = &self.proof["request"];
        let retired = self.op.action == Action::Revoked
            || self
                .chain
                .prior
                .as_ref()
                .is_some_and(|a| a.inventory.revoked);
        let check = || -> Result<i64> {
            require(
                workstation::storage_config(&remote, &path)? == self.repo,
                "repository ID changed",
            )?;
            if retired {
                revoked(&remote("cat .ssh/authorized_keys")?, s(&req["writer"])?)?
            } else {
                workstation::check_access(&remote, req, &self.scratch)?
            }
            workstation::transaction(&remote, &path)
        };
        let before = check()?;
        require(
            before >= num(&self.proof["after"])?,
            "writer transaction history regressed",
        )?;
        let exported = text(client.call(&["key", "export", &target, "-"], b"")?)?;
        require(
            exported
                .split_whitespace()
                .eq(s(&self.data["key"])?.split_whitespace()),
            "escrow key mismatch",
        )?;
        let (_, archives) = client.inventory(&target, Some(self.repo))?;
        let mut pairs = Catalog::new();
        for key in archives.keys() {
            if matches("incus-image--sha256-[a-f0-9]{64}", key) {
                continue;
            }
            let (_, image) =
                workstation::inspect_point(&client, self.req, self.data, &archives, key)?;
            pairs.insert(key.clone(), format!("incus-image--sha256-{image}"));
        }
        require(
            !pairs.is_empty()
                && client.inventory(&target, Some(self.repo))?.1 == archives
                && check()? == before,
            "empty or changing inventory",
        )?;
        Ok(Inventory {
            service: self.sid.into(),
            repository: self.repo.into(),
            item: self.item.into(),
            profile: digest(encode(self.op.cfg)),
            trust: digest(encode(trust)),
            writer: digest(encode(&req["writer"])),
            transaction: before,
            archives,
            pairs,
            revoked: retired,
            time: now(),
        })
    }

    fn inspect(&self) -> Result<Inspection> {
        let inventory = self.snapshot()?;
        let prior = self.chain.prior.as_ref();
        let (removed, issues) = compare(prior, &inventory);
        let last_loss = if removed.is_empty() {
            prior.map_or(0, |a| a.last_loss)
        } else {
            inventory.time
        };
        let review = prior.map(|a| a.review.clone()).unwrap_or_default();
        let row = Audit {
            inventory,
            last_loss,
            review,
            parent: self.chain.head.clone(),
            sequence: prior.map_or(1, |a| a.sequence + 1),
            reclaimed: None,
        };
        let inv = &row.inventory;
        let mut warnings = issues.clone();
        if let Some(previous) = prior {
            if inv.time.saturating_sub(previous.inventory.time) > 31 * DAY {
                warnings.push("audit overdue")
            }
        }
        let message = if warnings.is_empty() {
            "metadata checked".to_string()
        } else {
            warnings.join(", ")
        };
        let holds = row.blockers(inv.time);
        let reclaim = if prior.is_none() || !warnings.is_empty() {
            "audit required".to_owned()
        } else if row.last_loss == 0 {
            "nothing to reclaim".into()
        } else if !holds.is_empty() {
            holds.join(", ")
        } else if prior.is_some_and(|a| a.reclaim_ready(inv, inv.time).is_ok()) {
            "eligible for review".into()
        } else {
            "fresh audit required".into()
        };
        let mut output = format!(
            "{:<width$}  {:.12}  {:6}  {:11}  {message:20}  {reclaim}\n",
            self.name,
            self.sid,
            inv.pairs.len(),
            inv.transaction,
            width = self.op.width
        );
        if self.op.action != Action::Status {
            writeln!(
                output,
                "Service ID {} Repository {} previous evidence {}",
                self.sid,
                self.repo,
                row.parent.as_deref().unwrap_or("none")
            )?;
            if row.last_loss > 0 && inv.time.saturating_sub(row.last_loss) < 30 * DAY {
                writeln!(
                    output,
                    "Deletion grace ends {} UTC",
                    stamp(row.last_loss.saturating_add(30 * DAY))?
                )?;
            }
            if !inv.revoked && self.op.action == Action::Maintenance {
                writeln!(output, "For compaction, review a repository check within 40 days, a restore drill within 90 days, available storage and reserve. Use backup audit {} to record evidence.", self.name)?;
                writeln!(
                    output,
                    "Expected port 23 entry. Remove only after retirement or incident fencing.\n{}",
                    authorization::rule(self.req, s(&self.proof["request"]["writer"])?)?
                )?;
            }
            if self.op.file.is_some() || self.op.action == Action::Maintenance {
                for (key, id) in &inv.archives {
                    let flag = if row.review.remove.contains(id) {
                        " planned removal"
                    } else {
                        ""
                    };
                    writeln!(output, "{id} {key}{flag}")?;
                }
            }
            if let Some(previous) = prior {
                for key in removed {
                    writeln!(
                        output,
                        "Missing {} {key}",
                        previous.inventory.archives[&key]
                    )?
                }
                writeln!(
                    output,
                    "Previous signed review\n{}",
                    previous.review.summary()?
                )?;
                let loss = if last_loss > 0 {
                    format!("{} UTC", stamp(last_loss)?)
                } else {
                    "none".into()
                };
                writeln!(output, "Last observed removal {loss}")?;
            }
        }
        // Only public inventory metadata belongs in the workstation report.
        let summary = json!({
            "service": self.name, "service_id": self.sid, "repository_id": self.repo,
            "points": inv.pairs.len(), "transaction": inv.transaction, "inventory": message,
            "compaction": reclaim, "audit_required": !issues.is_empty(),
        });
        Ok(Inspection {
            row,
            issues,
            text: output,
            summary,
        })
    }

    fn unchanged(&self, inventory: &Inventory) -> Result<Inventory> {
        let mut current = self.snapshot()?;
        let time = current.time;
        current.time = inventory.time;
        require(
            &current == inventory && time >= inventory.time,
            "Inventory or access changed. Inspect before releasing exclusion.",
        )?;
        current.time = time;
        Ok(current)
    }

    fn confirm_reclaim(&self, current: &Inventory) -> Result<()> {
        let file = self
            .op
            .file
            .ok_or("Export the signed audit before compacting.")?;
        let prior = self.chain.prior.as_ref().ok_or("Missing signed audit")?;
        require(
            file.canonicalize()? != self.root.canonicalize()?
                && Some(evidence::check(self.op.cfg, self.sid, file)?) == self.chain.head
                && evidence::history(&self.root, &self.op.cfg["trust"], self.sid)?.head
                    == self.chain.head,
            "Export and verify the latest audit independently before reclaim.",
        )?;
        prior.reclaim_ready(current, now())
    }

    fn reclaim(&self, row: &mut Audit) -> Result<()> {
        self.confirm_reclaim(&row.inventory)?;
        let helper = std::env::var("BACKUP_ADMIN_COMPACT")?;
        println!("A full check runs before compaction and another after it. Deleted data may become unrecoverable.");
        approve(&format!("Confirm provider acceptance, independent rollback copy, capacity and exclusive access. Irreversibly compact {}?",basename(self.req)?))?;
        let target = url(self.req)?;
        let base = self.op.work.join(self.repo);
        let client = Borg {
            base: &base,
            transport: &self.transport,
            password: s(&self.data["password"])?,
        };
        let verify = || {
            client.invoke(
                "borg",
                &["check", "--verify-data", &target],
                b"",
                LARGE,
                86400,
            )
        };
        println!("1/3  Full data verification before reclaim");
        verify()?;
        self.confirm_reclaim(&self.unchanged(&row.inventory)?)?;
        println!("2/3  Compacting under the exclusive Borg lock");
        let plan = json!({"repository":self.repo,"archives":row.inventory.archives});
        client.invoke(&helper, &["compact", &target], &encode(&plan), LARGE, 86400)?;
        println!("3/3  Verifying surviving data and image pairs");
        verify()?;
        let current = self.unchanged(&row.inventory)?;
        row.inventory.time = current.time;
        row.review.full_check = current.time;
        row.reclaimed = Some(current.time);
        row.last_loss = 0;
        Ok(())
    }

    fn review(&self, row: &mut Audit, suggestion: Option<(i64, &str)>) -> Result<()> {
        let review = match self.op.file {
            Some(file) => serde_json::from_slice::<Review>(&fs::read(file)?)?,
            None => {
                let free = workstation::storage_command(
                    &self.transport,
                    s(&self.op.cfg["trust"]["storage"])?,
                    "df -k .",
                )
                .ok()
                .and_then(|data| available(&data));
                interactive_review(&row.inventory, &row.review, suggestion, free)?
            }
        };
        review.validate(&row.inventory)?;
        let released: Vec<_> = row
            .review
            .hold
            .iter()
            .filter(|id| !review.hold.contains(id))
            .cloned()
            .collect();
        if !released.is_empty() {
            println!("Releasing holds {}", released.join(", "));
            approve("Release these recovery holds?")?;
        }
        row.review = review;
        println!("Review before signing\n{}", row.review.summary()?);
        let blockers = row.blockers(row.inventory.time);
        println!(
            "Compaction prerequisites   {}",
            if blockers.is_empty() {
                "review complete".into()
            } else {
                blockers.join(", ")
            }
        );
        approve(&format!(
            "Sign the {} inventory and review for {} in {}?",
            self.op.action.mode(),
            self.name,
            basename(self.req)?
        ))?;
        Ok(())
    }

    fn prepare(&self, suggestion: Option<(i64, &str)>) -> Result<Audit> {
        let action = self.op.action;
        let trust = &self.op.cfg["trust"];
        let Inspection {
            mut row,
            issues,
            text: output,
            ..
        } = self.inspect()?;
        print!("{output}");
        if let Some(prior) = &self.chain.prior {
            if action == Action::Audit && issues == ["writer changed"] {
                let id = hexid(&prior.inventory.writer, 64)?;
                let old = receipt(
                    &evidence::read(&self.root.join(format!("prior-{id}.json")))?,
                    trust,
                    self.name,
                )?;
                require(
                    old["repository"] == self.repo
                        && old["item"] == self.item
                        && old["request"]["id"] == self.sid
                        && digest(encode(&old["request"]["writer"])) == id
                        && self.proof["request"]["existing"] == self.repo,
                    "missing previous signed writer receipt",
                )?;
                approve("Confirm the reviewed writer rotation and carry forward the audit chain?")?;
            } else {
                require(
                    issues.is_empty(),
                    "inventory drift. Preserve evidence and investigate",
                )?
            }
        }
        if action == Action::Initial {
            require(self.chain.prior.is_none() && self.proof["request"]["existing"].is_null()
                && row.inventory.pairs.len() == 1 && row.inventory.archives.len() == 2,
                "Expected only the first recovery pair. Inspect backup inventory and run backup audit manually.")?;
            let (point, image) = row
                .inventory
                .pairs
                .first_key_value()
                .ok_or("Missing recovery pair")?;
            println!(
                "First recovery pair {} UTC   point {:.12}   image {:.12}   no removals",
                workstation::point_time(point)?,
                row.inventory.archives[point],
                row.inventory.archives[image]
            );
        } else if action == Action::Compact {
            self.reclaim(&mut row)?
        } else {
            self.review(&mut row, suggestion)?
        }
        Ok(row)
    }

    fn exchange(
        &self,
        reader: &mut impl BufRead,
        writer: &mut impl Write,
        console: Option<&mut console::Console>,
        prepared: Option<Audit>,
    ) -> Result<()> {
        let hello = receive(reader)?;
        let trust = &self.op.cfg["trust"];
        let action = self.op.action;
        let mut expected = json!({"mode":action.mode(),"service":self.sid,"repository":self.repo,"writer":self.proof["request"]["writer"],"nonce":hexid(s(&hello["nonce"])?,64)?,"trust":trust});
        if hello.get("previous").is_some() || action == Action::Compact {
            expected["previous"] = json!(self.chain.head)
        }
        if let Some(console) = console {
            console.challenge(&hello)?;
            expected["expires"] = hello["expires"].clone();
            require(
                (1..=86460).contains(&num(&hello["expires"])?.saturating_sub(now())),
                "Expired maintenance challenge",
            )?;
        }
        require(
            hello == expected,
            "Host and workstation evidence differ. Reconcile before release.",
        )?;
        if !self.op.console {
            require(
                prompt("Type the code displayed on the host > ")? == digest(encode(&hello))[..16],
                "host challenge declined",
            )?
        }
        let mut row = match prepared {
            Some(row) => row,
            None => self.prepare(None)?,
        };
        if action != Action::Compact {
            row.inventory = self.unchanged(&row.inventory)?;
        }
        require(
            evidence::history(&self.root, trust, self.sid)?.head == self.chain.head,
            "audit history changed",
        )?;
        let signing = self.op.work.join("signingKey.pub");
        let envelope = signed("inventory-v1", &json!(row), &signing)?;
        let file = self.root.join(format!("audit-{:08}.json", row.sequence));
        require(!file.try_exists()?, "evidence collision")?;
        save(&file, &envelope)?;
        let evidence = digest(encode(&envelope));
        println!("Preserve inventory and this digest independently: {evidence}");
        let release = json!({"challenge":hello,"evidence":evidence,"policy":{"remove":row.review.remove,"hold":row.review.hold,"expires":row.inventory.time+31*DAY}});
        send(writer, &signed("maintenance-release", &release, &signing)?)?;
        require(
            receive(reader)? == json!({"released":evidence}),
            "check host exclusion before retry",
        )
    }

    fn operate(&self, existing: Option<console::Console>) -> Result<()> {
        if self.op.console {
            if self.op.action == Action::Compact {
                self.confirm_reclaim(
                    &self
                        .chain
                        .prior
                        .as_ref()
                        .ok_or("Export the signed audit before compacting.")?
                        .inventory,
                )?;
            }
            if matches!(self.op.action, Action::Initial | Action::Audit) {
                return console::audit(
                    self.op.cfg,
                    self.op.work,
                    self.name,
                    self.sid,
                    existing,
                    |time, catalog| self.prepare(Some((time, catalog))),
                    |console, r, w, row| self.exchange(r, w, Some(console), Some(row)),
                );
            }
            console::run(
                self.op.cfg,
                self.op.work,
                self.name,
                &["maintenance", self.op.action.mode(), self.sid],
                Some(self.sid),
                |console, r, w| self.exchange(r, w, Some(console), None),
            )
        } else {
            workstation::connect(self.op.cfg, self.name, |r, w| {
                self.exchange(r, w, None, None)
            })
        }
    }
}

pub(crate) fn initial(
    cfg: &Value,
    work: &Path,
    sid: &str,
    existing: Option<console::Console>,
) -> Result<()> {
    println!("Checking the first recovery pair before signing.");
    execute(cfg, work, "initial", Some(sid), None, true, existing).inspect_err(|_| {
        eprintln!("Enrollment completed. Check backup inventory {sid} before retrying. If the baseline is missing, use backup audit {sid}.");
    })
}

pub fn operate(
    cfg: &Value,
    work: &Path,
    action: &str,
    sid: Option<&str>,
    file: Option<&Path>,
    console: bool,
) -> Result<()> {
    execute(cfg, work, action, sid, file, console, None)
}

fn execute(
    cfg: &Value,
    work: &Path,
    action: &str,
    sid: Option<&str>,
    file: Option<&Path>,
    console: bool,
    existing: Option<console::Console>,
) -> Result<()> {
    let structured = action == "inventory-json";
    let action = if structured {
        Action::Status
    } else {
        Action::parse(action)?
    };
    let mut services = Vec::new();
    let mut missing = Vec::new();
    require(
        action.readonly() || sid.is_some(),
        "Select exactly one service",
    )?;
    let mut records = workstation::vault_records(cfg, sid)?;
    records.sort_by(|a, b| {
        a.1["name"]
            .as_str()
            .cmp(&b.1["name"].as_str())
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut failed = false;
    if sid.is_none() {
        let local = evidence::state(cfg)?;
        if local.try_exists()? {
            for entry in fs::read_dir(local)? {
                let entry = entry?;
                let id = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "invalid state path")?;
                if entry.path().join("receipt.json").try_exists()?
                    && !records.iter().any(|(_, req, _)| req["id"] == id)
                {
                    let id = hexid(&id, 32)?;
                    if structured {
                        missing.push(id.to_owned());
                    } else {
                        println!("Missing escrow for local enrollment {id}");
                    }
                    failed = true;
                }
            }
        }
    }
    let width = records
        .iter()
        .filter_map(|(_, r, _)| r["name"].as_str().map(str::len))
        .max()
        .unwrap_or(0)
        .max(12);
    if !structured {
        println!(
            "{:<width$}  {:12}  POINTS  TRANSACTION  INVENTORY             COMPACTION",
            "SERVICE", "ID"
        );
    }
    let op = Operation {
        cfg,
        work,
        action,
        file,
        console,
        width,
    };
    if !action.readonly() {
        let [record] = records.as_slice() else {
            return Err("Expected one service".into());
        };
        Service::open(&op, record)?.operate(existing)?;
        if console {
            let sid = s(&record.1["id"])?;
            evidence::escrow(cfg, sid).map_err(|e| format!("Signed locally and released the host. 1Password evidence unconfirmed ({e}). Retry with backup evidence export {sid} --vault"))?;
        }
        return Ok(());
    }
    // Only read-only work is concurrent. Each worker owns one repository lock,
    // independent SSH pins and Borg state. Render complete reports in service order.
    let reports = workstation::parallel(&records, |record| {
        let report = Service::open(&op, record)?.inspect()?;
        Ok((report.text, report.summary, !report.issues.is_empty()))
    })?;
    for ((_, req, _), result) in records.iter().zip(reports) {
        match result {
            Ok((report, summary, problem)) => {
                if structured {
                    services.push(summary);
                } else {
                    print!("{report}");
                }
                failed |= problem;
            }
            Err(_) if structured => {
                services.push(json!({"service": req["name"], "service_id": req["id"], "inventory":"unavailable or inconsistent"}));
                failed = true;
            }
            Err(_) => {
                println!(
                    "{:<width$}  {:.12}  unavailable or inconsistent. Inspect receipt and access.",
                    s(&req["name"])?,
                    s(&req["id"])?
                );
                failed = true;
            }
        }
    }
    if structured {
        missing.sort();
        println!(
            "{}",
            json!({"schema_version":1, "services": services, "missing_escrow": missing, "ok": !failed})
        );
    }
    require(!failed, "audit required. No baseline was changed")
}
