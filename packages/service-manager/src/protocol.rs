//! Version-one signed messages. Canonical encoding must also verify existing escrow.
pub use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
pub use std::{
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const LIMIT: usize = 262144;
pub const LARGE: usize = 8388608;
pub const NS: &str = "incus-lab.backup-enrollment.v1";
pub fn require(ok: bool, reason: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(reason.to_owned().into())
    }
}
pub fn s(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| "expected string".into())
}
pub fn num(v: &Value) -> Result<i64> {
    v.as_i64().ok_or_else(|| "expected integer".into())
}
pub fn list(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "expected array".into())
}
pub fn fields(v: &Value, keys: &str) -> Result<()> {
    let map = v.as_object().ok_or("expected object")?;
    require(
        map.len() == keys.split_whitespace().count()
            && keys.split_whitespace().all(|k| map.contains_key(k)),
        "unexpected message fields",
    )
}
pub fn matches(pattern: &str, v: &str) -> bool {
    regex::Regex::new(&format!(r"\A(?:{pattern})\z"))
        .expect("static regex")
        .is_match(v)
}
pub fn valid(pattern: &str, v: &str) -> Result<()> {
    require(matches(pattern, v), "invalid protocol field")
}
pub fn name(v: &str) -> Result<&str> {
    valid("[a-zA-Z0-9_][a-zA-Z0-9_-]{0,62}", v)?;
    Ok(v)
}
pub fn hexid(v: &str, len: usize) -> Result<&str> {
    require(
        v.len() == len
            && v.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "invalid identifier",
    )?;
    Ok(v)
}
pub fn public(v: &str) -> Result<&str> {
    valid("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI[A-Za-z0-9+/]{43}", v)?;
    Ok(v)
}
pub fn endpoint(v: &str) -> Result<&str> {
    valid("[A-Za-z0-9_][A-Za-z0-9_-]*@[a-zA-Z0-9][a-zA-Z0-9.-]*", v)?;
    Ok(v.split_once('@').unwrap().1)
}
pub fn validate_trust(t: &Value) -> Result<()> {
    fields(t, "host storage pin23 pin22 signer vault")?;
    name(s(&t["host"])?)?;
    endpoint(s(&t["storage"])?)?;
    valid("[a-z0-9]{26}", s(&t["vault"])?)?;
    for k in ["signer", "pin23"] {
        public(s(&t[k])?)?;
    }
    valid(
        "(ssh-ed25519|ssh-rsa) [A-Za-z0-9+/=]{68,1024}",
        s(&t["pin22"])?,
    )
}
pub fn validate_request(r: &Value, t: &Value, service: &str) -> Result<()> {
    fields(
        r,
        "v trust name id writer revision image kind source operation challenge expires existing",
    )?;
    require(
        r["v"].as_u64() == Some(1) && r["trust"] == *t && name(s(&r["name"])?)? == service,
        "wrong profile, protocol or service",
    )?;
    hexid(s(&r["id"])?, 32)?;
    public(s(&r["writer"])?)?;
    require(
        !t.as_object()
            .ok_or("invalid trust")?
            .values()
            .any(|x| *x == r["writer"]),
        "writer identity reused",
    )?;
    name(s(&r["kind"])?)?;
    valid("[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+", s(&r["source"])?)?;
    valid("[a-f0-9]{40}|[a-f0-9]{64}", s(&r["revision"])?)?;
    for k in ["image", "operation", "challenge", "existing"] {
        if k != "existing" || !r[k].is_null() {
            hexid(s(&r[k])?, 64)?;
        }
    }
    num(&r["expires"])?;
    Ok(())
}
pub fn now() -> i64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn lifetime(r: &Value) -> i64 {
    if r["existing"].is_null() {
        1800
    } else {
        86400
    }
}
pub fn fresh(r: &Value) -> Result<()> {
    require(
        (1..=lifetime(r) + 60).contains(&num(&r["expires"])?.saturating_sub(now())),
        "enrollment expired. Restart the wizard",
    )
}
pub fn basename(r: &Value) -> Result<String> {
    Ok(format!(
        "{}-{}",
        name(s(&r["name"])?)?,
        &hexid(s(&r["id"])?, 32)?[..12]
    ))
}
pub fn url(r: &Value) -> Result<String> {
    Ok(format!(
        "ssh://{}:23/./borg/{}",
        s(&r["trust"]["storage"])?,
        basename(r)?
    ))
}
pub fn probe(r: &Value) -> Result<String> {
    Ok(format!("enroll-{}", hexid(s(&r["operation"])?, 64)?))
}
pub fn payload(r: &Value) -> Result<Vec<u8>> {
    Ok(Sha256::digest(format!("enroll-v1/{}", s(&r["operation"])?)).to_vec())
}
pub fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub fn random(bytes: usize) -> Result<String> {
    let mut data = vec![0; bytes];
    fs::File::open("/dev/urandom")?.read_exact(&mut data)?;
    Ok(data.iter().map(|b| format!("{b:02x}")).collect())
}
pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    for c in v.to_string().chars() {
        if c < '\u{7f}' {
            out.push(c as u8)
        } else {
            for x in c.encode_utf16(&mut [0; 2]) {
                write!(&mut out, "\\u{x:04x}").unwrap();
            }
        }
    }
    out
}
pub fn decode(data: impl AsRef<[u8]>) -> Result<Value> {
    // Value alone silently keeps the last duplicate. Reject ambiguous records at
    // every nesting level, including formatted profiles and persisted receipts.
    serde_json::from_slice::<Unique>(data.as_ref())
        .map(|v| v.0)
        .map_err(|_| "invalid JSON".into())
}
pub fn receive(reader: &mut impl BufRead) -> Result<Value> {
    let mut bytes = Vec::new();
    reader
        .take(LIMIT as u64 + 1)
        .read_until(b'\n', &mut bytes)?;
    require(
        bytes.len() <= LIMIT && bytes.pop() == Some(b'\n'),
        "interrupted or oversized message",
    )?;
    let v = decode(&bytes)?;
    require(encode(&v) == bytes, "noncanonical message")?;
    Ok(v)
}
pub fn send(w: &mut impl Write, v: &Value) -> Result<()> {
    let b = encode(v);
    require(b.len() < LIMIT, "message too large")?;
    w.write_all(&b)?;
    w.write_all(b"\n")?;
    w.flush()?;
    Ok(())
}
pub fn save(path: &Path, v: &Value) -> Result<()> {
    let dir = path.parent().ok_or("missing state directory")?;
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    f.write_all(&encode(v))?;
    f.as_file().sync_all()?;
    f.persist(path)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}
