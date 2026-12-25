//! Host fleet inventory and reviewed upgrades. The lifecycle worker owns mutation.
use crate::{
    cli::{version, Terminal, BIN},
    gateway::{launch, runner, DEPLOY_BIN},
    protocol::*,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use operation_progress::{emit, Event};
use std::{collections::BTreeMap, io::IsTerminal, os::unix::process::CommandExt};
use zeroize::Zeroizing;
fn incus() -> Command {
    let mut c = Command::new("incus");
    c.args(["--force-local", "--project", "prod"]);
    c
}
fn read(c: &mut Command) -> Result<Value> {
    decode(run(c, &[])?)
}
fn releases(images: &Value, repo: &str) -> Result<Vec<Value>> {
    let mut result = BTreeMap::new();
    for image in list(images)? {
        let p = &image["properties"];
        if p["user.service.repository"] != repo
            || image["cached"] != false
            || image["auto_update"] != false
            || image["expires_at"] != "0001-01-01T00:00:00Z"
            || !p.as_object().is_some_and(|o| {
                o.iter()
                    .any(|(k, v)| v == "verified" && matches(r"user\.service\.artifact-[0-9]+", k))
            })
        {
            continue;
        }
        let kind = name(s(&p["user.service.kind"])?)?;
        let v = s(&p["user.service.version"])?;
        let fp = hexid(s(&image["fingerprint"])?, 64)?;
        let revision = s(&p["user.service.revision"])?;
        valid("[0-9a-f]{40}(?:[0-9a-f]{24})?", revision)?;
        require(
            result
                .insert(
                    (kind, version(v)?),
                    json!({"kind":kind,"version":v,"image":fp,"revision":revision, "attested":p["user.service.attested"] == revision}),
                )
                .is_none(),
            "Conflicting verified releases. Inspect image history.",
        )?;
    }
    Ok(result.into_values().rev().collect())
}
fn catalog() -> Result<Vec<Value>> {
    let cfg = decode(fs::read("/etc/deploy-guest.json")?)?;
    releases(
        &read(incus().args(["image", "list", "--format=json"]))?,
        s(&cfg["repository"])?,
    )
}
fn live() -> Result<Value> {
    read(incus().args(["list", "--format=json"]))
}
fn enrich(row: &mut Value, instances: &Value, images: &[Value]) -> Result<()> {
    let props = list(instances)?
        .iter()
        .find(|i| i["name"] == row["name"])
        .map(|i| &i["config"])
        .unwrap_or(&Value::Null);
    let kind = &props["user.service.kind"];
    let root = &props["volatile.base_image"];
    let target = images.iter().find(|i| i["kind"] == *kind);
    let installed = images
        .iter()
        .find(|i| i["kind"] == *kind && i["image"] == *root);
    let current = installed
        .map(|i| &i["version"])
        .unwrap_or(&row["version"])
        .clone();
    let newer = match (target, current.as_str(), root.as_str()) {
        (Some(t), Some(v), Some(fp)) if t["image"] != fp && !fp.is_empty() => {
            version(s(&t["version"])?)? > version(v)?
        }
        _ => false,
    };
    row["current"] = current;
    row["instance_uuid"] = props["volatile.uuid"].clone();
    row["kind"] = kind.clone();
    row["root"] = root.clone();
    row["available"] = json!(target.map(|t| &t["version"]));
    row["upgrade"] = json!(target.filter(|_| newer).map(|i| &i["image"]));
    if row["automatic"] == "enabled" && newer {
        row["automatic"] = json!(automatic_status(row, images)?);
    }
    let reason = match row["automatic"].as_str() {
        Some("blocked") if row["instance"] != "Running" => Some("Service stopped. Review its state before scheduling an upgrade."),
        Some("blocked") if row["phase"] != "protected" => Some("Fresh protection required. Check backup doctor."),
        Some("blocked") => Some("Signed enrollment required. Check backup status --details."),
        Some("unattested") => Some("Offline readiness attestation missing. Check deploy images and deploy sync."),
        Some("approval") => Some("Outside the automatic version policy. Review deploy upgrade NAME --plan."),
        Some("candidate") => Some("Eligible for review after the next successful scheduled backup."),
        Some("paused") => Some("Host and guest automation paused. Review deploy host pending before deploy host resume."),
        Some("held") => Some("Host activation holds the lifecycle lock. Check deploy host pending."),
        _ => None,
    };
    row["automatic_reason"] = json!(reason.map(|text| text.replace("NAME", cell(row, "name"))));
    Ok(())
}
// A candidate still needs the full route and live contract checks under the lifecycle guard.
fn automatic_status(row: &Value, images: &[Value]) -> Result<&'static str> {
    if row["instance"] != "Running" || row["phase"] != "protected" || row["signed"] != true {
        return Ok("blocked");
    }
    let prefix = match row["upgrade_policy"].as_str() {
        Some("patch") => 2,
        Some("minor") => 1,
        Some("all") => 0,
        _ => return Ok("manual"),
    };
    let current = version(s(&row["current"])?)?;
    for image in images.iter().filter(|i| i["kind"] == row["kind"]) {
        let next = version(s(&image["version"])?)?;
        if current < next && current[..prefix] == next[..prefix] {
            return Ok(if image["attested"] == true {
                "candidate"
            } else {
                "unattested"
            });
        }
    }
    Ok("approval")
}

