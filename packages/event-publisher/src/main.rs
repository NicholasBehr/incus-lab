//! Fresh host observations. Only the unprivileged pipe reader can send.
mod delivery;
mod keys;
mod observe;
mod releases;
mod scan;
use event_contract::{valid, Observation, Topic, ALL};
use operation_progress::now;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Write},
    process::Command,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn managed_endpoint(contents: &str) -> Result<String> {
    let hostname = contents.strip_suffix('\n').unwrap_or(contents);
    let (node, tailnet) = hostname
        .strip_suffix(".ts.net")
        .and_then(|s| s.split_once('.'))
        .ok_or("expected Kafka tailnet hostname")?;
    let valid_node = node == "kafka"
        || node
            .strip_prefix("kafka-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    if !valid_node
        || node.len() > 63
        || !(1..=63).contains(&tailnet.len())
        || tailnet.starts_with('-')
        || tailnet.ends_with('-')
        || !tailnet
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("invalid Kafka tailnet hostname".into());
    }
    Ok(format!("{hostname}:9092"))
}

// systemd prefixes credential directory entries. A staged probe reads the same files directly.
fn client_file(name: &str) -> Result<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(env::var("CREDENTIALS_DIRECTORY")?);
    Ok(if dir.join("client_username").is_file() {
        dir.join(format!("client_{name}"))
    } else {
        dir.join(name)
    })
}

fn scope() -> Result<Option<std::collections::BTreeMap<String, String>>> {
    let path = client_file("access")?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let modes: std::collections::BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(path)?)?;
    if modes.is_empty()
        || modes.iter().any(|(name, mode)| {
            !matches!(mode.as_str(), "r" | "w" | "rw")
                || (name != event_contract::release::TOPIC
                    && !ALL.iter().any(|t| t.name() == *name))
        })
    {
        return Err("invalid Kafka access policy".into());
    }
    Ok(Some(modes))
}

fn permitted(name: &str, operation: char) -> Result<bool> {
    Ok(scope()?.is_none_or(|m| m.get(name).is_some_and(|ops| ops.contains(operation))))
}

fn endpoint(cfg: &Value) -> Result<String> {
    if let Some(addr) = cfg["broker"].as_str() {
        return Ok(addr.to_owned());
    }
    managed_endpoint(&fs::read_to_string(client_file("hostname")?)?)
}

#[test]
fn enrollment_supplies_one_magicdns_name_without_a_port() {
    for host in ["kafka.lab.ts.net", "kafka-1.home-lab.ts.net"] {
        assert_eq!(
            managed_endpoint(&format!("{host}\n")).unwrap(),
            format!("{host}:9092")
        );
    }
    for bad in [
        "kafka.ts.net",
        "kafka-.a.ts.net",
        "kafka.-a.ts.net",
        "kafka.lab.ts.net:9092",
        "kafka.lab.ts.net,other",
        "other.lab.ts.net",
        "kafka.extra.lab.ts.net",
        "kafka.lab.ts.net\nkafka.lab.ts.net",
    ] {
        assert!(managed_endpoint(bad).is_err(), "{bad}");
    }
    assert_eq!(
        endpoint(&json!({"broker":"192.0.2.1:9092"})).unwrap(),
        "192.0.2.1:9092"
    );
}
const HELP: &str = "events  •  Incus state observations
  status [--json]     Timer, outcome and age per topic
  schema TOPIC        Export the JSON Schema for a topic
  release-publish REPOSITORY FULL_SHA RUN_ID    Signal successful main CI from GitHub
  sample TOPIC        Inspect fresh observations locally
  doctor              Check TLS, SCRAM and Kafka topic metadata
  publish             Collect and publish all topics now

Topics  health resources storage backup deployment operations inventory
Run with sudo on the host. Failed samples are discarded.";
fn unit(t: Topic) -> String {
    format!("incus-events-{}.service", t.label())
}
fn property<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    block
        .lines()
        .filter_map(|line| line.split_once('='))
        .find_map(|(k, v)| (k == key && !v.is_empty()).then_some(v))
}

fn outcome(block: &str, ttl: u64, now_us: u64) -> (&str, Option<u64>) {
    let elapsed = property(block, "ExecMainExitTimestampMonotonic")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .and_then(|v| now_us.checked_sub(v))
        .map(|v| v / 1_000_000);
    let state = match property(block, "Result") {
        _ if property(block, "ActiveState") == Some("activating") => "publishing",
        Some("success") if elapsed.is_some_and(|age| age >= ttl) => "stale",
        Some("success") if elapsed.is_none() => "unknown",
        state => state.unwrap_or("unknown"),
    };
    (state, elapsed)
}

