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
  status [--json]     Last systemd result per topic
  sample TOPIC        Inspect fresh observations locally
  doctor              Check TLS and Kafka topic metadata
  publish             Collect and publish all topics now

Topics  health resources storage backup deployment operations inventory
Run with sudo on the host. Failed samples are discarded.";
fn unit(t: Topic) -> String {
    format!("incus-events-{}.service", t.label())
}
fn status(as_json: bool) -> Result<()> {
    let mut rows = Vec::new();
    if !as_json {
        println!("{:28} {:12} LAST FINISH (HOST)", "TOPIC", "RESULT")
    }
    for t in ALL {
        let out = Command::new("systemctl")
            .args([
                "show",
                &unit(t),
                "-p",
                "Result",
                "-p",
                "ExecMainExitTimestamp",
            ])
            .output()?;
        let text = String::from_utf8(out.stdout)?;
        let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("");
        let finish = get("ExecMainExitTimestamp=");
        let result = if finish.is_empty() {
            "unknown"
        } else {
            get("Result=")
        };
        if !as_json {
            println!("{:28} {:12} {}", t.name(), result, finish)
        }
        rows.push(json!({"topic":t.name(),"result":result,"finished":finish}));
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows)?)
    }
    Ok(())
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
            if !cmd.status()?.success() {
                return Err("check journalctl -u 'incus-events-*'".into());
            }
            if args[0] == "doctor" {
                println!("Kafka metadata and leaders verified for seven topics.")
            } else {
                status(false)?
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
