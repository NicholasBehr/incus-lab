//! Privileged half of a single operator-approved host session.
use crate::protocol::*;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use zeroize::Zeroizing;
mod enrollment;
mod socket;
mod supervisor;
pub use socket::{bbr, relay};
use socket::{bind, console, Session};
pub use supervisor::supervise;

struct Host {
    directory: PathBuf,
    context: Value,
    writer: String,
}

fn ensure(path: &Path, value: &str) -> Result<()> {
    match fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut f) => {
            f.write_all(value.as_bytes())?;
            f.sync_all()?;
            fs::File::open(path.parent().ok_or("missing credential directory")?)?.sync_all()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let meta = path.symlink_metadata()?;
    require(
        meta.is_file() && meta.nlink() == 1 && *Zeroizing::new(fs::read(path)?) == value.as_bytes(),
        "reserved credential changed",
    )
}

fn announce(message: &Value) {
    if console() {
        eprintln!("BACKUP/1 challenge {}", digest(encode(message)))
    }
}

impl Host {
    fn trust(&self) -> &Value {
        &self.context["trust"]
    }
    fn service(&self) -> Result<&str> {
        name(s(&self.context["name"])?)
    }
    fn signer(&self) -> Result<&str> {
        s(&self.trust()["signer"])
    }
    fn transport(&self) -> Vec<String> {
        ssh(
            &self.directory.join("ssh-key"),
            &self.directory.join("known-hosts"),
            23,
            false,
        )
    }

    fn check_saved(&self) -> Result<Value> {
        let dir = &self.directory;
        let envelope = decode(fs::read(dir.join("receipt.json"))?)?;
        let body = receipt(&envelope, self.trust(), self.service()?)?;
        let req = &body["request"];
        require(
            req["writer"] == self.writer
                && req["id"] == self.context["id"]
                && req["operation"] == fs::read_to_string(dir.join("operation"))?
                && body["repository"] == fs::read_to_string(dir.join("repository-id"))?
                && (self.context["existing"].is_null()
                    || self.context["existing"] == body["repository"]),
            "receipt disagrees with enrollment",
        )?;
        Ok(body)
    }

    fn release(&self) -> Result<Option<Value>> {
        let path = self.directory.join("last-maintenance.json");
        if !path.try_exists()? {
            return Ok(None);
        }
        let body = verify(
            &decode(fs::read(path)?)?,
            "maintenance-release",
            self.signer()?,
        )?;
        let hello = &body["challenge"];
        require(
            hello["service"] == self.context["id"]
                && hello["trust"] == *self.trust()
                && hello["repository"] == self.context["existing"]
                && hello["writer"] == self.writer,
            "wrong maintenance receipt",
        )?;
        hexid(s(&body["evidence"])?, 64)?;
        Ok(Some(body))
    }

    fn maintenance(&self, stream: &mut Session, mode: &str) -> Result<()> {
        let mut challenge = json!({"mode":mode,"service":self.context["id"],"repository":self.context["existing"],
            "writer":self.writer,"nonce":random(32)?,"trust":self.trust()});
        if let Some(previous) = self.release()? {
            challenge["previous"] = previous["evidence"].clone()
        }
        if console() {
            challenge["expires"] = json!(now() + 86400);
            announce(&challenge);
        } else {
            eprintln!(
                "Verify maintenance code {}",
                &digest(encode(&challenge))[..16]
            );
        }
        send(stream.get_mut(), &challenge)?;
        let envelope = receive(stream)?;
        let body = verify(&envelope, "maintenance-release", self.signer()?)?;
        fields(
            &body,
            if body.get("policy").is_some() {
                "challenge evidence policy"
            } else {
                "challenge evidence"
            },
        )?;
        if let Some(expires) = challenge.get("expires") {
            require(now() < num(expires)?, "maintenance session expired")?
        }
        require(body["challenge"] == challenge, "wrong maintenance session")?;
        hexid(s(&body["evidence"])?, 64)?;
        save(&self.directory.join("last-maintenance.json"), &envelope)?;
        send(stream.get_mut(), &json!({"released":body["evidence"]}))
    }

    fn denied(&self, port: u16, pins: &Path) -> Result<()> {
        ensure(pins, &known(self.trust(), port)?)?;
        let transport = ssh(&self.directory.join("ssh-key"), pins, port, false);
        let (code, _, err) = capture(
            command(&transport).args([s(&self.trust()["storage"])?, "pwd"]),
            b"",
            LIMIT,
            25,
        )?;
        require(
            code == 255 && String::from_utf8_lossy(&err).contains("Permission denied ("),
            &format!("expected explicit writer authentication denial on pinned port {port}"),
        )
    }

    fn dispatch(&self, mode: &str) -> Result<()> {
        let dir = &self.directory;
        let pins = dir.join("known-hosts");
        match mode {
            "prune-policy" => {
                self.check_saved()?;
                let body = self
                    .release()?
                    .ok_or("No signed removal review. Run backup-guests maintenance audit.")?;
                println!("{}", prune_policy(&body)?);
                Ok(())
            }
            "audit" | "revoked" | "compact" | "deny" => {
                self.check_saved()?;
                if matches!(mode, "revoked" | "deny") {
                    self.denied(22, &dir.join("maintenance-port22"))?;
                    self.denied(23, &pins)?;
                    if mode == "deny" {
                        return Ok(());
                    }
                }
                self.maintenance(&mut bind(self.service()?, 86400)?, mode)
            }
            "verify" => {
                require(
                    fs::read_to_string(pins)? == known(self.trust(), 23)?,
                    "SSH host pin changed",
                )?;
                self.check_saved()?;
                Ok(())
            }
            "start" | "recover" | "rotate" => {
                ensure(&pins, &known(self.trust(), 23)?)?;
                ensure(&dir.join("initialization"), s(&self.trust()["storage"])?)?;
                let operation = dir.join("operation");
                if !operation.try_exists()? {
                    ensure(&operation, &random(32)?)?
                }
                let repo = if mode == "start" {
                    self.enroll()?
                } else {
                    self.recover(mode == "rotate")?
                };
                println!("{repo}");
                Ok(())
            }
            _ => Err("invalid mode".into()),
        }
    }
}