fn status(as_json: bool) -> Result<()> {
    let out = Command::new("systemctl")
        .env("LC_ALL", "C")
        .arg("show")
        .args(ALL.map(unit))
        .args(ALL.map(|t| format!("incus-events-{}.timer", t.label())))
        .args([
            "--property=Id,ActiveState,Result,ExecMainExitTimestamp,ExecMainExitTimestampMonotonic",
        ])
        .output()?;
    if !out.status.success() {
        return Err("Cannot inspect publishing services and timers".into());
    }
    let text = String::from_utf8(out.stdout)?;
    let blocks: std::collections::HashMap<_, _> = text
        .split("\n\n")
        .filter_map(|b| Some((property(b, "Id")?, b)))
        .collect();
    let mut clock = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock points to a valid, writable timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut clock) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let now_us = clock.tv_sec as u64 * 1_000_000 + clock.tv_nsec as u64 / 1000;
    let mut rows = Vec::new();
    if !as_json {
        println!(
            "{:28} {:12} {:10} {:8} LAST FINISH (HOST)",
            "TOPIC", "RESULT", "TIMER", "AGE"
        )
    }
    for t in ALL {
        let block = blocks
            .get(unit(t).as_str())
            .ok_or("Missing publisher service")?;
        let timer = blocks
            .get(format!("incus-events-{}.timer", t.label()).as_str())
            .and_then(|b| property(b, "ActiveState"))
            .unwrap_or("unknown");
        let finish = property(block, "ExecMainExitTimestamp").unwrap_or("");
        let (state, age) = outcome(block, t.ttl(), now_us);
        if !as_json {
            let elapsed = age.map_or_else(
                || "—".to_owned(),
                |s| operation_progress::duration(s * 1000),
            );
            println!(
                "{:28} {:12} {:10} {elapsed:8} {finish}",
                t.name(),
                state,
                timer
            );
        }
        rows.push(json!({"topic":t.name(),"result":state,"finished":finish,"age_seconds":age,"timer":timer,"ttl_seconds":t.ttl()}));
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows)?)
    } else {
        println!("Age measures time since the publisher finished. Check observation timestamps for data freshness.");
    }
    Ok(())
}
#[test]
fn status_never_assumes_success_before_first_delivery() {
    let ok = "Result=success\nExecMainExitTimestampMonotonic=1000000";
    assert_eq!(outcome("Result=success", 40, 1).0, "unknown");
    assert_eq!(outcome(ok, 40, 40_000_000), ("success", Some(39)));
    assert_eq!(outcome(ok, 40, 41_000_000).0, "stale");
    assert_eq!(outcome("Result=exit-code", 40, 90_000_000).0, "exit-code");
    assert_eq!(
        outcome("ActiveState=activating\nResult=success", 40, 1).0,
        "publishing"
    );
}
fn run() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    if matches!(args.as_slice(), [] | ["--help" | "help"]) {
        println!("{HELP}");
        return Ok(());
    }
    if let ["_observe", host, ca] = args.as_slice() {
        return observe::consume(host, ca);
    }
    if args == ["_broker"] {
        let (name, ip) = releases::broker("tag:kafka-publisher")?;
        println!("{name} {ip}");
        return Ok(());
    }
    if let ["release-publish", repo, sha, id] = args.as_slice() {
        return releases::publish(repo, sha, id.parse()?);
    }
    if matches!(
        args.as_slice(),
        ["schema", "releases" | "github.releases.v1"]
    ) {
        println!(
            "{}",
            serde_json::to_string_pretty(&event_contract::release::ReleaseHint::schema())?
        );
        return Ok(());
    }
    if let ["schema", topic] = args.as_slice() {
        println!(
            "{}",
            serde_json::to_string_pretty(&Topic::parse(topic)?.schema())?
        );
        return Ok(());
    }
    let cfg: Value = serde_json::from_slice(&fs::read("/etc/incus-events.json")?)?;
    let host = cfg["host"]
        .as_str()
        .filter(|s| valid(s))
        .ok_or("invalid host")?;
    let ca = match cfg["testCAFile"].as_str() {
        Some(path) if host == "backup-guests-lab" => path,
        Some(_) => return Err("unexpected Kafka test CA".into()),
        None => "/etc/ssl/certs/ca-bundle.crt",
    };
    let awaiting_setup = || {
        cfg["requiredFiles"].as_array().is_some_and(|files| {
            files.iter().any(|v| {
                !v.as_str()
                    .and_then(|p| fs::metadata(p).ok())
                    .is_some_and(|m| m.is_file() && m.len() > 0)
            })
        })
    };
    const SETUP: &str =
        "Kafka credentials missing or inaccessible. Run deploy setup kafka on the workstation.";
    match args.as_slice() {
        ["status"] | ["status", "--json"] => {
            if args.len() == 1 && awaiting_setup() {
                println!("{SETUP}");
            }
            status(args.len() == 2)
        }
        ["sample" | "_sample", topic] => {
            let t = Topic::parse(topic)?;
            let out = io::stdout();
            let mut stdout = out.lock();
            let rows = scan::collect(t, host)?;
            for obs in &rows {
                t.validate(obs, host, now())?;
                serde_json::to_writer(&mut stdout, obs)?;
                writeln!(stdout)?;
            }
            if args[0] == "_sample" {
                // EOF alone could mean a failed sampler or a truncated pipe.
                writeln!(stdout, "END {}", rows.len())?;
            }
            Ok(())
        }
        ["_send", topic] => delivery::send(Topic::parse(topic)?, host, &endpoint(&cfg)?, ca),
        ["_release-wait"] => releases::wait(
            &endpoint(&cfg)?,
            ca,
            cfg["repository"].as_str().ok_or("missing repository")?,
        ),
        ["_doctor"] => delivery::doctor(&endpoint(&cfg)?, ca),
        ["doctor" | "publish"] => {
            if awaiting_setup() {
                return Err(SETUP.into());
            }
            let mut cmd = Command::new("systemctl");
            cmd.arg("start");
            if args[0] == "doctor" {
                cmd.arg("incus-events-doctor.service");
            } else {
                cmd.args(ALL.map(unit));
            }
            let success = cmd.status()?.success();
            if args[0] == "publish" {
                status(false)?;
            }
            if !success {
                return Err("check journalctl -u 'incus-events-*'".into());
            }
            if args[0] == "doctor" {
                println!(
                    "TLS, SCRAM authentication, metadata and leaders verified for enrolled topics."
                )
            }
            Ok(())
        }
        _ => Err(HELP.into()),
    }
}
fn main() {
    if let Err(e) = run() {
        eprintln!("events: {e}");
        std::process::exit(1)
    }
}
