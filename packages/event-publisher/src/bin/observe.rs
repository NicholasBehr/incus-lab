//! Project authenticated Kafka observations locally. Payload text never becomes instructions.
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

#[path = "observer/cache.rs"]
mod cache;
#[path = "observer/dispatch.rs"]
mod dispatch;
#[path = "observer/mcp.rs"]
mod mcp;
#[cfg(test)]
#[path = "observer/tests.rs"]
mod tests;
use cache::Record;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SOURCES: &[&str] = &["incus-lab"];
const WEEK: i64 = 7 * 86_400_000;
const HELP: &str = "observe TOPIC [NAME] [--host HOST] [--json]
  status, health, backup(s), deployment(s), resources, inventory, operations, storage, releases
observe history [NAME] [--since 24h] [--limit 100] [--host HOST] [--json]
observe watch backup|deploy|health|deployment|releases [--guest NAME] [--host HOST] --until STATE
observe watches [--all]
observe cancel ID";

fn now() -> Result<i64> {
    Ok(operation_progress::now().try_into()?)
}

fn duration(arg: &str) -> Result<i64> {
    let (number, multiplier) = if let Some(h) = arg.strip_suffix('h') {
        (h, 3_600_000)
    } else if let Some(m) = arg.strip_suffix('m') {
        (m, 60_000)
    } else {
        return Err("Use a duration such as 24h or 30m".into());
    };
    if !(1..=4).contains(&number.len()) || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid duration".into());
    }
    Ok(number.parse::<i64>()? * multiplier)
}

fn print_records(
    db: &Connection,
    cmd: &str,
    host: &str,
    records: Vec<Record>,
    json: bool,
) -> Result<()> {
    let history = cmd == "history";
    if json {
        let data = json!({"source":host,"records":records.iter().map(|r|r.json(history)).collect::<Vec<_>>()});
        println!("{}", serde_json::to_string_pretty(&data)?);
        return Ok(());
    }
    println!(
        "{host} · {} observations{}",
        records.len(),
        if records.is_empty() {
            " · unknown"
        } else {
            ""
        }
    );
    let mut format = db.prepare("SELECT strftime('%Y-%m-%d %H:%M:%S UTC',?1/1000,'unixepoch')")?;
    for mut row in records {
        if cmd == "status" {
            if let Some(fields) = row.data.as_object_mut() {
                fields.retain(|name, _| {
                    matches!(
                        name.as_str(),
                        "healthy"
                            | "status"
                            | "protection"
                            | "current"
                            | "available"
                            | "action"
                            | "incus_available"
                    )
                });
            }
        }
        let label = if history {
            "history"
        } else if row.fresh {
            "fresh"
        } else {
            "UNKNOWN (stale)"
        };
        let date: String = format.query_row([row.stamp], |r| r.get(0))?;
        println!("{date} {label} {} {} {}", row.subject, row.topic, row.data);
    }
    Ok(())
}

fn run(args: &[&str]) -> Result<()> {
    let cmd = match args {
        ["_feed"] => return cache::feed(),
        ["_dispatch"] => return dispatch::run(),
        ["watches"] => return dispatch::list(&dispatch::watches()?, dispatch::origin().as_deref()),
        ["watches", "--all"] => return dispatch::list(&dispatch::watches()?, None),
        ["cancel", id] => {
            let db = dispatch::watches()?;
            let origin = dispatch::origin();
            dispatch::cancel(&db, id.parse()?, origin.as_deref())?;
            return dispatch::list(&db, origin.as_deref());
        }
        ["--help" | "-h"] => {
            println!("{HELP}");
            return Ok(());
        }
        ["backups", ..] => "backup",
        ["deployments", ..] => "deployment",
        [cmd @ ("watch" | "history" | "status" | "health" | "backup" | "deployment"
        | "resources" | "inventory" | "operations" | "storage" | "releases"), ..] => *cmd,
        _ => return Err(HELP.into()),
    };
    let mut host = SOURCES[0];
    let (mut name, mut guest, mut until) = (None, None, None);
    let mut json = false;
    let mut since = 86_400_000;
    let mut limit = 100;
    let mut rest = args[1..].iter().copied();
    while let Some(a) = rest.next() {
        match a {
            "--host" => host = rest.next().ok_or(HELP)?,
            "--guest" if cmd == "watch" => guest = Some(rest.next().ok_or(HELP)?),
            "--until" if cmd == "watch" => until = Some(rest.next().ok_or(HELP)?),
            "--since" if cmd == "history" => since = duration(rest.next().ok_or(HELP)?)?,
            "--limit" if cmd == "history" => {
                limit = rest.next().ok_or(HELP)?.parse()?;
                if !(1..=1000).contains(&limit) {
                    return Err("Use a limit between 1 and 1000".into());
                }
            }
            "--json" if cmd != "watch" => json = true,
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            n if !n.starts_with('-') && name.is_none() => name = Some(n),
            _ => return Err(HELP.into()),
        }
    }
    if !SOURCES.contains(&host) {
        return Err("Unknown source host".into());
    }
    let at = now()?;
    let source = cache::read()?;
    if cmd == "history" {
        let records = cache::history(&source, host, name, at - since, limit)?;
        return print_records(&source, cmd, host, records, json);
    }
    let mut rows = cache::current(&source, host, at)?;
    if cmd == "watch" {
        let origin = dispatch::origin()
            .ok_or("Watch registration requires T3CODE_THREAD_ID in a T3 conversation")?;
        let id = dispatch::register(
            &dispatch::watches()?,
            &rows,
            host,
            name.ok_or(HELP)?,
            guest,
            until.ok_or(HELP)?,
            (at, &origin),
        )?;
        println!("Watch {id} registered. A match queues a follow-up in this conversation.");
        return Ok(());
    }
    rows.retain(|r| {
        name.is_none_or(|n| r.subject == n || r.subject.strip_prefix("guest/") == Some(n))
            && (cmd == r.topic
                || cmd == "status"
                    && matches!(r.topic.as_str(), "health" | "backup" | "deployment"))
    });
    print_records(&source, cmd, host, rows, json)
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let Err(error) = run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        eprintln!("observe: {error}");
        std::process::exit(1);
    }
}
