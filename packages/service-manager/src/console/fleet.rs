//! Host routing is shared by both workstation entry points. Never try a
//! second destination when a selected host fails.
mod migrate;
use super::*;
use std::{collections::BTreeMap, io::IsTerminal};

fn canonical<'a>(fleet: &'a Value, key: &str) -> Result<&'a Value> {
    list(&fleet["hosts"])?
        .iter()
        .find(|row| {
            row["host"] == key
                || row["aliases"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == key))
        })
        .ok_or_else(|| format!("Unknown host {key}. See deploy hosts.").into())
}

fn query(cfg: &Value, args: &[&str], interactive: bool) -> Result<Value> {
    let mut cmd = transport(cfg, args, !interactive, true)?;
    let out = if interactive {
        // Let SSH own the terminal for sudo. Only one foreground query runs
        // at a time, with the prompt on stderr even in JSON mode.
        let mut child = Command::new("timeout")
            .args(["--foreground", "-k", "5", "180", "tailscale"])
            .args(cmd.get_args())
            .env_clear()
            .envs(cmd.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
            .stdout(Stdio::piped())
            .spawn()?;
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let result = (|| -> Result<Vec<u8>> {
            let mut prefix = Vec::new();
            for byte in reader.by_ref().bytes().take(LIMIT) {
                prefix.push(byte?);
                if prefix == b"FLEET/1\r\n" || prefix == b"FLEET/1\n" {
                    break;
                }
                if !b"FLEET/1\r\n".starts_with(&prefix) {
                    io::stderr().write_all(&prefix)?;
                    prefix.clear();
                }
            }
            require(
                prefix == b"FLEET/1\r\n" || prefix == b"FLEET/1\n",
                "Authentication interrupted or incompatible gateway",
            )?;
            let mut body = vec![];
            reader.take((LARGE * 2) as u64).read_to_end(&mut body)?;
            Ok(body)
        })();
        if result.is_err() {
            let _ = child.kill();
        }
        require(
            child.wait()?.success(),
            "Authentication or host query failed",
        )?;
        result?
    } else {
        let (rc, bytes, err) = capture(&mut cmd, b"", LARGE * 2, 120)?;
        if rc != 0
            && bytes.is_empty()
            && io::stdin().is_terminal()
            && String::from_utf8_lossy(&err).contains("sudo:")
        {
            return Ok(Value::Null);
        }
        require(
            rc == 0,
            "Non-interactive query failed. Check host access and sudo.",
        )?;
        bytes
            .strip_prefix(b"FLEET/1\n")
            .ok_or("Unexpected host response")?
            .to_vec()
    };
    let v: Value = serde_json::from_slice(&out)?;
    fields(&v, "ok data")?;
    require(v["ok"].is_boolean(), "Malformed host result")?;
    Ok(v)
}

fn collect(profiles: &BTreeMap<String, Value>, args: &[&str]) -> BTreeMap<String, Value> {
    let mut results = BTreeMap::new();
    let mut ready = vec![];
    for (host, cfg) in profiles {
        match api::check_machine(cfg, cfg["machineId"].as_str().unwrap_or_default()) {
            Ok(()) => ready.push((host, cfg)),
            Err(e) => {
                results.insert(host.clone(), json!({"ok":false,"error":e.to_string()}));
            }
        }
    }
    for chunk in ready.chunks(4) {
        std::thread::scope(|scope| {
            let jobs: Vec<_> = chunk
                .iter()
                .map(|&(host, cfg)| (host, scope.spawn(move || query(cfg, args, false))))
                .collect();
            for (host, job) in jobs {
                let res = job
                    .join()
                    .unwrap_or_else(|_| Err("Host query worker failed".into()));
                results.insert(
                    host.clone(),
                    res.unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()})),
                );
            }
        });
    }
    for (host, v) in &mut results {
        if v.is_null() {
            eprintln!("Authenticate on {host}");
            *v = query(&profiles[host], args, true)
                .unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()}));
        }
        if v["ok"] != true && v["error"].is_null() {
            v["error"] = json!("Host reported a failing check");
        }
    }
    results
}
fn report(results: &BTreeMap<String, Value>, json_mode: bool) -> Result<()> {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"version":1,"hosts":results}))?
        );
    } else {
        let width = results.keys().map(String::len).max().unwrap_or(4).max(4);
        println!("{:<width$}  RESULT", "HOST");
        for (host, row) in results {
            if let Some(err) = row["error"].as_str() {
                println!("{host:<width$}  ERROR  {err}");
            }
            if let Some(body) = row["data"].as_str() {
                for line in body.lines() {
                    println!("{host:<width$}  {line}");
                }
            }
        }
    }
    require(
        results.values().all(|r| r["ok"] == true),
        "Incomplete fleet results. No operation was rerouted.",
    )
}

fn locate<'a>(fleet: &'a Value, service: &str, rows: &BTreeMap<String, Value>) -> Result<&'a str> {
    let pinned = fleet["placements"][service]
        .as_str()
        .ok_or("Missing placement. Select the destination with -H HOST.")?;
    let mut found = vec![];
    for (host, row) in rows {
        require(
            row["ok"] == true,
            "Cannot verify every host. Select a verified destination with -H HOST.",
        )?;
        for item in list(&row["data"])? {
            if item["name"] == service {
                found.push(host.as_str());
            }
        }
    }
    require(
        found == [pinned],
        "Duplicate, missing or stale service placement. Inspect deploy status and use -H HOST.",
    )?;
    Ok(pinned)
}

