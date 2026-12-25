//! Interactive PTY and separate authenticated relay. Only forward input while
//! the remote terminal owns the screen. Never forward an agent or vault session.
use crate::{
    cli::{validate, Terminal, BIN, DEPLOY, HELP},
    maintenance,
    protocol::*,
    workstation as api,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    io::BufReader,
    os::fd::AsRawFd,
    process::{Child, ChildStdin, ChildStdout},
    time::Instant,
};
use zeroize::Zeroizing;

fn ssh_command(cfg: &Value, args: &[&str]) -> Result<Command> {
    let batch = streaming(args);
    validate(args)?;
    let mut cmd = Command::new("tailscale");
    cmd.env_clear().envs(
        std::env::vars_os().filter(|(k, _)| {
            matches!(k.to_str(), Some("PATH" | "HOME" | "LANG" | "TERM" | "USER"))
        }),
    );
    cmd.args([
        "ssh",
        &format!("admin@{}", s(&cfg["hostAddress"])?),
        if batch { "-T" } else { "-tt" },
        "-a",
        "-oClearAllForwardings=yes",
        "-oControlPath=none",
        "-oEscapeChar=none",
        "/run/wrappers/bin/sudo",
    ]);
    if batch {
        cmd.arg("-n");
    }
    let mut destination = name(s(&cfg["trust"]["host"])?)?.to_owned();
    if let Some(id) = cfg.get("machineId") {
        destination.push(':');
        destination.push_str(hexid(s(id)?, 32)?);
    }
    cmd.args([
        BIN,
        if !std::io::IsTerminal::is_terminal(&io::stdout())
            || std::env::var("TERM").as_deref() == Ok("dumb")
        {
            "_plain"
        } else if std::env::var_os("NO_COLOR").is_some() {
            "_mono"
        } else {
            "_remote"
        },
        &destination,
    ])
    .args(args);
    Ok(cmd)
}
fn streaming(args: &[&str]) -> bool {
    use std::io::IsTerminal;
    !io::stdout().is_terminal() && batch_allowed(args)
}
// Keep this narrower than validate(). Never move a write or a vault
// exchange off the interactive terminal just because stdout was redirected.
fn batch_allowed(args: &[&str]) -> bool {
    match args {
        ["jobs" | "follow", ..] | ["fleet", "jobs" | "follow", ..] => true,
        ["status" | "health" | "doctor" | "history", ..] | ["fleet", "status" | "images", ..] => {
            args.contains(&"--json") && !args.contains(&"--verify")
        }
        _ => false,
    }
}
fn host_result(status: std::process::ExitStatus, args: &[&str]) -> Result<()> {
    if status.success() {
        return Ok(());
    }
    // Only show validated verbs. Never include a credential, payload or path.
    let action = match args {
        ["fleet", "host", verb, ..] => format!("deploy host {verb}"),
        ["fleet" | "deploy", verb, ..] => format!("deploy {verb}"),
        ["onboard", ..] => "backup enroll".into(),
        ["maintenance", verb, ..] => format!("backup {verb}"),
        [verb, ..] => format!("backup {verb}"),
        [] => "Host command".into(),
    };
    let hint = if status.code() == Some(255) {
        "Check Tailscale SSH access and the operation status before retrying."
    } else if streaming(args) {
        "Review the host error above. If sudo requires a password, run interactively or on the host."
    } else {
        "Review the host output above and check the operation status before retrying."
    };
    Err(format!("{action} failed ({status}). {hint}").into())
}
pub fn remote(cfg: &Value, args: &[&str]) -> Result<()> {
    if !streaming(args) {
        api::terminal()?;
    }
    host_result(ssh_command(cfg, args)?.status()?, args)
}
fn prefix(buf: &[u8]) -> usize {
    const TAG: &[u8] = b"BACKUP/1 ";
    buf.windows(TAG.len())
        .position(|w| w == TAG)
        .unwrap_or_else(|| {
            buf.len()
                - (1..TAG.len())
                    .rev()
                    .find(|&i| buf.ends_with(&TAG[..i]))
                    .unwrap_or(0)
        })
}
pub struct Console {
    child: Child,
    buf: Vec<u8>,
    replacement: Option<String>,
    initial: Option<String>,
}
impl Drop for Console {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl Console {
    fn open(cfg: &Value, args: &[&str]) -> Result<Self> {
        let title = match args {
            ["onboard", n, ..] => format!("enroll {n}"),
            ["maintenance", action, ..] => (*action).to_owned(),
            _ => args.join(" "),
        };
        println!("Host {}  •  {}", s(&cfg["hostAddress"])?, title);
        io::stdout().flush()?;
        let child = ssh_command(cfg, args)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            child,
            buf: vec![],
            replacement: None,
            initial: None,
        })
    }
    fn marker(&mut self, interactive: bool) -> Result<Option<Vec<String>>> {
        let _term = if interactive {
            Some(Terminal::enter(true)?)
        } else {
            None
        };
        let out = self.child.stdout.as_mut().unwrap();
        let start = Instant::now();
        let mut fds = [out.as_raw_fd(), 0].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        loop {
            let n = prefix(&self.buf);
            if n > 0 {
                io::stdout().write_all(&self.buf[..n])?;
                io::stdout().flush()?;
                self.buf.drain(..n);
            }
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                require(i < 4096, "Invalid gateway event")?;
                return Ok(Some(
                    text(self.buf.drain(..=i).collect())?
                        .split_whitespace()
                        .skip(1)
                        .map(str::to_owned)
                        .collect(),
                ));
            }
            require(self.buf.len() < 4096, "Invalid gateway event")?;
            let timeout = if interactive {
                -1
            } else {
                Duration::from_secs(30)
                    .saturating_sub(start.elapsed())
                    .as_millis() as i32
            };
            // SAFETY: poll receives one or two live descriptors in this array.
            let result =
                unsafe { libc::poll(fds.as_mut_ptr(), if interactive { 2 } else { 1 }, timeout) };
            if result < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err.into());
            }
            require(result > 0, "Host challenge timed out")?;
            let mut data = [0; 8192];
            if fds[0].revents != 0 {
                let n = out.read(&mut data)?;
                if n == 0 {
                    return Ok(None);
                }
                self.buf.extend_from_slice(&data[..n]);
            } else if interactive && fds[1].revents != 0 {
                let n = io::stdin().read(&mut data)?;
                require(n > 0, "Terminal closed")?;
                self.child.stdin.as_mut().unwrap().write_all(&data[..n])?;
            }
        }
    }
    pub fn challenge(&mut self, obj: &Value) -> Result<()> {
        let event = self.marker(false)?.ok_or("Missing host challenge")?;
        require(
            event == ["challenge".to_owned(), digest(encode(obj))],
            "The sudo session and signed request differ. No approval issued.",
        )?;
        if let Some(writer) = &self.replacement {
            require(obj["writer"] == *writer, "Replacement writer changed")?
        }
        Ok(())
    }
}
fn proof(cfg: &Value, service: &str, sid: &str) -> Result<Value> {
    let path = home()?
        .join(".local/state/backup-admin")
        .join(name(s(&cfg["trust"]["host"])?)?)
        .join(hexid(sid, 32)?)
        .join("receipt.json");
    let body = receipt(&decode(fs::read(path)?)?, &cfg["trust"], service)?;
    require(
        body["request"]["id"] == sid,
        "Wrong service for writer change",
    )?;
    Ok(body)
}
#[derive(Debug)]
struct SetupPending;
impl std::fmt::Display for SetupPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Setup pending")
    }
}
impl std::error::Error for SetupPending {}
pub fn run(
    cfg: &Value,
    work: &Path,
    service: &str,
    args: &[&str],
    sid: Option<&str>,
    exchange: impl FnOnce(&mut Console, &mut BufReader<ChildStdout>, &mut ChildStdin) -> Result<()>,
) -> Result<()> {
    drive(
        Console::open(cfg, args)?,
        cfg,
        work,
        service,
        args,
        sid,
        exchange,
    )
}

