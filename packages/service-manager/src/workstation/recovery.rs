//! Enumerate only authenticated escrow records, then approve a specific image
//! and archive pair. Independent repositories use isolated Borg caches.
mod plan;
use super::*;
pub use plan::recovery_plan;
use std::cmp::Reverse;

type Catalog = BTreeMap<String, String>;
type Record = (String, Value, Value);

fn point_prefix(req: &Value) -> Result<String> {
    Ok(format!(
        "{}--prod--{}--backup-guests-",
        s(&req["trust"]["host"])?,
        s(&req["name"])?
    ))
}
fn timestamp(suffix: &str) -> Result<u64> {
    let (ns, pid) = suffix.split_once('-').ok_or("invalid recovery point")?;
    require(
        !ns.is_empty()
            && ns.len() <= 20
            && !pid.is_empty()
            && ns.bytes().chain(pid.bytes()).all(|c| c.is_ascii_digit()),
        "invalid recovery point",
    )?;
    Ok(ns.parse()?)
}
pub(super) fn point_timestamp(req: &Value, archive: &str) -> Result<u64> {
    timestamp(
        archive
            .strip_prefix(&point_prefix(req)?)
            .ok_or("wrong recovery point service")?,
    )
}
pub fn point_time(archive: &str) -> Result<String> {
    let (_, tail) = archive
        .rsplit_once("--backup-guests-")
        .ok_or("invalid recovery point")?;
    maintenance::stamp((timestamp(tail)? / 1_000_000_000) as i64)
}

pub fn inspect_point(
    client: &Borg<'_>,
    req: &Value,
    data: &Value,
    catalog: &Catalog,
    archive: &str,
) -> Result<(String, String)> {
    let target = url(req)?;
    inspect_pair(req, data, catalog, archive, |point, file| {
        decode(client.call(
            &["extract", "--stdout", &format!("{target}::{point}"), file],
            b"",
        )?)
    })
}

fn inspect_pair(
    req: &Value,
    data: &Value,
    catalog: &Catalog,
    archive: &str,
    mut read: impl FnMut(&str, &str) -> Result<Value>,
) -> Result<(String, String)> {
    point_timestamp(req, archive)?;
    require(catalog.contains_key(archive), "selected archive absent")?;
    let manifest = read(archive, "manifest.json")?;
    let meta = &manifest["recovery_metadata"];
    let image = hexid(s(&meta["root_image"])?, 64)?;
    let revision = s(&meta["configuration_revision"])?;
    valid("[a-f0-9]{40}|[a-f0-9]{64}", revision)?;
    let binding = json!({"service_id":req["id"],"repository_id":data["repository"],"revision":revision,"image":image});
    let root = format!("incus-image--sha256-{image}");
    let prefix = format!(
        "{}--prod--{}--",
        s(&req["trust"]["host"])?,
        s(&req["name"])?
    );
    require(
        manifest["host"] == req["trust"]["host"]
            && manifest["project"] == "prod"
            && manifest["instance"] == req["name"]
            && archive.strip_prefix(&prefix) == Some(s(&manifest["recovery_point"])?)
            && manifest["binding"] == binding
            && meta["image_archive"] == root
            && catalog.contains_key(&root),
        "unpaired or mismatched recovery point",
    )?;
    let record = read(&root, "image.json")?;
    let props = &record["properties"];
    require(
        record["fingerprint"] == image
            && s(&record["instance_type"])? == s(&manifest["instance_type"])?
            && props["user.service.kind"] == data["kind"]
            && props["user.service.repository"] == data["source"]
            && props["user.service.revision"] == revision,
        "wrong immutable image provenance",
    )?;
    Ok((revision.to_owned(), image.to_owned()))
}

fn archive_bytes(client: &Borg<'_>, req: &Value, archive: &str, ident: &str) -> Result<u64> {
    let info = decode(client.call(
        &["info", "--json", &format!("{}::{archive}", url(req)?)],
        b"",
    )?)?;
    let [row] = list(&info["archives"])? else {
        return Err("expected exactly one archive".into());
    };
    require(
        row["id"] == ident && row["name"] == archive,
        "Archive changed during selection.",
    )?;
    row["stats"]["original_size"]
        .as_u64()
        .ok_or_else(|| "invalid archive size".into())
}