fn inventory(selected: &[&str], images: &[Value]) -> Result<Vec<Value>> {
    let data = read(
        Command::new(DEPLOY_BIN)
            .args(["status", "prod"])
            .args(selected)
            .arg("--json"),
    )?;
    let mut rows = list(&data["services"])?.to_vec();
    require(selected.is_empty() || rows.len() == 1, "Unknown deployment")?;
    let instances = live()?;
    for r in &mut rows {
        enrich(r, &instances, images)?
    }
    Ok(rows)
}
fn next(row: &Value) -> &'static str {
    match row["phase"].as_str().unwrap_or_default() {
        "blocked" if row["host_operation"]["phase"].is_string() => "wait",
        "protected" if row["instance"] != "Running" || row["available"].is_null() => "inspect",
        "protected" if !row["upgrade"].is_null() => "upgrade",
        "protected" if row["current"].is_null() => "inspect",
        "protected" | "retired" => "-",
        "escrow" if row["instance"].as_str().is_some_and(|v| !v.is_empty()) => "backup enroll",
        "enroll" => "backup enroll",
        "escrow" | "provision" | "capture" => "resume",
        "restore" => "backup restore",
        _ => "inspect",
    }
}
fn cell<'a>(row: &'a Value, key: &str) -> &'a str {
    match row[key].as_str() {
        Some(v) => v,
        None if key == "current" && row.get("version").is_some_and(Value::is_null) => "legacy",
        None => "-",
    }
}
// Observe the last scheduled import independently of guest health. Keep
// status available when systemd is down or the host deliberately has no timer.
fn sync_state(output: &str) -> &'static str {
    let fields: BTreeMap<_, _> = output.lines().filter_map(|s| s.split_once('=')).collect();
    match (
        fields.get("LoadState").copied(),
        fields.get("ActiveState").copied(),
        fields.get("Result").copied(),
    ) {
        (Some("not-found"), _, _) => "unconfigured",
        (Some("loaded"), Some("activating" | "active"), _) => "running",
        (Some("loaded"), Some("failed"), _) | (Some("error" | "bad-setting"), _, _) => "failed",
        (Some("loaded"), Some("inactive"), Some("success")) => "idle",
        (Some("loaded"), Some("inactive"), Some(_)) => "failed",
        _ => "unknown",
    }
}
fn image_sync() -> &'static str {
    let result = capture(
        Command::new("systemctl").args([
            "show",
            "guest-image-sync.service",
            "-p",
            "LoadState",
            "-p",
            "ActiveState",
            "-p",
            "Result",
        ]),
        b"",
        4096,
        3,
    );
    match result {
        Ok((0, out, _)) => sync_state(&String::from_utf8_lossy(&out)),
        _ => "unknown",
    }
}