pub fn prompt(q: &str) -> Result<String> {
    print!("{q}");
    io::stdout().flush()?;
    let mut a = String::new();
    require(io::stdin().read_line(&mut a)? > 0, "Cancelled.")?;
    Ok(a.trim().to_owned())
}
pub fn approve(q: &str) -> Result<()> {
    require(
        matches!(
            prompt(&format!("{q} [y/N] > "))?.to_lowercase().as_str(),
            "y" | "yes"
        ),
        "Cancelled.",
    )
}

pub fn capture(
    cmd: &mut Command,
    input: &[u8],
    limit: usize,
    seconds: u64,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input));
        let reader = scope.spawn(move || {
            let mut b = vec![];
            stdout.take(limit as u64 + 1).read_to_end(&mut b).map(|_| b)
        });
        let errors = scope.spawn(move || {
            let mut b = vec![];
            stderr.take(LIMIT as u64 + 1).read_to_end(&mut b).map(|_| b)
        });
        let start = std::time::Instant::now();
        loop {
            if writer.is_finished() && reader.is_finished() && errors.is_finished() {
                if let Some(status) = child.try_wait()? {
                    let output = reader.join().map_err(|_| "reader failed")??;
                    let err = errors.join().map_err(|_| "diagnostics failed")??;
                    require(
                        output.len() <= limit && err.len() <= LIMIT,
                        "subprocess output too large",
                    )?;
                    if status.success() {
                        writer.join().map_err(|_| "writer failed")??;
                    }
                    return Ok((status.code().unwrap_or(-1), output, err));
                }
            }
            if start.elapsed() >= Duration::from_secs(seconds) {
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                return Err("subprocess timed out".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })
}
pub fn run(cmd: &mut Command, input: &[u8]) -> Result<Vec<u8>> {
    let (code, out, _) = capture(cmd, input, LARGE, 120)?;
    require(
        code == 0,
        &format!(
            "{} operation failed",
            Path::new(cmd.get_program())
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        ),
    )?;
    Ok(out)
}
pub fn text(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| "invalid text response".into())
}
pub fn signed(purpose: &str, body: &Value, key: &Path) -> Result<Value> {
    let msg = json!({"purpose":purpose,"body":body});
    let sig = text(run(
        Command::new("ssh-keygen")
            .args(["-Y", "sign", "-n", NS, "-f"])
            .arg(key)
            .arg("-"),
        &encode(&msg),
    )?)?;
    Ok(json!({"message":msg,"signature":sig}))
}
pub fn verify(envelope: &Value, purpose: &str, signer: &str) -> Result<Value> {
    fields(envelope, "message signature")?;
    let msg = &envelope["message"];
    fields(msg, "purpose body")?;
    require(msg["purpose"] == purpose, "wrong signature purpose")?;
    let dir = tempfile::tempdir()?;
    let allowed = dir.path().join("allowed");
    let signature = dir.path().join("sig");
    fs::write(&allowed, format!("administrator {}\n", public(signer)?))?;
    fs::write(&signature, s(&envelope["signature"])?)?;
    run(
        Command::new("ssh-keygen")
            .args(["-Y", "verify", "-f"])
            .arg(allowed)
            .args(["-I", "administrator", "-n", NS, "-s"])
            .arg(signature),
        &encode(msg),
    )?;
    Ok(msg["body"].clone())
}
pub fn receipt(envelope: &Value, trust: &Value, service: &str) -> Result<Value> {
    let b = verify(envelope, "receipt", s(&trust["signer"])?)?;
    fields(
        &b,
        "request repository archive before after item issued recipient",
    )?;
    let r = &b["request"];
    validate_request(r, trust, service)?;
    valid("age1pq1[a-z0-9]{1952}", s(&b["recipient"])?)?;
    hexid(s(&b["repository"])?, 64)?;
    require(
        r["existing"].is_null() || r["existing"] == b["repository"],
        "adoption identity mismatch",
    )?;
    hexid(s(&b["archive"])?, 64)?;
    valid("[a-z0-9]{26}", s(&b["item"])?)?;
    let issued = num(&b["issued"])?;
    let expires = num(&r["expires"])?;
    let before = num(&b["before"])?;
    require(
        before >= -1
            && before < num(&b["after"])?
            && issued <= expires
            && issued >= expires.saturating_sub(lifetime(r) + 60),
        "invalid transaction or receipt time",
    )?;
    Ok(b)
}
pub fn ssh(key: &Path, pins: &Path, port: u16, agent: bool) -> Vec<String> {
    let mut a = vec![
        "ssh".into(),
        "-F".into(),
        "/dev/null".into(),
        "-T".into(),
        "-p".into(),
        port.to_string(),
        "-i".into(),
        key.display().to_string(),
        "-oIdentitiesOnly=yes".into(),
        "-oBatchMode=yes".into(),
        "-oStrictHostKeyChecking=yes".into(),
        format!("-oUserKnownHostsFile={}", pins.display()),
    ];
    a.extend(
        [
            "-oGlobalKnownHostsFile=/dev/null",
            "-oForwardAgent=no",
            "-oClearAllForwardings=yes",
            "-oControlMaster=no",
            "-oControlPath=none",
            "-oUpdateHostKeys=no",
            "-oConnectTimeout=12",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
        ]
        .map(str::to_owned),
    );
    if !agent {
        a.push("-oIdentityAgent=none".into())
    }
    a
}
pub fn command(argv: &[String]) -> Command {
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..]);
    c
}
pub fn known(t: &Value, port: u16) -> Result<String> {
    let host = endpoint(s(&t["storage"])?)?;
    let addr = if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    };
    Ok(format!("{addr} {}\n", s(&t[format!("pin{port}")])?))
}
pub fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ")
}
pub struct Borg<'a> {
    pub base: &'a Path,
    pub transport: &'a [String],
    pub password: &'a str,
}
impl Borg<'_> {
    pub fn call(&self, args: &[&str], data: &[u8]) -> Result<Vec<u8>> {
        self.invoke("borg", args, data, LARGE, 600)
    }
    pub fn invoke(
        &self,
        exe: &str,
        args: &[&str],
        data: &[u8],
        limit: usize,
        timeout: u64,
    ) -> Result<Vec<u8>> {
        use std::os::unix::net::UnixStream;
        let (r, mut w) = UnixStream::pair()?;
        writeln!(w, "{}", hexid(self.password, 64)?)?;
        drop(w);
        let fd = r.as_raw_fd();
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.base)
            .env("BORG_BASE_DIR", self.base)
            .env("BORG_PASSPHRASE_FD", fd.to_string())
            .env("LANG", "C")
            .env("BORG_REMOTE_PATH", "borg-1.4");
        if !self.transport.is_empty() {
            cmd.env("BORG_RSH", shell_join(self.transport));
            if !self.transport.iter().any(|v| v == "-oIdentityAgent=none") {
                if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK") {
                    cmd.env("SSH_AUTH_SOCK", sock);
                }
            }
        }
        // Only the intended child inherits the password descriptor.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let (code, out, _) = capture(&mut cmd, data, limit, timeout)?;
        require(
            code == 0,
            &format!("Borg {} operation failed", args.first().unwrap_or(&"")),
        )?;
        Ok(out)
    }
    pub fn inventory(
        &self,
        target: &str,
        expected: Option<&str>,
    ) -> Result<(String, std::collections::BTreeMap<String, String>)> {
        let info = decode(self.call(&["list", "--json", "--consider-checkpoints", target], b"")?)?;
        let id = hexid(s(&info["repository"]["id"])?, 64)?;
        require(
            expected.is_none_or(|v| v == id),
            "repository identity mismatch",
        )?;
        let mut archives = std::collections::BTreeMap::new();
        for a in list(&info["archives"])? {
            require(
                archives
                    .insert(
                        s(&a["name"])?.to_owned(),
                        hexid(s(&a["id"])?, 64)?.to_owned(),
                    )
                    .is_none(),
                "ambiguous archive names",
            )?;
        }
        Ok((id.to_owned(), archives))
    }
}