fn original_size(client: &Borg<'_>, req: &Value, archive: &str, ident: &str) -> Result<String> {
    let mut size = archive_bytes(client, req, archive, ident)? as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] {
        if size < 1024. || unit == "PiB" {
            return Ok(format!("{size:.1} {unit}"));
        }
        size /= 1024.;
    }
    unreachable!()
}

fn selection(answer: &str, names: &[&str], multiple: bool) -> Option<Vec<usize>> {
    let indexes = answer
        .split(',')
        .map(|item| row_number(item.trim(), names.len()))
        .collect::<Option<Vec<_>>>()?;
    let distinct = indexes.iter().map(|&i| names[i]).collect::<BTreeSet<_>>();
    ((multiple || indexes.len() == 1) && distinct.len() == indexes.len()).then_some(indexes)
}
fn choose_rows(names: &[&str], multiple: bool) -> Result<Vec<usize>> {
    require(
        !names.is_empty(),
        if multiple {
            "No recovery points available."
        } else {
            "No services available."
        },
    )?;
    let label = if multiple {
        "Select rows, one per service (e.g. 1,3)"
    } else {
        "Select a service number"
    };
    loop {
        let answer = prompt(&format!("{label} or Enter to cancel > "))?;
        require(!answer.is_empty(), "Cancelled.")?;
        if let Some(rows) = selection(&answer, names, multiple) {
            return Ok(rows);
        }
        println!("Choose a listed number for each distinct service. Leave blank to cancel.");
    }
}
pub(super) fn maintenance_service(cfg: &Value) -> Result<String> {
    let records = vault_records(cfg, None)?;
    let mut rows = records
        .iter()
        .map(|(_, req, _)| Ok((s(&req["name"])?, s(&req["id"])?, basename(req)?)))
        .collect::<Result<Vec<_>>>()?;
    rows.sort();
    for (index, (name, _, repo)) in rows.iter().enumerate() {
        println!("{:3}  {name:<25}  {repo}", index + 1);
    }
    let chosen = choose_rows(&rows.iter().map(|r| r.0).collect::<Vec<_>>(), false)?;
    Ok(rows[chosen[0]].1.to_owned())
}