// GitHub discovery is informational. Only locally verified images enter review.
fn upstream(catalog: &Value, row: &mut Value, time: i64) {
    let seen = catalog["observed_at"]
        .as_i64()
        .filter(|t| *t > 0 && *t <= time);
    let stale = seen.is_none_or(|t| time - t >= 25 * 3600);
    let entry = &catalog["guests"][row["kind"].as_str().unwrap_or("")];
    let release = entry["version"].as_str().filter(|v| version(v).is_ok());
    row["github"] = json!(release.filter(|_| !stale));
    row["github_observed_at"] = json!(seen);
    row["github_stale"] = json!(stale);
    row["github_run_id"] = json!(entry["run_id"].as_u64());
}
fn table(rows: &[Value], cols: &[&str]) {
    let mut data = vec![cols.iter().map(|k| k.to_uppercase()).collect::<Vec<_>>()];
    for r in rows {
        data.push(cols.iter().map(|&k| cell(r, k).to_owned()).collect())
    }
    let widths: Vec<_> = (0..cols.len())
        .map(|i| data.iter().map(|r| r[i].chars().count()).max().unwrap())
        .collect();
    for r in data {
        println!(
            "{}",
            r.iter()
                .zip(&widths)
                .map(|(v, &w)| format!("{v:w$}"))
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
        )
    }
}
fn review(values: &[&str]) -> Result<Vec<Value>> {
    let images = catalog()?;
    let mut plans = vec![];
    let selected = if values[0] == "--all" {
        &[][..]
    } else {
        &values[..1]
    };
    let mut blocked = 0;
    let mut unchanged = 0;
    for row in inventory(selected, &images)? {
        match review_service(&row, &images, values.get(1).copied()) {
            Ok(Some(plan)) => plans.push(plan),
            Ok(None) => unchanged += 1,
            Err(error) => {
                println!("{}   BLOCKED   {error}", cell(&row, "name"));
                blocked += 1;
            }
        }
    }
    println!(
        "{} eligible · {unchanged} unchanged or retired · {blocked} blocked",
        plans.len()
    );
    require(
        blocked == 0,
        "No upgrades started. Resolve blockers or plan an eligible service by name.",
    )?;
    Ok(plans)
}