struct Unique(Value);
impl<'de> serde::Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};
        struct Strict;
        impl<'de> Visitor<'de> for Strict {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("unambiguous JSON")
            }
            fn visit_unit<E: Error>(self) -> std::result::Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_bool<E: Error>(self, v: bool) -> std::result::Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_i64<E: Error>(self, v: i64) -> std::result::Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_u64<E: Error>(self, v: u64) -> std::result::Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_f64<E: Error>(self, v: f64) -> std::result::Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_str<E: Error>(self, v: &str) -> std::result::Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Unique, A::Error> {
                let mut out = Vec::new();
                while let Some(Unique(v)) = seq.next_element()? {
                    out.push(v)
                }
                Ok(Unique(Value::Array(out)))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Unique, A::Error> {
                let mut out = serde_json::Map::new();
                while let Some((k, Unique(v))) = map.next_entry::<String, Unique>()? {
                    if out.insert(k, v).is_some() {
                        return Err(A::Error::custom("duplicate field"));
                    }
                }
                Ok(Unique(Value::Object(out)))
            }
        }
        d.deserialize_any(Strict)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_frames_and_legacy_encoding() -> Result<()> {
        let record = json!({"z":"🚀","a":["ü",true,1,null]});
        assert_eq!(
            encode(&record),
            br#"{"a":["\u00fc",true,1,null],"z":"\ud83d\ude80"}"#
        );
        let mut stream = vec![];
        send(&mut stream, &record)?;
        assert_eq!(receive(&mut &stream[..])?, record);
        assert!(decode(br#"{"k":[{"v":1,"\u0076":2}]}"#).is_err());
        for mut data in [
            &b"{\"v\":1,\"v\":1}\n"[..],
            b"{\"x\": 3}\n",
            b"{}",
            &vec![b'a'; LIMIT + 1],
        ] {
            assert!(receive(&mut data).is_err())
        }
        Ok(())
    }
    #[test]
    fn receipt_binds_trust_service_and_advance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = dir.path().join("sign");
        run(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&key),
            &[],
        )?;
        let signer = fs::read_to_string(key.with_extension("pub"))?
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let trust = json!({"host":"lab","storage":"box@fixture","pin23":signer,"pin22":signer,"signer":signer,"vault":"v".repeat(26)});
        validate_trust(&trust)?;
        let h = "b".repeat(64);
        let req = json!({"v":1,"trust":trust,"name":"app","id":"1".repeat(32),"writer":format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}","A".repeat(43)),"kind":"test","source":"lab/app","revision":h,"operation":h,"challenge":h,"image":h,"expires":now()+300,"existing":null});
        let body = json!({"request":req,"repository":h,"archive":h,"before":2,"after":3,"item":"i".repeat(26),"issued":now(),"recipient":format!("age1pq1{}","a".repeat(1952))});
        let mut envelope = signed("receipt", &body, &key)?;
        assert_eq!(receipt(&envelope, &trust, "app")?, body);
        assert!(verify(&envelope, "authorize", &signer).is_err());
        assert!(receipt(&envelope, &trust, "other").is_err());
        envelope["message"]["body"]["archive"] = json!("9".repeat(64));
        assert!(receipt(&envelope, &trust, "app").is_err());
        let mut stale = body;
        stale["after"] = json!(2);
        assert!(receipt(&signed("receipt", &stale, &key)?, &trust, "app").is_err());
        for (field, val) in [
            ("v", json!(true)),
            ("id", json!("../x")),
            ("extra", json!(true)),
            ("writer", json!(signer)),
            ("source", json!("/tmp/x")),
        ] {
            let mut bad = req.clone();
            bad[field] = val;
            assert!(validate_request(&bad, &trust, "app").is_err())
        }
        Ok(())
    }
}