/// Keep the sudo session, but do not request lifecycle exclusion until review
/// is complete. An older host that starts an exchange immediately is rejected.
pub(crate) fn audit<T>(
    cfg: &Value,
    work: &Path,
    service: &str,
    sid: &str,
    existing: Option<Console>,
    prepare: impl FnOnce(i64, &str) -> Result<T>,
    exchange: impl FnOnce(&mut Console, &mut BufReader<ChildStdout>, &mut ChildStdin, T) -> Result<()>,
) -> Result<()> {
    let args = ["maintenance", "audit", sid];
    let mut console = match existing {
        Some(c) => c,
        None => Console::open(cfg, &args)?,
    };
    let event = console.marker(true)?.ok_or("Missing audit preview")?;
    let [mode, id, time, catalog] = event.as_slice() else {
        return Err("Expected a review before exclusion. Check the host version.".into());
    };
    require(mode == "review" && id == sid, "Unexpected audit preview")?;
    let reviewed = prepare(time.parse()?, catalog)?;
    console
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"proceed\n")?;
    drive(console, cfg, work, service, &args, Some(sid), |c, r, w| {
        exchange(c, r, w, reviewed)
    })
}

fn drive(
    mut console: Console,
    cfg: &Value,
    work: &Path,
    service: &str,
    args: &[&str],
    sid: Option<&str>,
    exchange: impl FnOnce(&mut Console, &mut BufReader<ChildStdout>, &mut ChildStdin) -> Result<()>,
) -> Result<()> {
    let mut exchange = Some(exchange);
    let mut edited = false;
    let mut finished = false;
    while let Some(event) = console.marker(true)? {
        let e = event.iter().map(String::as_str).collect::<Vec<_>>();
        match e.as_slice() {
            ["initial", id] if !finished && args == ["onboard", service, "--initial"] => {
                finished = true;
                if let Some(expected) = console.initial.take() {
                    require(*id == expected, "Enrollment service ID changed")?;
                    console
                        .child
                        .stdin
                        .as_mut()
                        .unwrap()
                        .write_all(b"audit\n")?;
                    return maintenance::initial(cfg, work, &expected, Some(console));
                }
                console.child.stdin.as_mut().unwrap().write_all(b"done\n")?;
                println!("Existing enrollment. Use backup inventory {service} to check its signed baseline.");
            }
            ["ready", n] if !finished && *n == service => {
                let call = exchange.take().ok_or("Duplicate host session")?;
                if let Err(err) = api::connect(cfg, service, |r, w| call(&mut console, r, w)) {
                    // Give a failing host a chance to finish reporting diagnostics without forwarding stdin.
                    let start = Instant::now();
                    while start.elapsed() < Duration::from_secs(4) {
                        if console.child.try_wait()?.is_some() {
                            io::stdout().write_all(&console.buf)?;
                            io::copy(
                                &mut console.child.stdout.as_mut().unwrap().take(LIMIT as u64),
                                &mut io::stdout(),
                            )?;
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(40));
                    }
                    return Err(err);
                }
            }
            [mode, id, rest @ ..] if !edited && exchange.is_some() && sid == Some(*id) => {
                console.replacement = match (*mode, rest) {
                    ("replace", [key]) if args == ["rotate-writer", service] => {
                        Some(public(&format!("ssh-ed25519 {key}"))?.to_owned())
                    }
                    ("revoke", []) if args == ["maintenance", "revoked", id] => None,
                    _ => return Err("Unexpected writer request".into()),
                };
                let body = proof(cfg, service, id)?;
                let req = &body["request"];
                maintenance::update(
                    cfg,
                    req,
                    work,
                    Some(s(&req["writer"])?),
                    console.replacement.as_deref(),
                )?;
                edited = true;
            }
            _ => return Err("Unexpected host session".into()),
        }
    }
    let status = console.child.wait()?;
    if status.code() == Some(3) && args[0] == "deploy" {
        eprintln!("Setup pending. Inspect deploy status {service} and continue with deploy setup {service} or deploy resume {service}.");
        return Err(SetupPending.into());
    }
    host_result(status, args)?;
    require(
        !args.ends_with(&["--initial"]) || finished,
        "Missing initial inventory response. Check backup inventory on your workstation.",
    )?;
    require(
        exchange.is_none() || matches!(args[0], "onboard" | "deploy" | "recover-host"),
        "Missing signed exchange",
    )
}
fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").ok_or("Missing home directory")?,
    ))
}
fn resolve(cfg: &Value, v: &str) -> Result<String> {
    if hexid(v, 32).is_ok() {
        return Ok(v.into());
    }
    name(v)?;
    let mut ids = api::vault_records(cfg, None)?
        .into_iter()
        .filter(|(_, req, _)| req["name"] == v)
        .map(|(_, req, _)| req["id"].clone());
    let id = ids
        .next()
        .ok_or("Missing service. Check backup inventory.")?;
    require(
        ids.next().is_none(),
        "Ambiguous service. Choose a full service ID from backup inventory.",
    )?;
    Ok(hexid(s(&id)?, 32)?.into())
}
fn bootstrap(cfg: &Value, n: &str) -> Result<()> {
    let email = prompt("First Immich administrator email > ")?;
    require(email.contains('@') && email.len() < 255, "Invalid email")?;
    let reference =
        prompt("1Password reference for the new Immich password (op://vault/item/password) > ")?;
    valid(r"op://[^/\r\n]+/[^/\r\n]+/password", &reference)?;
    approve(&format!(
        "Create the first Immich administrator {email} on {}/{n}?",
        s(&cfg["hostAddress"])?
    ))?;
    let mut console = Console::open(cfg, &["fleet", "bootstrap", n])?;
    let event = console.marker(true)?.ok_or("Host declined bootstrap")?;
    require(
        event.len() == 3 && event[0] == "immich" && event[1] == n,
        "Host declined bootstrap",
    )?;
    valid("age1pq1[a-z0-9]{1952}", &event[2])?;
    let (code, bytes, _) = capture(
        Command::new("op").args(["read", "--no-newline", &reference]),
        &[],
        512,
        120,
    )?;
    let password = Zeroizing::new(text(bytes)?);
    require(
        code == 0 && !password.is_empty() && !password.contains('\n'),
        "Expected a single nonempty password",
    )?;
    #[derive(serde::Serialize)]
    struct Signup<'a> {
        name: &'a str,
        email: &'a str,
        password: &'a str,
    }
    let plain = Zeroizing::new(serde_json::to_vec(&Signup {
        name: "admin",
        email: &email,
        password: &password,
    })?);
    let packet = STANDARD.encode(crate::protocol::run(
        Command::new("age").args(["-r", &event[2]]),
        &plain,
    )?);
    require(packet.len() < 3800, "Credential too large for terminal")?;
    writeln!(console.child.stdin.as_mut().unwrap(), "{packet}")?;
    require(
        console.marker(false)?.is_none() && console.child.wait()?.success(),
        "Bootstrap incomplete. Check before retrying.",
    )
}