pub(super) fn route(deploying: bool, args: &[&str], base: &Path) -> Result<()> {
    let file = base.join("fleet.json");
    let default = base.join("profile.json");
    let (selector, args) = match args {
        [flag @ ("-H" | "--host" | "--profile"), v, tail @ ..] => (Some((*flag, *v)), tail),
        _ => (None, args),
    };
    require(
        !args.is_empty()
            && !args
                .iter()
                .any(|v| matches!(*v, "-H" | "--host" | "--profile")),
        "Use one selector before the command.",
    )?;
    let host_action = deploying && args.first() == Some(&"host");
    if deploying && args[0] == "migrate" {
        require(
            selector.is_none(),
            "Use --from and --to without a separate host selector.",
        )?;
        return migrate::plan(&file, &args[1..]);
    }
    if deploying && args[0] == "hosts" {
        require(selector.is_none(), "Hosts operates on the whole inventory")?;
        if args.len() > 1 && args[1] != "--json" {
            return api::fleet_command(&args[1..], &file);
        }
        require(args.len() <= 2, DEPLOY)?;
        let (fleet, _) = api::fleet_profiles(&file)?;
        if args.len() == 2 {
            println!("{}", serde_json::to_string_pretty(&fleet)?);
        } else {
            println!("{:<22}  {:<16}  PROFILE", "HOST", "ALIASES");
            for row in list(&fleet["hosts"])? {
                println!(
                    "{:<22}  {:<16}  {}",
                    s(&row["host"])?,
                    list(&row["aliases"])?
                        .iter()
                        .map(s)
                        .collect::<Result<Vec<_>>>()?
                        .join(","),
                    s(&row["profile"])?
                );
            }
        }
        return Ok(());
    }
    if let Some(("--profile", p)) = selector {
        require(
            !host_action && !matches!(args, ["init" | "check-profile", _]),
            "Conflicting profile or host selectors",
        )?;
        return selected(deploying, args, &std::path::absolute(p)?, None);
    }
    if selector.is_none()
        && !host_action
        && (!file.try_exists()? || (!deploying && matches!(args, ["init" | "check-profile", _])))
    {
        return selected(deploying, args, &default, None);
    }
    let (fleet, mut profiles) = api::fleet_profiles(&file)?;
    if deploying && args.starts_with(&["host", "recover"]) {
        require(
            selector.is_none() && matches!(args, ["host", "recover", _, "--plan"]),
            "Expected deploy host recover HOST --plan",
        )?;
        let row = canonical(&fleet, args[2])?;
        api::terminal()?;
        let head = api::reviewed_snapshot(&file, &fleet, &profiles)?;
        println!("Signed placement {head}");
        return api::recovery_plan(&profiles[s(&row["host"])?], &fleet);
    }
    for row in list(&fleet["hosts"])? {
        profiles.get_mut(s(&row["host"])?).ok_or("Unknown host")?["machineId"] =
            row["machineId"].clone();
    }
    let mut command = Vec::new();
    if deploying {
        command.push("fleet");
    }
    command.extend_from_slice(args);
    let key = if host_action {
        require(
            selector.is_none(),
            "Supply the host once, after the host action.",
        )?;
        *args.get(2).ok_or(DEPLOY)?
    } else if let Some((_, key)) = selector {
        key
    } else if crate::cli::read_only(&command) {
        validate(&command)?;
        return report(&collect(&profiles, &command), args.contains(&"--json"));
    } else {
        let service = match args {
            ["run" | "verify" | "prune" | "enroll" | "restore" | "upgrade" | "setup" | "resume"
            | "remove" | "cancel-reservation" | "audit" | "compact" | "rotate-writer"
            | "revoke-writer" | "health", n, ..]
                if !n.starts_with('-') =>
            {
                name(n)?
            }
            _ => {
                return Err(
                    "Choose a destination with -H HOST before this command. See deploy hosts."
                        .into(),
                )
            }
        };
        require(
            fleet["placements"][service].is_string(),
            "Choose -H HOST or record a service placement.",
        )?;
        locate(
            &fleet,
            service,
            &collect(&profiles, &["fleet", "status", "--json"]),
        )?
    };
    let row = canonical(&fleet, key)?;
    let cfg = profiles.remove(s(&row["host"])?).ok_or("Unknown host")?;
    let path = base.join(s(&row["profile"])?);
    if !deploying && matches!(args, ["init", ..] | ["check-profile", _]) {
        return Err("Use backup init FILE to create a separate profile.".into());
    }
    if host_action {
        command.remove(3);
        validate(&command)?;
        if args[1] == "setup" {
            api::terminal()?;
            api::select_keys(&cfg, tempfile::tempdir()?.path())?;
        }
    }
    if deploying
        || !matches!(
            args[0],
            "inventory" | "profile" | "evidence" | "maintenance" | "recover-host"
        )
    {
        api::check_machine(&cfg, s(&row["machineId"])?)?;
    }
    if host_action {
        return remote(&cfg, &command);
    }
    selected(deploying, args, &path, Some(cfg))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placement_needs_unique_live_match() {
        let fleet = json!({"placements":{"svc":"lab"},"hosts":[{"host":"lab","aliases":["home"]}]});
        assert_eq!(canonical(&fleet, "home").unwrap()["host"], "lab");
        assert!(canonical(&fleet, "wrong").is_err());
        let good = json!({"ok":true,"data":[{"name":"svc"}]});
        let mut rows = BTreeMap::from([
            ("lab".into(), good.clone()),
            ("cloud".into(), json!({"ok":true,"data":[]})),
        ]);
        assert_eq!(locate(&fleet, "svc", &rows).unwrap(), "lab");
        for bad in [good, json!({"ok":false}), json!({"ok":true,"data":null})] {
            rows.insert("cloud".into(), bad);
            assert!(locate(&fleet, "svc", &rows).is_err());
        }
        rows.remove("lab");
        assert!(locate(&fleet, "svc", &rows).is_err());
    }
}