fn review_service(row: &Value, images: &[Value], requested: Option<&str>) -> Result<Option<Value>> {
    let service = name(s(&row["name"])?)?;
    let fp = if let Some(v) = requested {
        require(
            !row["current"].is_null(),
            "Installed release unknown. Inspect deploy status --details before migration.",
        )?;
        require(
            version(v)? > version(s(&row["current"])?)?,
            "Choose a newer release. Use backup restore to go back with matching data.",
        )?;
        &images
            .iter()
            .find(|i| i["kind"] == row["kind"] && i["version"] == v)
            .ok_or("Release unavailable. Check deploy images and import the verified release.")?
            ["image"]
    } else {
        &row["upgrade"]
    };
    if fp.is_null() {
        require(
            row["phase"] == "retired"
                || (!row["root"].is_null()
                    && !row["current"].is_null()
                    && !row["available"].is_null()),
            "No comparable release. Inspect deploy images and deploy status --details.",
        )?;
        return Ok(None);
    }
    require(
        row["phase"] == "protected" && row["instance"] == "Running",
        &format!("{service} is not running and protected. Inspect deploy status."),
    )?;
    let (code, out, err) = capture(
        Command::new(DEPLOY_BIN).args(["upgrade-path", "prod", service, hexid(s(fp)?, 64)?]),
        b"",
        LARGE,
        120,
    )?;
    if code != 0 {
        let message = String::from_utf8_lossy(&err);
        let reason = message
            .lines()
            .find_map(|line| line.strip_prefix("deploy-guest: "))
            .unwrap_or("Upgrade preflight failed. Inspect deploy status --details.");
        return Err(reason
            .chars()
            .filter(|c| !c.is_control())
            .take(400)
            .collect::<String>()
            .into());
    }
    let response = decode(out)?;
    let reviewed = &response["review"];
    let plan = &reviewed["route"];
    let steps = list(&plan["steps"])?;
    require(
        reviewed["service"] == service
            && plan["from"] == row["root"]
            && steps.last().is_some_and(|i| i["image"] == *fp),
        "Release changed. Review again.",
    )?;
    print!("{service}  {}", s(&row["current"])?);
    for step in steps {
        print!(" → {}", s(&step["version"])?)
    }
    println!();
    let mode = match row["rotation_verification"].as_str() {
        Some("incremental candidate") => {
            "incremental candidate, full readback if prior evidence fails validation"
        }
        _ => "full readback",
    };
    println!("  Volume checks   {mode}");
    println!("  Root images     full verification before and after rebuild");
    println!(
        "  Downtime        two brief captures plus an offline rebuild, health check and normal boot per step."
    );
    println!("  Recovery        backup restore {service} --list   (paired root and data)");
    print!("{}", s(&response["summary"])?);
    for pair in steps.windows(2) {
        let step = &pair[1];
        println!(
            "Then {}   root {:.12}   revision {:.12}",
            s(&step["version"])?,
            s(&step["image"])?,
            s(&step["revision"])?
        );
        for field in [
            "schema",
            "cpu",
            "memory",
            "root_size",
            "volumes",
            "profile",
            "nesting",
            "intel_render",
        ] {
            let a = &pair[0]["spec"][field];
            let b = &step["spec"][field];
            if a != b {
                println!("  {field}   {a} → {b}")
            }
        }
    }
    Ok(Some(reviewed.clone()))
}
fn apply(plans: &[Value], mut invoke: impl FnMut(&Value) -> Result<i32>) -> Result<i32> {
    require(!plans.is_empty(), "Empty deployment review")?;
    for reviewed in plans {
        emit(name(s(&reviewed["service"])?)?, Event::Queued);
    }
    for reviewed in plans {
        let service = name(s(&reviewed["service"])?)?;
        emit(service, Event::Phase("Upgrading".into()));
        let result = invoke(reviewed);
        emit(
            service,
            if matches!(result, Ok(0)) {
                Event::Completed
            } else {
                Event::Failed
            },
        );
        let code = result?;
        if code != 0 {
            println!("Stopped at {service}. Inspect deploy status {service} before continuing.");
            return Ok(code);
        }
    }
    Ok(0)
}
pub fn batch(path: &Path) -> Result<i32> {
    let plans = decode(fs::read(path.join("review"))?)?;
    apply(list(&plans)?, |review| {
        let mut child = Command::new(DEPLOY_BIN)
            .arg("--apply-upgrade")
            .stdin(Stdio::piped())
            .spawn()?;
        let sent = child.stdin.take().unwrap().write_all(&encode(review));
        let status = child.wait()?;
        sent?;
        Ok(status.code().unwrap_or(1))
    })
}
fn health(n: &str) -> Result<()> {
    require(
        Command::new(DEPLOY_BIN)
            .args(["health", "prod", n])
            .status()?
            .success(),
        "Check service health first",
    )
}
pub fn host(args: &[&str], remote: bool) -> Result<()> {
    let mut action = args[0];
    let tail = &args[1..];
    let flag = tail
        .last()
        .copied()
        .filter(|v| v.starts_with("--") && *v != "--all");
    let values = &tail[..tail.len() - usize::from(flag.is_some())];
    match action {
        "images" | "status" => {
            let images = catalog()?;
            let (rows, cols) = if action == "images" {
                (
                    images
                        .into_iter()
                        .filter(|i| values.is_empty() || i["kind"] == values[0])
                        .collect::<Vec<_>>(),
                    &["kind", "version", "image"][..],
                )
            } else {
                let sync = image_sync();
                if flag != Some("--json") {
                    match sync {
                        "failed" => println!("Image sync failed. Releases may be stale. Inspect journalctl -u guest-image-sync.service on the host."),
                        "running" => println!("Image sync running. New releases may still be downloading."),
                        "unknown" => println!("Image sync status unavailable."),
                        _ => {}
                    }
                }
                let mut rows = inventory(values, &images)?;
                let upstream_catalog = fs::read("/var/lib/incus-backup/releases.json")
                    .ok()
                    .and_then(|bytes| decode(bytes).ok())
                    .unwrap_or(Value::Null);
                let time = now();
                if flag == Some("--details") {
                    if let Some(sha) = upstream_catalog["host_revision"].as_str().filter(|sha| {
                        matches("[0-9a-f]{40}(?:[0-9a-f]{24})?", sha)
                            && upstream_catalog["observed_at"]
                                .as_i64()
                                .is_some_and(|seen| seen <= time && seen > time - 25 * 3600)
                    }) {
                        println!("Last published host manifest {}   Check deploy host upgrade --plan for eligibility.",&sha[..12]);
                    }
                }
                for r in &mut rows {
                    upstream(&upstream_catalog, r, time);
                    r["image_sync"] = json!(sync);
                    r["action"] = json!(next(r))
                }
                (
                    rows,
                    &[
                        "name",
                        "current",
                        "available",
                        "github",
                        "instance",
                        "protection",
                        "upgrade_policy",
                        "automatic",
                        "action",
                    ][..],
                )
            };
            if flag == Some("--json") {
                println!("{}", serde_json::to_string_pretty(&rows)?);
                return Ok(());
            }
            if let Some(op) = rows.iter().find_map(|r| r["host_operation"].as_object()) {
                println!("Host {} {} holds the lifecycle lock. Protection shows local freshness only. See deploy host pending.", s(&op["phase"])?,s(&op["id"])?);
            }
            table(&rows, cols);
            if flag == Some("--details") {
                for row in &rows {
                    if row["github_stale"] == true {
                        println!(
                            "  {}   GitHub catalog missing or stale. Run deploy sync.",
                            cell(row, "name")
                        );
                    } else if let Some(v) = row["github"].as_str() {
                        println!(
                            "  {}   GitHub {v}   run {}   observed {} min ago",
                            cell(row, "name"),
                            row["github_run_id"],
                            (now() - row["github_observed_at"].as_i64().unwrap_or_default()) / 60
                        );
                    }
                    if let Some(reason) = row["automatic_reason"].as_str() {
                        let name = cell(row, "name");
                        println!("  {name}   {reason}");
                    }
                }
            }
            if flag != Some("--details") {
                return Ok(());
            }
        }
        "upgrade" => {
            let plans = review(values)?;
            if plans.is_empty() {
                println!("No newer release available.");
                return Ok(());
            }
            if flag == Some("--plan") {
                return Ok(());
            }
            require(io::stdin().is_terminal(), "Interactive approval required")?;
            approve(&format!(
                "Back up and upgrade {} service(s) sequentially with downtime?",
                plans.len()
            ))?;
            return launch(&[&["fleet"][..], args].concat(), Some(Value::Array(plans)));
        }
        "remove" if flag.is_none() || values.len() == 2 => {
            require(
                remote && values.len() == 2,
                "Start removal on the workstation.",
            )?;
            let row = &inventory(&values[..1], &catalog()?)?[0];
            require(
                row["service_id"] == values[1]
                    && row["signed"] == true
                    && row["phase"] == "protected",
                "Current service does not match signed enrollment",
            )?;
            return Err(Command::new(DEPLOY_BIN)
                .args(["remove", "prod", values[0]])
                .args(flag)
                .exec()
                .into());
        }
        "resume" => require(
            inventory(values, &catalog()?)?[0]["phase"] != "escrow",
            "Use deploy resume on your trusted workstation for escrow.",
        )?,
        "setup" if values.get(1) == Some(&"kafka") => {
            require(remote, "Use the pinned workstation")?;
            return kafka::observer_setup(values[0]);
        }
        "setup" if values == ["kafka", "publisher"] => {
            require(remote, "Use the pinned workstation")?;
            return enroll_kafka(false);
        }
        "setup" => return setup(values[0], values.get(1).copied()),
        "bootstrap" => {
            require(remote, "Start bootstrap on the trusted workstation")?;
            require(
                destination(values[0])?.0 == "immich",
                "Bootstrap supports Immich only",
            )?;
            health(values[0])?;
            return Err(runner()
                .args(["with-lock", "--", BIN, "_bootstrap", values[0]])
                .exec()
                .into());
        }
        "cancel-reservation" => action = "cancel",
        "sync" | "import" | "health" | "remove" => {}
        _ => return Err("Invalid deployment operation".into()),
    }
    io::stdout().flush()?;
    Err(Command::new(DEPLOY_BIN)
        .args([action, "prod"])
        .args(tail)
        .exec()
        .into())
}

