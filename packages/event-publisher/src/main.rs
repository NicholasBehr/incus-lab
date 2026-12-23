//! Stateless host observations. Only the unprivileged pipe reader can send.
mod delivery;
mod scan;
use operation_progress::now;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Write},
    process::Command,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Topic {
    Health,
    Resources,
    Storage,
    Backup,
    Deployment,
    Operations,
    Inventory,
}
const ALL: [Topic; 7] = [
    Topic::Health,
    Topic::Resources,
    Topic::Storage,
    Topic::Backup,
    Topic::Deployment,
    Topic::Operations,
    Topic::Inventory,
];
impl Topic {
    fn label(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Resources => "resources",
            Self::Storage => "storage",
            Self::Backup => "backup",
            Self::Deployment => "deployment",
            Self::Operations => "operations",
            Self::Inventory => "inventory",
        }
    }
    fn name(self) -> String {
        format!("incus.{}.v1", self.label())
    }
    fn parse(s: &str) -> Result<Self> {
        ALL.into_iter()
            .find(|t| t.label() == s)
            .ok_or_else(|| "unknown topic".into())
    }
    fn ttl(self) -> u64 {
        match self {
            Self::Operations => 40,
            Self::Health => 120,
            _ => 180,
        }
    }
}
#[derive(Serialize, Deserialize)]
struct Observation {
    schema: u8,
    source: String,
    subject: String,
    observed_at_ms: u64,
    valid_for_seconds: u64,
    data: Value,
}
impl Observation {
    fn key(&self) -> String {
        format!("{}/{}", self.source, self.subject)
    }
}
fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
const HELP: &str = "events  •  Incus state observations
  status [--json]     Timer, outcome and age per topic
  sample TOPIC        Inspect fresh observations locally
  doctor              Check TLS and Kafka topic metadata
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
    let cfg: Value = serde_json::from_slice(&fs::read("/etc/incus-events.json")?)?;
    let host = cfg["host"]
        .as_str()
        .filter(|s| valid(s))
        .ok_or("invalid host")?;
    let broker = cfg["broker"].as_str().ok_or("missing broker")?;
    match args.as_slice() {
        ["status"] | ["status", "--json"] => status(args.len() == 2),
        ["sample", topic] => {
            let t = Topic::parse(topic)?;
            let out = io::stdout();
            let mut stdout = out.lock();
            for obs in scan::collect(t, host)? {
                serde_json::to_writer(&mut stdout, &obs)?;
                writeln!(stdout)?;
            }
            Ok(())
        }
        ["_send", topic] => delivery::send(Topic::parse(topic)?, host, broker),
        ["_doctor"] => delivery::doctor(broker),
        ["doctor" | "publish"] => {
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
                println!("Kafka metadata and leaders verified for seven topics.")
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
