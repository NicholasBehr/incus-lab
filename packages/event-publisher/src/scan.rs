use super::*;
use std::{io::Read, process::Stdio, thread};
fn health(v: &Value) -> bool {
    matches!(
        v.as_str(),
        Some("healthy" | "unhealthy" | "unknown" | "degraded")
    )
}
fn sanitize(raw: &[u8]) -> Option<Value> {
    let report: Value = serde_json::from_slice(raw).ok()?;
    let checks = report["checks"].as_object()?;
    if !health(&report["status"])
        || checks.is_empty()
        || checks.len() > 32
        || !checks.iter().all(|(k, v)| valid(k) && health(v))
    {
        return None;
    }
    Some(json!({"status":report["status"],"checks":checks}))
}
// Bound untrusted guest output and never pass through command diagnostics.
fn probe(name: Option<&str>, argv: &[&str], seconds: &str) -> Option<(i32, Vec<u8>)> {
    let mut cmd = Command::new("timeout");
    cmd.args(["-k", "2", seconds]);
    if let Some(n) = name {
        cmd.args(["incus", "exec", n, "--project", "prod", "--"]);
    }
    let mut child = cmd
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let result = child.stdout.take()?.take(16385).read_to_end(&mut bytes);
    let code = child.wait().ok()?.code()?;
    (result.ok()? <= 16384).then_some((code, bytes))
}
fn guest(name: &str) -> Option<Value> {
    let (code, bytes) = probe(
        Some(name),
        &["/run/current-system/sw/bin/guest-health", "--json"],
        "20",
    )?;
    let v = sanitize(&bytes)?;
    (code == 0 || (code == 1 && v["status"] != "healthy")).then_some(v)
}
fn dns_name(raw: &[u8]) -> Option<String> {
    let status: Value = serde_json::from_slice(raw).ok()?;
    let dns = status["Self"]["DNSName"].as_str()?.trim_end_matches('.');
    (dns.contains('.')
        && dns.len() <= 253
        && dns.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }))
    .then(|| dns.to_ascii_lowercase())
}
fn tailscale(name: Option<&str>) -> Option<String> {
    let (code, bytes) = probe(
        name,
        &[
            "/run/current-system/sw/bin/tailscale",
            "status",
            "--json",
            "--peers=false",
        ],
        "3",
    )?;
    if code != 0 {
        return None;
    }
    dns_name(&bytes)
}
fn guest_dns(g: &Value) -> Option<String> {
    if g["status"] != "Running" {
        return None;
    }
    tailscale(Some(g["name"].as_str()?))
}
fn command(args: &[&str]) -> Result<std::process::Output> {
    Ok(Command::new("timeout")
        .args(["-k", "2", "15"])
        .args(args)
        .output()?)
}
fn report(args: &[&str]) -> Result<Value> {
    let out = command(args)?;
    // Backup status returns a useful structured report even when protection is overdue.
    if !out.status.success() && args[0] != "backup-guests" {
        return Err(format!("{} failed", args[0]).into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn pick(v: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|&f| {
                v.get(f)
                    .filter(|v| !v.is_object() && !v.is_array())
                    .map(|v| (f.to_string(), v.clone()))
            })
            .collect(),
    )
}
fn network(net: &Value) -> Value {
    let mut rx = 0u64;
    let mut tx = 0u64;
    for (name, nic) in net.as_object().into_iter().flatten() {
        if name != "lo" {
            rx += nic["counters"]["bytes_received"].as_u64().unwrap_or(0);
            tx += nic["counters"]["bytes_sent"].as_u64().unwrap_or(0);
        }
    }
    json!({"rx_bytes":rx,"tx_bytes":tx})
}
fn host_resources() -> Result<Value> {
    let mem = fs::read_to_string("/proc/meminfo")?;
    let bytes = |field: &str| {
        mem.lines()
            .find_map(|l| {
                l.strip_prefix(field)?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .map(|k| k * 1024)
    };
    let cpu = fs::read_to_string("/proc/stat")?
        .lines()
        .next()
        .ok_or("no CPU stats")?
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse::<u64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let (mut rx, mut tx) = (0u64, 0u64);
    for line in fs::read_to_string("/proc/net/dev")?.lines() {
        if let Some((device, fields)) = line.split_once(':') {
            if device.trim() == "lo" {
                continue;
            }
            let mut counters = fields.split_whitespace();
            rx += counters.next().ok_or("missing rx")?.parse::<u64>()?;
            tx += counters.nth(7).ok_or("missing tx")?.parse::<u64>()?;
        }
    }
    Ok(
        json!({"memory_bytes":bytes("MemTotal:"),"available_bytes":bytes("MemAvailable:"),"cpu_ticks":cpu.iter().sum::<u64>(),"idle_ticks":cpu.get(3),"rx_bytes":rx,"tx_bytes":tx}),
    )
}
fn jobs(cli: &str) -> Result<Value> {
    let report = report(&[cli, "jobs", "--json"])?;
    let rows = report["jobs"].as_array().ok_or("bad job report")?;
    let mut latest = None;
    let mut active = Vec::new();
    for row in rows {
        let mut job = pick(row, &["id", "started_ms", "finished_ms", "state"]);
        let cmd = row["command"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches("fleet ")
            .split_whitespace()
            .next()
            .unwrap_or_default();
        job["operation"] = json!(match cmd {
            "upgrade" | "run" | "verify" | "dispatch" | "pre-upgrade" | "post-upgrade"
            | "prune" | "compare" => cmd,
            _ => "other",
        });
        job["services"] = Value::Object(
            row["services"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(n, _)| valid(n))
                .map(|(n, v)| {
                    (
                        n.clone(),
                        pick(
                            v,
                            &[
                                "phase",
                                "uploaded",
                                "downloaded",
                                "processed",
                                "remote_read",
                                "remote_reused",
                            ],
                        ),
                    )
                })
                .collect(),
        );
        if row["finished_ms"] == 0 {
            active.push(job)
        } else if latest.is_none() {
            latest = Some(job)
        }
    }
    Ok(json!({"active":active,"latest":latest}))
}
fn guest_rows(list: &Value) -> Result<Vec<&Value>> {
    let mut rows = vec![];
    for g in list.as_array().ok_or("invalid inventory")? {
        if g["ephemeral"] == true || !g["config"]["user.service.restore-retained"].is_null() {
            continue;
        }
        if g["ephemeral"] != false
            || !g["name"].as_str().is_some_and(valid)
            || !g["config"]["volatile.uuid"].as_str().is_some_and(valid)
        {
            return Err("incomplete instance identity".into());
        }
        rows.push(g)
    }
    Ok(rows)
}
fn guest_data(t: Topic, g: &Value, report: &Value) -> Value {
    let cfg = &g["config"];
    let name = g["name"].as_str().unwrap();
    let mut data = match t {
        Topic::Health => {
            if g["status"] == "Running" {
                guest(name).unwrap_or(json!({"status":"unknown"}))
            } else {
                json!({"status":"unhealthy"})
            }
        }
        Topic::Resources => {
            let state = &g["state"];
            let disks: serde_json::Map<_, _> = state["disk"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(n, _)| matches!(n.as_str(), "root" | "persist" | "persist-data" | "data"))
                .map(|(n, d)| (n.clone(), pick(d, &["usage", "total"])))
                .collect();
            json!({"cpu_ns":state["cpu"]["usage"],"memory_bytes":state["memory"]["usage"],"memory_limit_bytes":state["memory"]["total"],"network":network(&state["network"]),"disks":disks})
        }
        Topic::Deployment | Topic::Backup => {
            let entry = report
                .as_array()
                .and_then(|rows| rows.iter().find(|r| r["name"] == name));
            let mut data = entry
                .map(|r| {
                    if t == Topic::Backup {
                        pick(
                            r,
                            &[
                                "service_id",
                                "healthy",
                                "phase",
                                "protection",
                                "last_capture",
                                "verification",
                                "repository_check",
                                "next_dispatch",
                                "next_window",
                                "pending_since",
                                "pending_phase",
                                "capacity",
                                "signed",
                                "local_exclusive_bytes",
                                "reason_code",
                            ],
                        )
                    } else {
                        pick(
                            r,
                            &[
                                "current",
                                "available",
                                "github",
                                "github_observed_at",
                                "github_stale",
                                "image_sync",
                                "action",
                                "upgrade_policy",
                                "automatic",
                            ],
                        )
                    }
                })
                .unwrap_or(json!({"status":"unknown"}));
            if t == Topic::Backup {
                // Only expose the check time. Repository and catalog IDs stay local.
                if let Some(time) = entry.and_then(|e| e["repository_check"]["time"].as_u64()) {
                    data["repository_check"] = json!(time);
                }
            }
            if t == Topic::Deployment {
                data["image"] = cfg["volatile.base_image"].clone();
                data["revision"] = cfg["user.service.revision"].clone();
                data["kind"] = cfg["user.service.kind"].clone();
            }
            data
        }
        _ => unreachable!(),
    };
    data["instance_id"] = cfg["volatile.uuid"].clone();
    data["name"] = json!(name);
    data["instance"] = g["status"].clone();
    data
}
pub fn collect(t: Topic, host: &str) -> Result<Vec<Observation>> {
    let mut rows = vec![];

    let mut add = |subject: String, data: Value| {
        rows.push(Observation {
            schema: 1,
            source: host.to_owned(),

            subject,
            observed_at_ms: now(),
            valid_for_seconds: t.ttl(),
            data,
        })
    };
    if t == Topic::Operations {
        let (backup, deploy) = thread::scope(|s| {
            let b = s.spawn(|| jobs("backup"));
            let d = jobs("deploy");
            (b.join().unwrap(), d)
        });
        let blocked =
            std::path::Path::new("/var/lib/incus-backup/journals/.lifecycle").try_exists()?;
        add(
            "host".into(),
            json!({"backup":backup.unwrap_or(json!({"status":"unknown"})),"deploy":deploy.unwrap_or(json!({"status":"unknown"})),"lifecycle_marker":blocked}),
        );
    } else if t == Topic::Storage {
        let out = command(&[
            "zpool",
            "list",
            "-Hp",
            "-o",
            "name,health,size,alloc,free,frag",
        ])?;
        if !out.status.success() {
            return Err("ZFS inventory unavailable".into());
        }
        for line in std::str::from_utf8(&out.stdout)?.lines() {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            let [name, health, total, used, free, frag] = fields[..] else {
                return Err("invalid ZFS row".into());
            };
            add(
                format!("pool/{name}"),
                json!({"health":health,"size_bytes":total.parse::<u64>()?,"allocated_bytes":used.parse::<u64>()?,"free_bytes":free.parse::<u64>()?,"fragmentation_percent":frag.parse::<u64>().ok()}),
            );
        }
    } else {
        let list = report(&["incus", "list", "--project", "prod", "--format", "json"]);
        if t == Topic::Health {
            let system = command(&["systemctl", "is-system-running"])?;
            add(
                "host".into(),
                json!({"system":std::str::from_utf8(&system.stdout)?.trim(),"incus_available":list.is_ok(),"status":if system.status.success()&&list.is_ok(){"healthy"}else{"degraded"}}),
            );
            if list.is_err() {
                return Ok(rows);
            }
        }
        let list = list?;
        let guests = guest_rows(&list)?;
        let report = match t {
            Topic::Inventory => {
                let mut members = Vec::new();
                for group in guests.chunks(4) {
                    thread::scope(|scope| {
                        let names = group
                            .iter()
                            .map(|g| scope.spawn(|| guest_dns(g)))
                            .collect::<Vec<_>>();
                        for (g, dns) in group.iter().zip(names) {
                            members.push(json!({"name":g["name"],"id":g["config"]["volatile.uuid"],"tailscale_dns":dns.join().unwrap(),"kind":g["config"]["user.service.kind"],"type":g["type"],"state":g["status"]}));
                        }
                    });
                }
                add(
                    "host".into(),
                    json!({"tailscale_dns":tailscale(None),"instances":members}),
                );
                return Ok(rows);
            }
            Topic::Resources => {
                add("host".into(), host_resources()?);
                Value::Null
            }
            Topic::Backup => {
                let mut r = report(&["backup-guests", "status", "--json"]).unwrap_or(Value::Null);
                add(
                    "host".into(),
                    json!({"available":r["services"].is_array(),"healthy":r["healthy"],"orphaned_captures":r["orphaned_captures"],"scheduling":r["scheduling"]}),
                );
                r.get_mut("services").map(Value::take).unwrap_or_default()
            }
            Topic::Deployment => {
                let r = report(&["deploy", "status", "--json"]).unwrap_or_default();
                add(
                    "host".into(),
                    json!({"available":r.is_array(),"instances":guests.len()}),
                );
                r
            }
            _ => Value::Null,
        };
        for group in guests.chunks(4) {
            thread::scope(|s| {
                let workers = group
                    .iter()
                    .map(|g| s.spawn(|| guest_data(t, g, &report)))
                    .collect::<Vec<_>>();
                for (g, w) in group.iter().zip(workers) {
                    add(
                        format!("guest/{}", g["name"].as_str().unwrap()),
                        w.join().unwrap(),
                    )
                }
            });
        }
    }
    Ok(rows)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dns_is_self_only() {
        assert_eq!(dns_name(br#"{"Self":{"DNSName":"app-1.lab.ts.net."},"Peer":{"DNSName":"other.lab.ts.net."}}"#).as_deref(),Some("app-1.lab.ts.net"));
        assert!(dns_name(br#"{"Self":{"DNSName":"bad/name.ts.net"}}"#).is_none());
        assert!(dns_name(br#"{"Peer":{"DNSName":"other.lab.ts.net"}}"#).is_none());
    }
    #[test]
    fn health_redacts_output() {
        assert!(sanitize(br#"{"status":"healthy","checks":{"db":"secret"}}"#).is_none());
        let r = sanitize(br#"{"status":"healthy","checks":{"db":"healthy"},"output":"private"}"#)
            .unwrap();
        assert!(r.get("output").is_none());
    }
    #[test]
    fn backup_only_allows_summary() {
        let g = json!({"name":"app","config":{"volatile.uuid":"uuid"},"ephemeral":false});
        let list =
            json!([g,{"ephemeral":true},{"config":{"user.service.restore-retained":"archive"}}]);
        assert_eq!(guest_rows(&list).unwrap().len(), 1);
        let r = guest_data(
            Topic::Backup,
            &g,
            &json!([{"name":"app","healthy":false,"phase":"blocked","reason":"private","repository":"private"}]),
        );
        assert_eq!(r["phase"], "blocked");
        assert!(!r.to_string().contains("private"));
        assert_eq!(
            guest_data(Topic::Backup, &g, &Value::Null)["status"],
            "unknown"
        );
    }
}
