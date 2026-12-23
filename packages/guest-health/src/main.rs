//! Run the guest's local, read-only readiness checks once. Never forward
//! subprocess output to a host, terminal or event stream.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs, io,
    os::unix::process::CommandExt,
    process::{Command, ExitCode, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    argv: Vec<String>,
    required: bool,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Healthy,
    Degraded,
    Unknown,
    Unhealthy,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unknown => "unknown",
            Self::Unhealthy => "unhealthy",
        }
    }
}

#[derive(Serialize)]
struct Report {
    status: State,
    checks: BTreeMap<String, State>,
    timings_ms: BTreeMap<String, u64>,
    elapsed_ms: u64,
}

fn probe(argv: &[String], timeout: Duration) -> io::Result<bool> {
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(5)),
            result => {
                // SAFETY: this unreaped child leads a dedicated process group.
                // Kill the entire pipeline when an application probe hangs.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                child.wait()?;
                return result.map(|_| false);
            }
        }
    }
}

fn assess(config: &[u8], timeout: Duration) -> Result<Report, &'static str> {
    let checks: BTreeMap<String, Check> =
        serde_json::from_slice(config).map_err(|_| "invalid check configuration")?;
    if checks.is_empty()
        || checks.len() > 32
        || checks.iter().any(|(id, c)| {
            id.is_empty()
                || id.len() > 63
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || !c.argv.first().is_some_and(|path| path.starts_with('/'))
        })
    {
        return Err("invalid check declaration");
    }
    let start = Instant::now();
    let mut report = Report {
        status: State::Healthy,
        checks: BTreeMap::new(),
        timings_ms: BTreeMap::new(),
        elapsed_ms: 0,
    };
    thread::scope(|scope| {
        let workers: Vec<_> = checks
            .into_iter()
            .map(|(id, check)| {
                let handle = thread::Builder::new().spawn_scoped(scope, move || {
                    let began = Instant::now();
                    let state = match probe(&check.argv, timeout) {
                        Ok(true) => State::Healthy,
                        _ if !check.required => State::Degraded,
                        Ok(false) => State::Unhealthy,
                        Err(_) => State::Unknown,
                    };
                    (state, began.elapsed().as_millis() as u64)
                });
                (id, handle)
            })
            .collect();
        for (id, handle) in workers {
            let (state, ms) = handle
                .ok()
                .and_then(|h| h.join().ok())
                .unwrap_or((State::Unknown, 0));
            report.status = report.status.max(state);
            report.timings_ms.insert(id.clone(), ms);
            report.checks.insert(id, state);
        }
    });
    report.elapsed_ms = start.elapsed().as_millis() as u64;
    Ok(report)
}

fn main() -> ExitCode {
    let json = match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "--json" => true,
        _ => {
            eprintln!("Usage: guest-health [--json]");
            return ExitCode::from(2);
        }
    };
    let report = fs::read("/etc/guest-health.json")
        .map_err(|_| "missing check configuration")
        .and_then(|bytes| assess(&bytes, Duration::from_secs(12)));
    let report = match report {
        Ok(report) => report,
        Err(error) => {
            eprintln!("guest-health: {error}");
            return ExitCode::from(2);
        }
    };
    if json {
        println!(
            "{}",
            serde_json::to_string(&report).expect("report contains only scalar data")
        );
    } else {
        let width = report
            .checks
            .keys()
            .map(String::len)
            .max()
            .unwrap_or_default()
            .max(16);
        println!("{:width$}  {:10}  {:>9}", "CHECK", "STATE", "ELAPSED");
        for (id, state) in &report.checks {
            println!(
                "{id:width$}  {:10}  {:>7}ms",
                state.name(),
                report.timings_ms[id]
            );
        }
        println!(
            "{:width$}  {:10}  {:>7}ms",
            "Overall",
            report.status.name(),
            report.elapsed_ms
        );
    }
    match report.status {
        State::Healthy | State::Degraded => ExitCode::SUCCESS,
        State::Unknown | State::Unhealthy => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn check(script: &str, required: bool) -> serde_json::Value {
        json!({"argv":[env::var("SHELL").unwrap_or_else(|_|"/bin/sh".into()),"-c",script],"required":required})
    }
    #[test]
    fn invalid_checks_never_run() {
        for input in [
            "{}",
            r#"{"shell":{"argv":["sh"],"required":true}}"#,
            r#"{"bad key":{"argv":["/ok"],"required":true}}"#,
        ] {
            assert!(assess(input.as_bytes(), Duration::ZERO).is_err());
        }
    }
    #[test]
    fn distinguish_advisory_failures_and_redact() {
        let config = json!({"application":check("echo PRIVATE",true),"secondary":check("echo PRIVATE >&2; exit 1",false)});
        let report = assess(config.to_string().as_bytes(), Duration::from_secs(2)).unwrap();
        assert_eq!(report.status, State::Degraded);
        assert_eq!(report.checks["application"], State::Healthy);
        assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE"));
    }
    #[test]
    fn required_failures_and_timeout() {
        let config = json!({"missing":{"argv":["/missing-binary"],"required":true},"hang":check("sleep 30 | cat",true)});
        let report = assess(config.to_string().as_bytes(), Duration::from_millis(100)).unwrap();
        assert_eq!(report.checks["missing"], State::Unknown);
        assert_eq!(report.checks["hang"], State::Unhealthy);
        assert_eq!(report.status, State::Unhealthy);
        assert!(report.elapsed_ms < 5000);
    }
}