fn prune_policy(body: &Value) -> Result<&Value> {
    require(
        body["challenge"]["mode"] == "audit" && body.get("policy").is_some(),
        "No signed removal review. Run backup-guests maintenance audit.",
    )?;
    let policy = &body["policy"];
    fields(policy, "remove hold expires")?;
    let held = list(&policy["hold"])?
        .iter()
        .map(|v| hexid(s(v)?, 64))
        .collect::<Result<std::collections::HashSet<_>>>()?;
    require(
        now() < num(&policy["expires"])?,
        "Expired audit. Renew the signed review.",
    )?;
    for id in list(&policy["remove"])? {
        require(
            !held.contains(hexid(s(id)?, 64)?),
            "Recovery hold. Renew the signed review.",
        )?;
    }
    Ok(&policy["remove"])
}

pub fn main(args: &[String]) -> Result<()> {
    if let [mode, count, rest @ ..] = args {
        if mode == "--isolation-ssh" {
            return enrollment::isolation_ssh(count.parse()?, rest);
        }
    }
    let [mode] = args else {
        return Err("expected one host command".into());
    };
    let mut bytes = Vec::new();
    io::stdin().take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    require(bytes.len() <= LIMIT, "oversized enrollment context")?;
    let mut context = decode(bytes)?;
    validate_trust(&context["trust"])?;
    name(s(&context["name"])?)?;
    let mut directory =
        Path::new("/var/lib/incus-backup-credentials").join(hexid(s(&context["id"])?, 32)?);
    if let Some(generation) = context
        .as_object_mut()
        .ok_or("invalid context")?
        .remove("generation")
    {
        directory.push(hexid(s(&generation)?, 32)?)
    } else {
        require(
            !matches!(mode.as_str(), "recover" | "rotate"),
            "missing replacement writer generation",
        )?
    }
    let writer = text(run(
        Command::new("ssh-keygen")
            .args(["-y", "-f"])
            .arg(directory.join("ssh-key")),
        b"",
    )?)?
    .split_whitespace()
    .take(2)
    .collect::<Vec<_>>()
    .join(" ");
    public(&writer)?;
    Host {
        directory,
        context,
        writer,
    }
    .dispatch(mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reserved_credentials_never_overwrite_or_follow_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("key");
        ensure(&path, "a")?;
        ensure(&path, "a")?;
        assert!(ensure(&path, "b").is_err());
        assert_eq!(fs::read_to_string(&path)?, "a");
        let link = dir.path().join("alias");
        std::os::unix::fs::symlink(path, &link)?;
        assert!(ensure(&link, "a").is_err());
        Ok(())
    }
    #[test]
    fn prune_requires_current_audit_and_no_holds() -> Result<()> {
        let id = "a".repeat(64);
        let mut body = json!({"challenge":{"mode":"audit"},"policy":{"remove":[id],"hold":[],"expires":now()+60}});
        assert_eq!(prune_policy(&body)?, &json!([id]));
        body["policy"]["hold"] = json!([id]);
        assert!(prune_policy(&body).is_err());
        body["policy"]["hold"] = json!([]);
        body["policy"]["expires"] = json!(now() - 1);
        assert!(prune_policy(&body).is_err());
        body["policy"]["expires"] = json!(now() + 60);
        body["challenge"]["mode"] = json!("compact");
        assert!(prune_policy(&body).is_err());
        Ok(())
    }
    #[test]
    fn signed_maintenance_rejects_replay_and_writer_substitution() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let signer = dir.path().join("signer");
        run(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-C", "", "-N", "", "-f"])
                .arg(&signer),
            b"",
        )?;
        let public_key = fs::read_to_string(signer.with_extension("pub"))?;
        let mut host = Host {
            directory: dir.path().into(),
            context: json!({"id":random(16)?,"existing":random(32)?,"trust":{"signer":public_key.trim()}}),
            writer: "test-writer".into(),
        };
        let evidence = random(32)?;
        for replay in [false, true] {
            let (left, right) = std::os::unix::net::UnixStream::pair()?;
            for socket in [&left, &right] {
                socket.set_read_timeout(Some(Duration::from_secs(5)))?;
            }
            std::thread::scope(|scope| -> Result<()> {
                let job = scope.spawn(|| host.maintenance(&mut Session::new(left), "audit"));
                let mut client = Session::new(right);
                let challenge = receive(&mut client)?;
                if replay {
                    assert_eq!(challenge["previous"], evidence);
                    let saved = decode(fs::read(dir.path().join("last-maintenance.json"))?)?;
                    send(client.get_mut(), &saved)?;
                    assert!(job.join().unwrap().is_err());
                } else {
                    let envelope = signed(
                        "maintenance-release",
                        &json!({"challenge":challenge,"evidence":evidence}),
                        &signer,
                    )?;
                    send(client.get_mut(), &envelope)?;
                    assert_eq!(receive(&mut client)?["released"], evidence);
                    job.join().unwrap()?;
                }
                Ok(())
            })?;
        }
        assert_eq!(host.release()?.unwrap()["evidence"], evidence);
        host.writer = "different-writer".into();
        assert!(host.release().is_err());
        Ok(())
    }
}