// Keep secrets in the per-repository records. Rows borrow them and share the
// immutable catalog instead of cloning it and the key for every backup.
struct Repository<'a> {
    item: &'a str,
    req: &'a Value,
    data: &'a Value,
    name: &'a str,
    sid: &'a str,
    id: &'a str,
    base: PathBuf,
    transport: &'a [String],
    password: &'a str,
    catalog: Catalog,
}
impl<'a> Repository<'a> {
    fn open(
        record: &'a Record,
        work: &Path,
        transport: &'a [String],
        remote: &impl Fn(&str) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let (item, req, data) = record;
        let id = s(&data["repository"])?;
        let path = format!("borg/{}", basename(req)?);
        require(
            storage_config(remote, &path)? == id,
            "repository ID changed",
        )?;
        let base = work.join(id);
        let password = s(&data["password"])?;
        let client = Borg {
            base: &base,
            transport,
            password,
        };
        let target = url(req)?;
        let (_, catalog) = client.inventory(&target, Some(id))?;
        let export = text(client.call(&["key", "export", &target, "-"], b"")?)?;
        require(
            export
                .split_whitespace()
                .eq(s(&data["key"])?.split_whitespace()),
            "escrow key mismatch",
        )?;
        Ok(Self {
            item,
            req,
            data,
            name: s(&req["name"])?,
            sid: s(&req["id"])?,
            id,
            base,
            transport,
            password,
            catalog,
        })
    }
    fn client(&self) -> Borg<'_> {
        Borg {
            base: &self.base,
            transport: self.transport,
            password: self.password,
        }
    }
    fn inspect_manifest(&self, archive: &str) -> Result<(String, String, Value)> {
        let client = self.client();
        let target = url(self.req)?;
        let mut manifest = Value::Null;
        let (revision, image) = inspect_pair(
            self.req,
            self.data,
            &self.catalog,
            archive,
            |point, file| {
                let value = decode(client.call(
                    &["extract", "--stdout", &format!("{target}::{point}"), file],
                    b"",
                )?)?;
                if file == "manifest.json" {
                    manifest = value.clone();
                }
                Ok(value)
            },
        )?;
        Ok((revision, image, manifest))
    }
    fn check_inventory(&self) -> Result<()> {
        let (_, current) = self.client().inventory(&url(self.req)?, Some(self.id))?;
        require(
            current == self.catalog,
            "Catalog changed during inspection. Retry.",
        )
    }
    fn points(&self, archive: Option<&str>) -> Result<Vec<Point<'_>>> {
        let prefix = point_prefix(self.req)?;
        let mut points = vec![];
        for (key, ident) in &self.catalog {
            if let Some(suffix) = key.strip_prefix(&prefix) {
                if archive.is_some_and(|a| a != key) {
                    continue;
                }
                // Borg inventory includes interrupted .checkpoint archives.
                let Ok(ns) = timestamp(suffix) else { continue };
                points.push(Point {
                    repo: self,
                    archive: key,
                    ident,
                    ns,
                    date: point_time(key)?,
                });
            }
        }
        require(
            archive.is_none() || !points.is_empty(),
            "selected archive absent",
        )?;
        Ok(points)
    }
}
struct Point<'a> {
    repo: &'a Repository<'a>,
    archive: &'a str,
    ident: &'a str,
    ns: u64,
    date: String,
}
struct Approved<'a> {
    point: &'a Point<'a>,
    revision: String,
    image: String,
    size: String,
}
impl Point<'_> {
    fn inspect(&self) -> Result<Approved<'_>> {
        let client = self.repo.client();
        let (revision, image) = inspect_point(
            &client,
            self.repo.req,
            self.repo.data,
            &self.repo.catalog,
            self.archive,
        )?;
        let size = original_size(&client, self.repo.req, self.archive, self.ident)?;
        Ok(Approved {
            point: self,
            revision,
            image,
            size,
        })
    }
}

/// Read the pair independently from escrow. Never send repository credentials
/// or an extracted manifest (which can contain device paths) to another host.
pub fn migration_snapshot(cfg: &Value, service: &Value) -> Result<Value> {
    let work = tempfile::tempdir()?;
    select_keys(cfg, work.path())?;
    let sid = hexid(s(&service["service_id"])?, 32)?;
    let records = vault_records(cfg, Some(sid))?;
    let [record] = records.as_slice() else {
        return Err("Ambiguous migration escrow".into());
    };
    let trust = &cfg["trust"];
    let transport = transport(trust, work.path())?;
    let storage = s(&trust["storage"])?;
    let remote = |cmd: &str| storage_command(&transport, storage, cmd);
    let path = format!("borg/{}", basename(&record.1)?);
    let before = transaction(&remote, &path)?;
    let repo = Repository::open(record, work.path(), &transport, &remote)?;
    let archive = s(&service["archive"])?;
    require(
        repo.name == service["name"]
            && repo.sid == sid
            && repo.data["kind"] == service["kind"]
            && service["repository"] == format!("borg/{}", basename(repo.req)?),
        "Source service or repository differs from its escrow",
    )?;
    let client = repo.client();
    let (revision, image, manifest) = repo.inspect_manifest(archive)?;
    require(
        service["root"] == image && service["revision"] == revision,
        "Recovery point differs from running release",
    )?;
    let image_key = format!("incus-image--sha256-{image}");
    let bytes = archive_bytes(&client, repo.req, archive, &repo.catalog[archive])?;
    repo.check_inventory()?;
    require(
        before >= 0 && transaction(&remote, &path)? == before,
        "Missing or changing transaction log",
    )?;
    let (evidence, revoked) =
        maintenance::recovery_evidence(cfg, sid, repo.item, repo.id, before, &repo.catalog)?;
    require(
        !revoked,
        "Signed evidence records a revoked service. Inspect backup inventory.",
    )?;
    Ok(
        json!({"evidence": evidence, "repository_id":repo.id, "archive_id":repo.catalog[archive], "image_id":repo.catalog[&image_key],
        "bytes":bytes,"volumes":manifest["volumes"],"type":manifest["instance_type"],
        "external":manifest["recovery_metadata"]["external_dependencies"]}),
    )
}