fn destination(n: &str) -> Result<(String, String, String)> {
    let instances = live()?;
    let i = list(&instances)?
        .iter()
        .find(|i| i["name"] == n)
        .ok_or("Missing instance")?;
    let c = &i["config"];
    require(
        i["status"] == "Running" && i["ephemeral"] == false && c["user.service.project"] == "prod",
        "Expected a running production service",
    )?;
    let uid = s(&c["volatile.uuid"])?;
    valid("[0-9a-f-]{36}", uid)?;
    Ok((
        name(s(&c["user.service.kind"])?)?.into(),
        uid.into(),
        hexid(s(&c["volatile.base_image"])?, 64)?.into(),
    ))
}
fn guest(n: &str, cmd: &str) -> Command {
    let mut c = incus();
    c.args([
        "exec",
        n,
        "--",
        &format!("/run/current-system/sw/bin/{cmd}"),
    ]);
    c
}
fn keys(n: &str, key: Option<&str>) -> Result<Vec<String>> {
    let mut keys = text(run(guest(n, "enroll-service").arg("list"), &[])?)?
        .lines()
        .map(|k| name(k).map(str::to_owned))
        .collect::<Result<Vec<_>>>()?;
    if let Some(k) = key {
        require(
            keys.iter().any(|v| v == k),
            "Credential not declared by guest",
        )?;
        return Ok(vec![k.into()]);
    }
    keys.sort_by_key(|k| k != "tailscale");
    Ok(keys)
}
fn yes(question: &str) -> Result<bool> {
    Ok(matches!(
        prompt(&format!("{question} [y/N] "))?
            .to_lowercase()
            .as_str(),
        "y" | "yes"
    ))
}
pub(crate) mod kafka;