// The broker owns policy. The workstation never receives a SCRAM password here.
fn kafka_policy() -> Result<()> {
    use std::net::{Ipv4Addr, TcpStream};
    let status = Command::new("tailscale")
        .args(["status", "--json"])
        .output()?;
    require(status.status.success(), "Cannot query Tailscale")?;
    let state: Value = serde_json::from_slice(&status.stdout)?;
    let mut peers = state["Peer"]
        .as_object()
        .ok_or("Missing peers")?
        .values()
        .filter(|p| {
            p["Tags"]
                .as_array()
                .is_some_and(|t| t.iter().any(|x| x == "tag:kafka"))
        });
    let peer = peers.next().ok_or("No tagged Kafka broker")?;
    require(
        state["BackendState"] == "Running" && peer["Online"] == true && peers.next().is_none(),
        "Require exactly one visible Kafka broker, online",
    )?;
    let ip = peer["TailscaleIPs"]
        .as_array()
        .and_then(|ips| {
            ips.iter()
                .find_map(|x| x.as_str()?.parse::<Ipv4Addr>().ok())
        })
        .ok_or("No Tailscale IPv4")?;
    let request = |body: Value| -> Result<Value> {
        let mut conn = TcpStream::connect_timeout(&(ip, 9094).into(), Duration::from_secs(10))?;
        conn.set_read_timeout(Some(Duration::from_secs(45)))?;
        conn.set_write_timeout(Some(Duration::from_secs(5)))?;
        writeln!(conn, "P{body}")?;
        let mut line = String::new();
        BufReader::new(conn.take(LIMIT as u64)).read_line(&mut line)?;
        require(
            line.ends_with('\n'),
            "Policy request failed. Check the Tailscale app grant and current broker policy.",
        )?;
        Ok(serde_json::from_str(&line)?)
    };
    let list = request(Value::Null)?;
    let rows = list.as_object().ok_or("Invalid policy response")?;
    println!("Kafka broker {ip}");
    for (i, (id, row)) in rows.iter().enumerate() {
        valid("[a-z0-9-]{1,80}", id)?;
        println!("{} {id} {}", i + 1, row["current"]);
    }
    let selected = prompt("Identity number (Enter cancels) > ")?;
    if selected.is_empty() {
        return Ok(());
    }
    let (id, row) = rows
        .iter()
        .nth(
            selected
                .parse::<usize>()?
                .checked_sub(1)
                .ok_or("Invalid number")?,
        )
        .ok_or("Invalid number")?;
    let mut desired = json!({});
    for (topic, modes) in row["allowed"].as_object().ok_or("Missing topics")? {
        valid("[a-z0-9.-]{1,128}", topic)?;
        let mut options = vec!["-"];
        let allowed = s(modes)?;
        for mode in ["r", "w", "rw"] {
            if allowed.contains(mode) {
                options.push(mode);
            }
        }
        let current = row["current"][topic].as_str().unwrap_or("-");
        require(options.contains(&current), "Invalid topic policy")?;
        loop {
            let answer = prompt(&format!("{topic} {} [{current}] > ", options.join(",")))?;
            let mode = if answer.is_empty() {
                current
            } else {
                answer.as_str()
            };
            if options.contains(&mode) {
                if mode != "-" {
                    desired[topic] = json!(mode);
                }
                break;
            }
        }
    }
    if desired == row["current"] {
        println!("Unchanged");
        return Ok(());
    }
    println!("{id} {desired}");
    if desired == json!({}) {
        println!("Disable enrollment and retire both slots.");
    }
    if prompt("Apply to both slots now? [y/N] > ")? != "y" {
        return Ok(());
    }
    require(
        request(json!({"identity":id,"previous":row["current"],"desired":desired}))? == true,
        "Policy update unconfirmed. Inspect current grants.",
    )?;
    println!("Policy applied. Repeat client setup to refresh selected topics.");
    Ok(())
}