pub fn recover(
    cfg: &Value,
    work: &Path,
    selected: Option<&str>,
    archive: Option<&str>,
    interactive: bool,
    rotating: bool,
    console: bool,
) -> Result<()> {
    let records = vault_records(cfg, selected)?;
    let trust = &cfg["trust"];
    let transport = transport(trust, work)?;
    let storage = s(&trust["storage"])?;
    let remote = |cmd: &str| storage_command(&transport, storage, cmd);
    let results = parallel(&records, |record| {
        Repository::open(record, work, &transport, &remote)
    })?;
    let mut rows = vec![];
    let mut failed = false;
    for ((_, req, _), result) in records.iter().zip(&results) {
        let points = match result {
            Ok(repo) => repo.points(archive),
            Err(err) => Err(err.to_string().into()),
        };
        match points {
            Err(err) if archive.is_some() => return Err(err),
            Err(_) => {
                eprintln!(
                    "{} unavailable or inconsistent. Check escrow and repository access.",
                    basename(req)?
                );
                failed = true;
            }
            Ok(points) if points.is_empty() => println!("{}  No completed points", basename(req)?),
            Ok(points) => rows.extend(points),
        }
    }
    rows.sort_by_key(|r| (r.repo.name, r.repo.sid, Reverse(r.ns)));
    let width = rows
        .iter()
        .map(|r| r.repo.name.len())
        .max()
        .unwrap_or_default()
        .max(12);
    let host = s(&trust["host"])?;
    let mut chosen = rows.iter().collect::<Vec<_>>();
    if rotating {
        require(
            selected.is_some() && !rows.is_empty() && !failed,
            "no complete point for this writer",
        )?;
        chosen.truncate(1);
    } else if archive.is_none() {
        println!("Recovery inventory for {host}   •   metadata only");
        println!(
            "  #  {:<width$}  {:19}  REPOSITORY",
            "SERVICE", "POINT (UTC)"
        );
        for (index, row) in rows.iter().enumerate() {
            let repo = row.repo;
            println!(
                "{:3}  {:<width$}  {}  {}",
                index + 1,
                repo.name,
                row.date,
                basename(repo.req)?
            );
            if !interactive {
                println!("     {}  {}\n     {}", repo.sid, repo.id, row.archive);
            }
        }
        if !interactive {
            return require(
                !failed,
                "partial catalog. Select an available full service ID to proceed",
            );
        }
        if failed {
            println!("Partial inventory. Only accessible repositories can be selected.");
        }
        let names = rows.iter().map(|r| r.repo.name).collect::<Vec<_>>();
        chosen = choose_rows(&names, true)?
            .iter()
            .map(|&index| &rows[index])
            .collect();
    }
    require(!chosen.is_empty(), "No selected recovery point.")?;
    let address = s(&cfg["hostAddress"])?;
    println!(
        "{}   {address}   Logical host   {host}",
        if rotating {
            "Writer rotation"
        } else {
            "Replacement"
        }
    );
    println!(
        "{:<width$}  {:19}  ORIGINAL SIZE   ROOT IMAGE",
        "SERVICE", "POINT (UTC)"
    );
    let checked = parallel(&chosen, |row| row.inspect())?
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    for row in &checked {
        println!(
            "{:<width$}  {}  {:>13}   {}",
            row.point.repo.name,
            row.point.date,
            row.size,
            &row.image[..12]
        );
    }
    if rotating {
        println!("Check the active host and repository. This replaces only the restricted writer.");
        approve(if console {
            "Start writer rotation and exclude other host writes?"
        } else {
            "Previous writer removed and new restricted entry installed?"
        })?;
    } else {
        println!(
            "{}",
            if console {
                "After import, review the restore plan and confirm each restore separately."
            } else {
                "This imports credentials only. Restoring volumes requires a separate host action."
            }
        );
        println!(
            "Verify the replacement independently, fence the lost host and revoke its writers."
        );
        if !console {
            println!("If the host wizards are not already waiting, start them in separate host terminals:");
            for row in &checked {
                let repo = row.point.repo;
                println!(
                    "  sudo backup-guests recover-host {} {} {}",
                    repo.name, repo.sid, repo.id
                );
            }
        }
        approve(&format!(
            "Old host fenced and writers revoked? Authorize credential import on {address}?"
        ))?;
    }
    if !rotating && cfg.get("machineId").is_some() {
        for row in &checked {
            let sid = row.point.repo.sid;
            let receipt = home()?
                .join(".local/state/backup-admin")
                .join(host)
                .join(sid)
                .join("receipt.json");
            require(receipt.is_file(), &format!("Import prior signed evidence before fleet recovery. Run backup -H {host} evidence import {sid} --vault"))?;
        }
    }
    for row in checked {
        row.import(cfg, work, rotating, console)?;
    }
    if failed {
        println!("Selected imports completed. Other repositories were unavailable.");
    }
    Ok(())
}