fn enroll_kafka(local: bool) -> Result<()> {
    kafka::enroll(false, local)?;
    if local {
        require(
            Command::new(DEPLOY_BIN)
                .args(["resume", "prod", "kafka"])
                .status()?
                .success(),
            "Verify Kafka health and run deploy resume kafka before starting the publisher",
        )?;
    }
    for action in ["doctor", "publish"] {
        require(
            Command::new("events").arg(action).status()?.success(),
            "Check the Kafka Tailscale grant and run events doctor and events publish on the host",
        )?;
    }
    require(
        Command::new("systemctl")
            .args(["restart", "incus-events.target"])
            .status()?
            .success(),
        "Could not start host publisher",
    )?;
    if local {
        println!("Kafka enrolled, recovery point verified and host publishing enabled.");
    } else {
        println!("Host publishing enabled.");
    }
    Ok(())
}

fn setup(n: &str, key: Option<&str>) -> Result<()> {
    let (kind, uid, fp) = destination(n)?;
    println!("Setup   {n}   {kind}   {fp}");
    require(
        io::stdin().is_terminal(),
        "Setup requires an interactive terminal",
    )?;
    let broker = n == "kafka" && kind == "kafka";
    let scram = broker && key == Some("scram");
    let key = if scram { Some("tailscale") } else { key };
    health(n)?;
    if key.is_some() {
        keys(n, key)?;
    }
    require(
        runner()
            .args(["with-lock", "--", BIN, "_setup", n, &uid, &fp])
            .args(key)
            .status()?
            .success(),
        "Inspect guest setup and the lifecycle marker before retrying",
    )?;
    if !guest(n, "enroll-service").arg("status").status()?.success() {
        std::process::exit(3)
    }
    if scram {
        return enroll_kafka(true);
    }
    if broker {
        return Err(
            "Finish publisher enrollment with deploy setup kafka on your updated workstation."
                .into(),
        );
    }
    if yes("Check health and capture enrolled state now? Running guests briefly stop.")? {
        return Err(Command::new(DEPLOY_BIN)
            .args(["resume", "prod", n])
            .exec()
            .into());
    }
    println!("Finish with deploy resume {n} to capture enrolled state.");
    Ok(())
}
pub fn configure(n: &str, uid: &str, fp: &str, key: Option<&str>) -> Result<()> {
    let (kind, current, image) = destination(n)?;
    require(current == uid && image == fp, "Guest changed before setup")?;
    let keys = keys(n, key)?;
    let admin = match kind.as_str() {
        "nextcloud" => Some("nextcloud-occ"),
        "paperless" => Some("paperless-manage"),
        "home-assistant" => Some("enroll-zigbee2mqtt-admin"),
        _ => None,
    };
    if let Some(tool) = admin.filter(|_| key.is_none()) {
        if yes(&format!("Run {tool} for a new administrator?"))? {
            let mut cmd = guest(n, tool);
            if kind == "nextcloud" {
                cmd.args([
                    "user:add",
                    "--group=admin",
                    name(&prompt("New administrator username > ")?)?,
                ]);
            }
            if kind == "paperless" {
                cmd.arg("createsuperuser");
            }
            require(cmd.status()?.success(), "Administrator setup failed")?;
        }
    }
    for k in keys {
        if guest(n, "enroll-service")
            .args(["status", &k])
            .status()?
            .success()
        {
            continue;
        }
        if k=="tailscale"&&kind=="immich"&&!yes("First administrator already verified? Otherwise run deploy setup NAME --admin before enabling access.")?{return Ok(())}
        if yes(&format!("Enroll {k} on {n}?"))? {
            require(
                guest(n, "enroll-service")
                    .args(["enroll", &k])
                    .status()?
                    .success(),
                "Credential enrollment failed",
            )?;
            if k == "tailscale" {
                require(
                    guest(n, "systemctl")
                        .args([
                            "restart",
                            "service-tailscale-activate",
                            "service-tailscale-serve",
                        ])
                        .status()?
                        .success()
                        && guest(n, "tailscale")
                            .args(["serve", "status"])
                            .status()?
                            .success(),
                    "Inspect Tailscale Serve",
                )?
            }
        }
    }
    Ok(())
}
pub fn receive_admin(n: &str) -> Result<()> {
    let dest = destination(n)?;
    require(dest.0 == "immich", "Bootstrap supports Immich only")?;
    let identity = Zeroizing::new(run(&mut Command::new("age-keygen"), &[])?);
    let recipient = text(run(Command::new("age-keygen").arg("-y"), &identity)?)?;
    let packet = {
        let _quiet = Terminal::enter(false)?;
        println!("BACKUP/1 immich {n} {}", recipient.trim());
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().lock().take(4096).read_line(&mut line)?;
        require(line.ends_with('\n'), "Invalid credential packet")?;
        STANDARD.decode(line.trim())?
    };
    let mut file = tempfile::NamedTempFile::new_in("/run")?;
    file.write_all(&packet)?;
    let payload = Zeroizing::new(run(
        Command::new("age").args(["-d", "-i", "-"]).arg(file.path()),
        &identity,
    )?);
    require(destination(n)? == dest, "Guest changed before delivery")?;
    let (code, response, _) = capture(
        guest(n, "curl").args([
            "-fsS",
            "--json",
            "@-",
            "http://127.0.0.1:2283/api/auth/admin-sign-up",
        ]),
        &payload,
        LIMIT,
        20,
    )?;
    require(
        code == 0 && decode(response)?["isAdmin"] == true,
        "Immich administrator was not confirmed",
    )?;
    println!("Administrator confirmed. Continue with deploy setup {n}.");
    Ok(())
}
#[cfg(test)]
mod tests {
    #[test]
    fn discovery_cannot_authorize_upgrade() {
        let mut row = json!({"kind":"nextcloud","available":"2.0.0"});
        let cat = json!({"observed_at":100,"guests":{"nextcloud":{"version":"3.0.0","run_id":7}}});
        upstream(&cat, &mut row, 101);
        assert_eq!(row["github"], "3.0.0");
        assert_eq!(row["available"], "2.0.0");
        assert!(row["upgrade"].is_null());
        for time in [99, 90100] {
            upstream(&cat, &mut row, time);
            assert!(row["github"].is_null());
            assert_eq!(row["github_stale"], true);
        }
    }