fn enroll_kafka(cfg: &Value, profile: &Path) -> Result<()> {
    let mut pinned = cfg.clone();
    api::pin_machine(&mut pinned, profile, "kafka")?;
    remote(&pinned, &["fleet", "setup", "kafka", "scram"])
}

fn deploy(cfg: &Value, args: &[&str], profile: &Path) -> Result<()> {
    if let ["setup", n, "kafka"] = args {
        api::terminal()?;
        let mut pinned = cfg.clone();
        api::pin_machine(&mut pinned, profile, "kafka")?;
        return remote(&pinned, &["fleet", "setup", name(n)?, "kafka"]);
    }
    if args == ["setup", "kafka", "--publisher"] {
        api::terminal()?;
        let mut pinned = cfg.clone();
        api::pin_machine(&mut pinned, profile, "kafka")?;
        return remote(&pinned, &["fleet", "setup", "kafka", "publisher"]);
    }
    if args == ["setup", "kafka", "--github"] {
        return Err("GitHub enrolls per notification using tag:github-release".into());
    }
    if matches!(args, ["setup", "kafka"] | ["setup", "kafka", "scram"]) {
        api::terminal()?;
        return enroll_kafka(cfg, profile);
    }
    let command = [&["fleet"][..], args].concat();
    if streaming(&command) {
        return remote(cfg, &command);
    }
    api::terminal()?;
    let plan = args.last() == Some(&"--plan");
    let tail = if plan { &args[..args.len() - 1] } else { args };
    let scratch = tempfile::tempdir()?;
    let work = scratch.path();
    let (service, image) = match tail {
        ["create"] => {
            let kind = name(&prompt("Service kind > ")?)?.to_owned();
            let n = prompt(&format!("Instance name [{kind}] > "))?;
            let image = prompt(&format!("Image [{kind}-latest] > "))?;
            (
                if n.is_empty() { kind.clone() } else { n },
                Some(if image.is_empty() {
                    format!("{kind}-latest")
                } else {
                    image
                }),
            )
        }
        ["create", n] => ((*n).to_owned(), Some(format!("{n}-latest"))),
        ["create", n, image] => ((*n).to_owned(), Some((*image).to_owned())),
        ["resume", n] if !plan => ((*n).to_owned(), None),
        ["setup", n, "--admin"] if !plan => return bootstrap(cfg, name(n)?),
        ["remove", n, "--id", id] if plan => {
            return remote(cfg, &["fleet", "remove", n, id, "--plan"])
        }
        ["remove", n] | ["remove", n, "--id", _] if !plan => {
            let service = name(n)?;

            api::select_keys(cfg, work)?;
            let sid = if tail.len() == 4 {
                hexid(tail[3], 32)?.to_owned()
            } else {
                resolve(cfg, service)?
            };
            let records = api::vault_records(cfg, Some(&sid))?;
            let [(item, req, data)] = records.as_slice() else {
                return Err("Missing or ambiguous escrow".into());
            };
            let body = proof(cfg, service, &sid)?;
            require(
                req["name"] == service
                    && body["item"] == *item
                    && body["repository"] == data["repository"],
                "Escrow, receipt and service identity differ",
            )?;
            println!("Retiring {service}  {sid}. If interrupted after removal, run backup revoke-writer {sid}");
            remote(cfg, &["fleet", "remove", service, &sid])?;
            return maintenance::operate(cfg, work, "revoked", Some(&sid), None, true);
        }
        _ => return remote(cfg, &command),
    };
    let n = name(&service)?;
    let mut host = vec!["deploy", args[0], n];
    if let Some(img) = &image {
        host.push(img);
        if plan {
            host.push("--plan");
            return remote(cfg, &host);
        }
    }
    validate(&host)?;

    if image.is_some() {
        api::select_keys(cfg, work)?
    }
    let mut fresh = None;
    let result = run(cfg, work, n, &host, None, |console, r, w| {
        if image.is_none() {
            api::select_keys(cfg, work)?
        }
        fresh = api::session(r, w, cfg, n, work, Some(console))?;
        Ok(())
    });
    let pending = result.as_ref().is_err_and(|e| e.is::<SetupPending>());
    if result.is_ok() || pending {
        if let Some(sid) = fresh {
            maintenance::initial(cfg, work, &sid, None)?;
        }
    }
    if pending {
        scratch.close()?;
        if approve(&format!("Open credential setup for {n} now?")).is_err() {
            eprintln!(
                "Guest setup unconfirmed. Continue with deploy setup {n}, then deploy resume {n}."
            );
            std::process::exit(3)
        }
        if n == "kafka" {
            return enroll_kafka(cfg, profile);
        }
        return remote(cfg, &["fleet", "setup", n]);
    }
    result
}
pub fn main(argv: &[String]) -> Result<()> {
    let a: Vec<_> = argv.iter().map(String::as_str).collect();
    let deploying = a.first() == Some(&"--deployment");
    let args = &a[usize::from(deploying)..];
    let help = if deploying { DEPLOY } else { HELP };
    let (path, args) = match args {
        ["--profile", path, rest @ ..] => {
            require(
                !matches!(rest, ["init" | "check-profile", _]),
                "Supply the profile only once",
            )?;
            (std::path::absolute(path)?, rest)
        }
        _ => (home()?.join(".config/backup-admin/profile.json"), args),
    };
    if matches!(args, [] | ["--help" | "-h"]) {
        print!("{help}");
        return Ok(());
    }
    if deploying && args == ["setup", "kafka", "--policy"] {
        api::terminal()?;
        return kafka_policy();
    }
    if !deploying {
        let p = path.to_str().ok_or("Invalid profile path")?;
        let call = match args {
            [a @ ("init" | "check-profile")] => Some(vec![*a, p]),
            ["init" | "check-profile", _] => Some(args.to_vec()),
            ["profile", "escrow"] => Some(vec!["profile", "escrow", p]),
            ["evidence", mode, sid, dir] => Some(vec!["evidence", *mode, p, *sid, *dir]),
            _ => None,
        };
        if let Some(cmd) = call {
            return api::main(&cmd.into_iter().map(String::from).collect::<Vec<_>>());
        }
    }
    require(
        path.is_file(),
        "Missing profile. Run backup init or restore the profile from 1Password.",
    )?;
    let mut cfg = api::profile(&path)?;
    if let (true, ["host", action, ..]) = (deploying, args) {
        let command = [&["fleet"][..], args].concat();
        validate(&command)?;
        api::terminal()?;
        if *action == "setup" {
            api::select_keys(&cfg, tempfile::tempdir()?.path())?;
        }
        api::pin_machine(&mut cfg, &path, action)?;
        return remote(&cfg, &command);
    }
    if deploying {
        return deploy(&cfg, args, &path);
    }
    match args {
        ["deploy", "create" | "resume", ..] => return deploy(&cfg, &args[1..], &path),
        ["run" | "verify" | "status" | "doctor" | "health" | "history" | "prune" | "migration"
        | "jobs" | "follow" | "cancel" | "restore", ..] => return remote(&cfg, args),
        ["enroll", n, "--plan"] => return remote(&cfg, &["onboard", n, "--plan"]),
        ["enroll" | "audit" | "revoked" | "revoke-writer" | "rotate-writer", _]
        | ["recover-host" | "maintenance"]
        | ["recover-host" | "maintenance", "--plan"]
        | ["compact", _, _]
        | ["inventory"]
        | ["inventory", "--details" | "--json"] => {}
        ["inventory", selector] | ["inventory", selector, "--details" | "--json"]
            if !selector.starts_with('-') => {}
        ["host", ..] => return Err("Use deploy host for host operations.".into()),
        _ => return Err(HELP.into()),
    }
    let dir = tempfile::tempdir()?;
    let work = dir.path();
    if matches!(args, ["inventory", .., "--json"]) {
        api::inventory_keys(&cfg, work)?;
    } else {
        api::select_keys(&cfg, work)?;
    }
    match args {
        ["enroll", n] => run(
            &cfg,
            work,
            n,
            &["onboard", n, "--initial"],
            None,
            |c, r, w| {
                c.initial = api::session(r, w, &cfg, n, work, Some(c))?;
                Ok(())
            },
        ),
        ["recover-host"] | ["recover-host", "--plan"] => {
            api::recover(&cfg, work, None, None, args.len() == 1, false, true)
        }
        ["rotate-writer", n] => api::recover(
            &cfg,
            work,
            Some(&resolve(&cfg, n)?),
            None,
            false,
            true,
            true,
        ),
        ["inventory", tail @ ..] => {
            let (mode, rest) = match tail {
                [rest @ .., "--details"] => ("maintenance", rest),
                [rest @ .., "--json"] => ("inventory-json", rest),
                rest => ("status", rest),
            };
            require(rest.len() <= 1, HELP)?;
            let id = rest.first().map(|v| resolve(&cfg, v)).transpose()?;
            maintenance::operate(&cfg, work, mode, id.as_deref(), None, true)
        }
        ["maintenance"] | ["maintenance", "--plan"] => {
            maintenance::operate(&cfg, work, "maintenance", None, None, true)
        }
        ["audit" | "revoked" | "revoke-writer", n] | ["compact", n, _] => maintenance::operate(
            &cfg,
            work,
            if args[0] == "revoke-writer" {
                "revoked"
            } else {
                args[0]
            },
            Some(&resolve(&cfg, n)?),
            args.get(2).map(Path::new),
            true,
        ),
        _ => Err(HELP.into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structured_reports_only_use_batch_for_read_only_operations() {
        for args in [
            "status --json",
            "history app --latest --json",
            "fleet images --json",
            "fleet status app --json",
            "follow ab1234 --log",
        ] {
            assert!(batch_allowed(&args.split_whitespace().collect::<Vec<_>>()));
        }
        for args in [
            "run",
            "status",
            "fleet create app --json",
            "history --verify --json",
            "audit app",
            "fleet host setup",
        ] {
            assert!(!batch_allowed(&args.split_whitespace().collect::<Vec<_>>()));
        }
    }
    #[test]
    fn partial_marker_does_not_delay_prompt() {
        let tag = b"BACKUP/1 ready guest\n";
        for end in 0..=tag.len() {
            assert_eq!(prefix(&[&b"password: "[..], &tag[..end]].concat()), 10)
        }
    }
    #[test]
    fn restricted_transport() {
        let cfg = json!({"hostAddress":"node","trust":{"host":"host"}});
        let c = ssh_command(&cfg, &["run", "a"]).unwrap();
        assert!(c.get_args().any(|v| v == "-a"));
        assert!(!c.get_envs().any(|(k, _)| k == "SSH_AUTH_SOCK"));
        assert!(ssh_command(&cfg, &["run", "--yes"]).is_err())
    }
}