impl Approved<'_> {
    fn import(&self, cfg: &Value, work: &Path, rotating: bool, managed: bool) -> Result<()> {
        let repo = self.point.repo;
        let service = repo.name;
        let sid = repo.sid;
        let archive = self.point.archive;
        println!(
            "Importing {service} on {} from borg/{}",
            s(&cfg["hostAddress"])?,
            basename(repo.req)?
        );
        let (state, _guard) = locked_state(repo.req)?;
        if managed {
            let args = if rotating {
                vec!["rotate-writer", service]
            } else {
                vec!["recover-host", service, sid, repo.id]
            };
            console::run(cfg, work, service, &args, Some(sid), |ui, r, w| {
                self.attach(r, w, cfg, work, &state, rotating, Some(ui))
            })?;
        } else {
            connect(cfg, service, |r, w| {
                self.attach(r, w, cfg, work, &state, rotating, None)
            })?;
        }
        if rotating {
            println!("Writer tested. Check host activation and sign a fresh audit before pruning.");
        } else if managed {
            let args = ["restore", service, archive, sid];
            console::remote(cfg, &["restore", service, archive, sid, "--plan"])?;
            if yes(&format!("Proceed to interactive restore of {service}?"))? {
                console::remote(cfg, &args)?;
            } else {
                println!(
                    "Credentials imported. Resume with backup {}",
                    args.join(" ")
                );
            }
        } else {
            println!("Check host import, then run sudo backup-guests restore prod {service} {archive} --service-id {sid} --plan");
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn attach(
        &self,
        reader: &mut impl BufRead,
        writer: &mut impl Write,
        cfg: &Value,
        work: &Path,
        state: &Path,
        rotating: bool,
        console: Option<&mut console::Console>,
    ) -> Result<()> {
        let repo = self.point.repo;
        let trust = &cfg["trust"];
        let storage = s(&trust["storage"])?;
        let remote = |cmd: &str| storage_command(repo.transport, storage, cmd);
        let path = format!("borg/{}", basename(repo.req)?);
        let mut hello = receive(reader)?;
        let managed = console.is_some();
        if let Some(ui) = console {
            ui.challenge(&hello)?;
        }
        let code = digest(encode(&hello));
        let rotation = hello
            .as_object_mut()
            .ok_or("invalid handshake")?
            .remove("rotation")
            .unwrap_or(json!(false));
        require(rotation == rotating, "wrong writer operation")?;
        fields(
            &hello,
            "id name trust existing writer operation challenge expires recipient source",
        )?;
        require(
            hello["id"] == repo.sid
                && hello["name"] == repo.name
                && hello["trust"] == *trust
                && hello["existing"] == repo.id
                && hello["source"] == repo.data["source"]
                && hello["writer"] != cfg["storageKey"],
            "wrong replacement host request",
        )?;
        let recipient = s(&hello["recipient"])?.to_owned();
        valid("age1pq1[a-z0-9]{1952}", &recipient)?;
        let mut request = hello;
        request
            .as_object_mut()
            .ok_or("invalid handshake")?
            .remove("recipient");
        request["v"] = json!(1);
        request["revision"] = json!(self.revision);
        request["image"] = json!(self.image);
        request["kind"] = repo.data["kind"].clone();
        validate_request(&request, trust, repo.name)?;
        fresh(&request)?;
        let previous = state.join("receipt.json");
        let prior = if previous.is_file() {
            let envelope = decode(fs::read(&previous)?)?;
            let old = receipt(&envelope, trust, repo.name)?;
            require(
                old["request"]["id"] == repo.sid
                    && old["repository"] == repo.id
                    && old["item"] == repo.item,
                "Local receipt conflicts with escrow.",
            )?;
            require(
                old["request"]["writer"] != request["writer"],
                "replacement must use a fresh writer",
            )?;
            maintenance::revoked(
                &remote("cat .ssh/authorized_keys")?,
                s(&old["request"]["writer"])?,
            )?;
            println!("Previous writer absent from the Storage Box authorization file.");
            Some((digest(encode(&old["request"]["writer"])), envelope))
        } else {
            require(
                !rotating && cfg.get("machineId").is_none(),
                "rotation and fleet recovery require the current enrollment receipt",
            )?;
            println!(
                "No local receipt. Verify old writer revocation independently before continuing."
            );
            None
        };
        if managed {
            if !rotating {
                maintenance::update(cfg, &request, work, None, Some(s(&request["writer"])?))?;
            }
        } else {
            writer_instructions(&remote, &request)?;
            require(
                prompt("Enter the one-time recovery code shown on the host > ")? == code[..16],
                "host verification failed",
            )?;
        }
        check_access(&remote, &request, work)?;
        require(
            storage_config(&remote, &path)? == repo.id,
            "Repository changed during approval.",
        )?;
        let client = repo.client();
        let target = url(repo.req)?;
        let (_, current) = client.inventory(&target, Some(repo.id))?;
        let root = format!("incus-image--sha256-{}", self.image);
        let archive = self.point.archive;
        let intact = |current: &Catalog| {
            [archive, &root].iter().all(|key| {
                repo.catalog
                    .get(*key)
                    .is_some_and(|id| current.get(*key) == Some(id))
            })
        };
        require(
            intact(&current),
            "Recovery point or image changed during approval.",
        )?;
        let before = transaction(&remote, &path)?;
        fresh(&request)?;
        let encrypted = text(run(
            Command::new("age").args(["-a", "-r", &recipient]),
            repo.password.as_bytes(),
        )?)?;
        let approval = json!({"request":request,"recipient":recipient,"ciphertext":encrypted,"point":archive,"point_id":self.point.ident});
        let signing = work.join("signingKey.pub");
        send(
            writer,
            &signed(
                if rotating {
                    "writer-rotation"
                } else {
                    "bootstrap"
                },
                &approval,
                &signing,
            )?,
        )?;
        let result = receive(reader)?;
        fields(&result, "probe")?;
        let after = transaction(&remote, &path)?;
        let (_, current) = client.inventory(&target, Some(repo.id))?;
        let probe = probe(&request)?;
        require(
            after > before
                && current.get(&probe).map(String::as_str)
                    == Some(hexid(s(&result["probe"])?, 64)?)
                && intact(&current)
                && client.call(
                    &[
                        "extract",
                        "--stdout",
                        &format!("{target}::{probe}"),
                        "probe",
                    ],
                    b"",
                )? == payload(&request)?,
            "writer transaction or selected point not verified",
        )?;
        check_access(&remote, &request, work)?;
        fresh(&request)?;
        let body = json!({
            "request":request,
            "repository":repo.id,
            "archive":result["probe"],
            "before":before,
            "after":after,
            "item":repo.item,
            "recipient":recipient,
            "issued":now()
        });
        let envelope = signed("receipt", &body, &signing)?;
        save(
            &state.join(format!("replacement-{}.json", s(&request["operation"])?)),
            &envelope,
        )?;
        send(writer, &envelope)?;
        require(
            receive(reader)? == json!({"verified":repo.id}),
            "missing host confirmation",
        )?;
        // A replacement changes the writer just like a rotation. The next
        // audit needs the signed predecessor to preserve the evidence chain.
        if let Some((writer_hash, prior)) = prior {
            save(&state.join(format!("prior-{writer_hash}.json")), &prior)?;
        }
        save(&previous, &envelope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_and_image_must_match_escrow_and_each_other() -> Result<()> {
        let req = json!({"trust":{"host":"lab"},"name":"app","id":"1".repeat(32)});
        let data = json!({"repository":"2".repeat(64),"kind":"service","source":"owner/project"});
        let image = "a".repeat(64);
        let revision = "b".repeat(40);
        let archive = "lab--prod--app--backup-guests-123-4";
        let root = format!("incus-image--sha256-{image}");
        let mut catalog = Catalog::from([
            (archive.to_owned(), "3".repeat(64)),
            (root.clone(), "4".repeat(64)),
        ]);
        let manifest = json!({
            "host":"lab","project":"prod","instance":"app","instance_type":"container",
            "recovery_point":"backup-guests-123-4",
            "recovery_metadata":{"root_image":image,"configuration_revision":revision,"image_archive":root},
            "binding":{"service_id":req["id"],"repository_id":data["repository"],"revision":revision,"image":image}
        });
        let record = json!({
            "fingerprint":image,"instance_type":"container",
            "properties":{"user.service.kind":"service","user.service.repository":"owner/project","user.service.revision":revision}
        });
        let check = |m: &Value, i: &Value, c: &Catalog| {
            inspect_pair(&req, &data, c, archive, |point, file| match (point, file) {
                (p, "manifest.json") if p == archive => Ok(m.clone()),
                (p, "image.json") if p == root => Ok(i.clone()),
                _ => Err("unexpected archive read".into()),
            })
        };
        assert_eq!(check(&manifest, &record, &catalog)?, (revision, image));
        for path in [
            "/project",
            "/instance",
            "/binding/service_id",
            "/binding/repository_id",
            "/binding/revision",
            "/binding/image",
            "/recovery_point",
        ] {
            let mut changed = manifest.clone();
            *changed.pointer_mut(path).unwrap() = json!("other");
            assert!(check(&changed, &record, &catalog).is_err(), "{path}");
        }
        for path in [
            "/instance_type",
            "/fingerprint",
            "/properties/user.service.repository",
            "/properties/user.service.revision",
            "/properties/user.service.kind",
        ] {
            let mut changed = record.clone();
            *changed.pointer_mut(path).unwrap() = json!("other");
            assert!(check(&manifest, &changed, &catalog).is_err(), "{path}");
        }
        catalog.remove(&root);
        assert!(check(&manifest, &record, &catalog).is_err());
        Ok(())
    }
    #[test]
    fn rows_are_distinct_by_service() {
        let names = ["app", "app", "database"];
        assert_eq!(selection("1, 3", &names, true), Some(vec![0, 2]));
        for answer in ["1,2", "1,1", "0", "01", "4", "1,", "-1", "1.0"] {
            assert!(selection(answer, &names, true).is_none());
        }
        assert!(selection("1,3", &names, false).is_none());
    }
    #[test]
    fn archive_names_are_scoped_and_times_are_utc() -> Result<()> {
        let req = json!({"trust":{"host":"lab"},"name":"my-app"});
        let point = "lab--prod--my-app--backup-guests-1000000001-42";
        assert_eq!(point_timestamp(&req, point)?, 1_000_000_001);
        assert_eq!(point_time(point)?, "1970-01-01 00:00:01");
        assert!(point_timestamp(&req, &point.replace("my-app", "other")).is_err());
        for tail in [
            "1-1.checkpoint",
            "1-1-2",
            "+1-3",
            "0-",
            "1--1",
            "99999999999999999999-1",
        ] {
            assert!(timestamp(tail).is_err());
        }
        Ok(())
    }
    #[test]
    fn parallel_failures_preserve_input_order() -> Result<()> {
        let rows = (0..10).collect::<Vec<_>>();
        let out = parallel(&rows, |n| {
            require(*n != 3, "unavailable")?;
            Ok(*n)
        })?;
        assert_eq!(out.len(), rows.len());
        for (i, r) in out.into_iter().enumerate() {
            if i == 3 {
                assert!(r.is_err())
            } else {
                assert_eq!(r?, i)
            }
        }
        Ok(())
    }
}