    use super::*;
    #[test]
    fn scheduled_sync_state_keeps_running_distinct_from_success() {
        let state = |phase, result| {
            sync_state(&format!(
                "LoadState=loaded\nActiveState={phase}\nResult={result}"
            ))
        };
        assert_eq!(state("activating", "success"), "running");
        assert_eq!(state("failed", "exit-code"), "failed");
        assert_eq!(state("inactive", "success"), "idle");
        assert_eq!(state("inactive", "signal"), "failed");
        assert_eq!(sync_state("LoadState=not-found"), "unconfigured");
        assert_eq!(sync_state(""), "unknown");
    }

    #[test]
    fn only_known_unversioned_roots_are_legacy() {
        let mut row = json!({"name":"app","version":null});
        enrich(&mut row, &json!([]), &[]).unwrap();
        assert_eq!(cell(&row, "current"), "legacy");
        assert!(row["current"].is_null() && row["upgrade"].is_null());
        assert_eq!(cell(&row, "available"), "-");
        assert_eq!(cell(&json!({"name":"app"}), "current"), "-");
    }
    #[test]
    fn provenance_and_partial_inventory() {
        let image = |v: &str, ch: &str| json!({"properties":{"user.service.kind":"app","user.service.repository":"lab/app","user.service.artifact-12":"verified","user.service.version":v,"user.service.revision":"b".repeat(40)},"fingerprint":ch.repeat(64),"cached":false,"auto_update":false,"expires_at":"0001-01-01T00:00:00Z"});
        let older = image("1.9.1", "a");
        let newer = image("1.10.0", "b");
        let mut cached = image("3.0.0", "c");
        cached["cached"] = json!(true);
        let mut foreign = image("4.0.0", "d");
        foreign["properties"]["user.service.repository"] = json!("other");
        let rows = releases(
            &json!([older,newer,cached,foreign,{"properties":null}]),
            "lab/app",
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["version"], "1.10.0");
        assert!(releases(&json!([older, older]), "lab/app").is_err());
        let mut row = json!({"name":"app","phase":"blocked","version":"1.0.1"});
        enrich(&mut row, &json!([{"name":"app","config":null}]), &rows).unwrap();
        assert!(row["upgrade"].is_null());
        assert_eq!(next(&row), "inspect");
        let missing = json!({"name":"old","phase":"protected","instance":"Running","version":null});
        assert_eq!(next(&missing), "inspect");
        assert!(review_service(&missing, &rows, None).is_err());
        assert!(review_service(&missing, &rows, Some("1.10.0")).is_err());
        let current = json!({"name":"new","phase":"protected","instance":"Running","root":"b".repeat(64),"current":"1.10.0","available":"1.10.0"});
        assert!(review_service(&current, &rows, None).unwrap().is_none());
        assert!(review_service(&current, &rows, Some("1.9.1")).is_err());
    }
    #[test]
    fn active_host_transaction_holds_operations_without_masking_capture_freshness() {
        let mut row = json!({"phase":"blocked","protection":"current","host_operation":{"phase":"trial"},"upgrade":"new"});
        assert_eq!(next(&row), "wait");
        row["host_operation"] = Value::Null;
        assert_eq!(next(&row), "inspect");
    }
    #[test]
    fn scheduled_status_distinguishes_manual_major_from_minor_candidate() {
        let mut row = json!({"phase":"protected","instance":"Running","signed":true,"kind":"app","current":"1.2.1","upgrade_policy":"minor"});
        let images = [
            json!({"kind":"app","version":"2.0.0","attested":true}),
            json!({"kind":"app","version":"1.3.0","attested":true}),
            json!({"kind":"app","version":"1.2.2","attested":false}),
        ];
        assert_eq!(automatic_status(&row, &images[..1]).unwrap(), "approval");
        assert_eq!(automatic_status(&row, &images).unwrap(), "candidate");
        row["upgrade_policy"] = json!("patch");
        assert_eq!(automatic_status(&row, &images).unwrap(), "unattested");
        row["signed"] = json!(false);
        assert_eq!(automatic_status(&row, &images).unwrap(), "blocked");
    }

    #[test]
    fn batch_stops_at_failed_step() {
        let plans = json!([{"service":"a"},{"service":"b"},{"service":"c"}]);
        let mut count = 0;
        let code = apply(list(&plans).unwrap(), |review| {
            assert_eq!(&plans[count], review);
            count += 1;
            Ok(if count == 2 { 3 } else { 0 })
        })
        .unwrap();
        assert_eq!((count, code), (2, 3));
    }
}
