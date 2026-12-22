use super::*;
use std::{collections::BTreeMap, os::unix::process::CommandExt};

// Borg appends its own SSH options and remote command. Pass only the fixed,
// host-generated probe argv to SSH so each requested subsystem is exercised.
pub(super) fn isolation_ssh(count: usize, args: &[String]) -> Result<()> {
    require(
        count >= 2 && count <= args.len() && args[0] == "ssh",
        "invalid isolation probe",
    )?;
    Err(command(&args[..count]).exec().into())
}

fn isolated(kind: &str, code: i32, err: &str) -> bool {
    let denied = err
        .lines()
        .any(|line| line == "Repository path not allowed: /home/borg");
    let forced = kind != "Borg"
        && (err.contains("borg: error: argument <command>: invalid choice:")
            || err.starts_with("Got unexpected RPC data format from server:\nusage: borg "));
    code > 0 && (denied || forced)
}

type Catalog = BTreeMap<String, String>;

impl Host {
    fn restricted_checks(&self) -> Result<()> {
        let work = tempfile::tempdir()?;
        self.denied(22, &work.path().join("port22"))?;
        let target = s(&self.trust()["storage"])?;
        for (kind, remote) in [
            ("Borg", vec![target, "borg-1.4 serve"]),
            ("shell", vec![target, "pwd"]),
            ("SCP", vec![target, "scp -f ."]),
            ("SFTP", vec!["-s", target, "sftp"]),
        ] {
            let mut fixed = self.transport();
            fixed.extend(remote.into_iter().map(str::to_owned));
            let mut shim = vec![
                std::env::current_exe()?.display().to_string(),
                "--isolation-ssh".into(),
                fixed.len().to_string(),
            ];
            shim.extend(fixed);
            let (code, _, err) = capture(
                Command::new("borg")
                    .args(["version", &format!("ssh://{target}:23/./borg")])
                    .env_clear()
                    .env("PATH", std::env::var_os("PATH").ok_or("missing PATH")?)
                    .env("HOME", work.path())
                    .env("LANG", "C")
                    .env("BORG_RSH", shell_join(&shim)),
                b"",
                LIMIT,
                35,
            )?;
            require(
                isolated(kind, code, &String::from_utf8_lossy(&err)),
                &format!("{kind} isolation unconfirmed"),
            )?;
        }
        Ok(())
    }

    fn challenge(&self, expires: i64) -> Result<Value> {
        let mut hello = self.context.clone();
        hello["writer"] = json!(self.writer);
        hello["operation"] = json!(fs::read_to_string(self.directory.join("operation"))?);
        hello["challenge"] = json!(random(32)?);
        hello["expires"] = json!(now() + expires);
        Ok(hello)
    }

    pub(super) fn enroll(&self) -> Result<String> {
        let password = self.directory.join("passphrase");
        if !password.try_exists()? {
            require(
                self.context["existing"].is_null(),
                "missing existing credentials",
            )?;
            let mut secret = Zeroizing::new(random(32)?);
            secret.push('\n');
            ensure(&password, &secret)?;
        }
        let password = Zeroizing::new(fs::read_to_string(password)?);
        let call = Borg {
            base: &self.directory.join("enrollment-cache"),
            transport: &self.transport(),
            password: hexid(password.trim(), 64)?,
        };
        if self.directory.join("receipt.json").try_exists()? {
            let body = self.check_saved()?;
            let req = &body["request"];
            if self.context["existing"].is_null() {
                require(
                    req["existing"].is_null()
                        && req["revision"] == self.context["revision"]
                        && req["image"] == self.context["image"],
                    "pending deployment changed",
                )?;
                cleanup(&call, &body, true)?;
            }
            return Ok(s(&body["repository"])?.to_owned());
        }
        let mut req = self.challenge(lifetime(&self.context))?;
        req["v"] = json!(1);
        validate_request(&req, self.trust(), self.service()?)?;
        self.exchange(&mut bind(self.service()?, 1900)?, &req, &call)
    }

    fn prepare(&self, call: &Borg<'_>, req: &Value, observed: &Value) -> Result<(String, Catalog)> {
        let target = url(req)?;
        let saved = self.directory.join("repository-id");
        let intent = self.directory.join("initializing.json");
        let existing = &req["existing"];
        if !existing.is_null() {
            require(observed == existing, "existing repository changed")?;
            ensure(&saved, s(existing)?)?;
        } else if !saved.try_exists()? {
            if observed.is_null() {
                save(&intent, &req["operation"])?;
                call.call(&["init", "--encryption=repokey-blake2", &target], b"")?;
            } else {
                require(
                    intent.try_exists()? && decode(fs::read(&intent)?)? == req["operation"],
                    "refusing an existing repository without initialization intent",
                )?;
            }
            let (repository, catalog) = call.inventory(&target, observed.as_str())?;
            require(catalog.is_empty(), "repository is not empty")?;
            ensure(&saved, &repository)?;
        }
        let repository = fs::read_to_string(saved)?;
        hexid(&repository, 64)?;
        require(
            observed.is_null() || *observed == repository,
            "observed repository changed",
        )?;
        let (_, initial) = call.inventory(&target, Some(&repository))?;
        require(
            !existing.is_null()
                || initial.is_empty()
                || (initial.len() == 1 && initial.contains_key(&probe(req)?)),
            "unexpected enrollment inventory",
        )?;
        let version = call.call(&["version", &target], b"")?;
        require(
            version.starts_with(b"1.4.5 / 1.4."),
            "expected Borg 1.4 server",
        )?;
        Ok((repository, initial))
    }

    fn make_archive(
        &self,
        call: &Borg<'_>,
        req: &Value,
        repo: &str,
        initial: &Catalog,
    ) -> Result<(String, String)> {
        let target = url(req)?;
        if req["existing"].is_null() {
            let archive = probe(req)?;
            if initial.is_empty() {
                call.call(
                    &[
                        "create",
                        "--stdin-name",
                        "probe",
                        &format!("{target}::{archive}"),
                        "-",
                    ],
                    &payload(req)?,
                )?;
            }
            let (_, current) = call.inventory(&target, Some(repo))?;
            require(current.len() == 1, "unexpected probe inventory")?;
            let id = current.get(&archive).ok_or("missing enrollment probe")?;
            return Ok((archive, id.clone()));
        }
        // An adoption backup owns the lifecycle lock and may run beyond the
        // approval deadline. Let the runner finish, then recheck freshness.
        let completed =
            Command::new(std::env::var_os("BACKUP_ENROLL_RUNNER").ok_or("missing backup runner")?)
                .args(["run", self.service()?, "--yes"])
                .stdin(Stdio::null())
                .stdout(io::stderr())
                .status()?;
        require(completed.success(), "adoption backup failed")?;
        let (_, current) = call.inventory(&target, Some(repo))?;
        let prefix = format!(
            "{}--prod--{}--backup-guests-",
            s(&self.trust()["host"])?,
            self.service()?
        );
        let mut added = current
            .into_iter()
            .filter(|(key, _)| key.starts_with(&prefix) && !initial.contains_key(key));
        let archive = added.next().ok_or("missing new recovery point")?;
        require(
            added.next().is_none(),
            "expected one new normal recovery point",
        )?;
        Ok(archive)
    }

    fn exchange(&self, stream: &mut Session, req: &Value, call: &Borg<'_>) -> Result<String> {
        announce(req);
        send(stream.get_mut(), req)?;
        let approval = verify(&receive(stream)?, "authorize", self.signer()?)?;
        fields(&approval, "request observed")?;
        require(approval["request"] == *req, "wrong authorization challenge")?;
        fresh(req)?;
        if !approval["observed"].is_null() {
            hexid(s(&approval["observed"])?, 64)?;
        }
        self.restricted_checks()?;
        let (repo, initial) = self.prepare(call, req, &approval["observed"])?;
        let new = req["existing"].is_null();
        send(
            stream.get_mut(),
            &json!({"repository":repo,"pending":new&&!initial.is_empty()}),
        )?;
        let baseline = verify(&receive(stream)?, "baseline", self.signer()?)?;
        fields(&baseline, "request repository before recipient")?;
        let recipient = s(&baseline["recipient"])?;
        valid("age1pq1[a-z0-9]{1952}", recipient)?;
        require(
            baseline["request"] == *req
                && baseline["repository"] == repo
                && baseline["before"].is_i64(),
            "incorrect transaction baseline",
        )?;
        fresh(req)?;
        let (archive, id) = self.make_archive(call, req, &repo, &initial)?;
        fresh(req)?;
        let exported = Zeroizing::new(text(call.call(&["key", "export", &url(req)?, "-"], b"")?)?);
        require(
            exported.starts_with(&format!("BORG_KEY {repo}\n")),
            "wrong recovery key",
        )?;
        #[derive(serde::Serialize)]
        struct Material<'a> {
            archive: &'a str,
            archive_id: &'a str,
            key: &'a str,
            password: &'a str,
        }
        let material = Zeroizing::new(serde_json::to_vec(&Material {
            archive: &archive,
            archive_id: &id,
            key: &exported,
            password: call.password,
        })?);
        let ciphertext = text(run(
            Command::new("age").args(["-a", "-r", recipient]),
            &material,
        )?)?;
        send(stream.get_mut(), &json!({"ciphertext":ciphertext}))?;
        let envelope = receive(stream)?;
        let body = receipt(&envelope, self.trust(), self.service()?)?;
        fresh(req)?;
        require(
            body["request"] == *req
                && body["recipient"] == recipient
                && body["repository"] == repo
                && body["archive"] == id
                && body["before"] == baseline["before"]
                && num(&body["issued"])? <= now() + 60,
            "wrong receipt challenge or evidence",
        )?;
        // Persist the signed archive identity before any logical deletion.
        save(&self.directory.join("receipt.json"), &envelope)?;
        if new {
            cleanup(call, &body, true)?
        }
        send(stream.get_mut(), &json!({"verified":repo}))?;
        Ok(repo)
    }

    pub(super) fn recover(&self, rotate: bool) -> Result<String> {
        let repo = hexid(s(&self.context["existing"])?, 64)?;
        let mut stream = None;
        let body = if self.directory.join("receipt.json").try_exists()? {
            let body = self.check_saved()?;
            require(
                body["request"]["existing"] == repo,
                "wrong recovery repository",
            )?;
            body
        } else {
            let mut session = bind(self.service()?, 1900)?;
            let body = self.bootstrap(&mut session, rotate)?;
            stream = Some(session);
            body
        };
        let secret = Zeroizing::new(fs::read_to_string(self.directory.join("passphrase"))?);
        let call = Borg {
            base: &self.directory.join("enrollment-cache"),
            transport: &self.transport(),
            password: hexid(secret.trim(), 64)?,
        };
        cleanup(&call, &body, false)?;
        if let Some(mut session) = stream {
            send(session.get_mut(), &json!({"verified":repo}))?
        }
        Ok(repo.to_owned())
    }

    fn bootstrap(&self, stream: &mut Session, rotate: bool) -> Result<Value> {
        let identity = Zeroizing::new(run(&mut Command::new("age-keygen"), b"")?);
        let recipient = text(run(Command::new("age-keygen").arg("-y"), &identity)?)?;
        let recipient = recipient.trim();
        let base = self.challenge(1800)?;
        let mut hello = base.clone();
        hello["recipient"] = json!(recipient);
        if rotate {
            hello["rotation"] = json!(true)
        }
        if console() {
            announce(&hello)
        } else {
            eprintln!(
                "Compare on your trusted workstation. Recovery code {}",
                &digest(encode(&hello))[..16]
            );
        }
        send(stream.get_mut(), &hello)?;
        let purpose = if rotate {
            "writer-rotation"
        } else {
            "bootstrap"
        };
        let approval = verify(&receive(stream)?, purpose, self.signer()?)?;
        fields(&approval, "request recipient ciphertext point point_id")?;
        let req = &approval["request"];
        validate_request(req, self.trust(), self.service()?)?;
        fresh(req)?;
        require(
            approval["recipient"] == recipient
                && base
                    .as_object()
                    .ok_or("invalid challenge")?
                    .iter()
                    .all(|(key, v)| req[key] == *v),
            "wrong recovery challenge",
        )?;
        self.restricted_checks()?;
        let mut packet = tempfile::NamedTempFile::new()?;
        packet.write_all(s(&approval["ciphertext"])?.as_bytes())?;
        let mut secret = Zeroizing::new(text(run(
            Command::new("age")
                .args(["-d", "-i", "-"])
                .arg(packet.path()),
            &identity,
        )?)?);
        hexid(&secret, 64)?;
        secret.push('\n');
        let call = Borg {
            base: &self.directory.join("enrollment-cache"),
            transport: &self.transport(),
            password: secret.trim(),
        };
        let repo = hexid(s(&self.context["existing"])?, 64)?;
        let target = url(req)?;
        let (_, current) = call.inventory(&target, Some(repo))?;
        require(
            current.get(s(&approval["point"])?).map(String::as_str)
                == Some(hexid(s(&approval["point_id"])?, 64)?),
            "recovery point changed",
        )?;
        ensure(&self.directory.join("passphrase"), &secret)?;
        ensure(&self.directory.join("repository-id"), repo)?;
        let archive = probe(req)?;
        let path = format!("{target}::{archive}");
        let payload = payload(req)?;
        if current.contains_key(&archive) {
            // A previous run may have committed the probe before signing.
            require(
                call.call(&["extract", "--stdout", &path, "probe"], b"")? == payload,
                "unexpected archive at probe name",
            )?;
            call.call(&["delete", &path], b"")?;
        }
        call.call(&["create", "--stdin-name", "probe", &path, "-"], &payload)?;
        let (_, current) = call.inventory(&target, Some(repo))?;
        require(
            call.call(&["extract", "--stdout", &path, "probe"], b"")? == payload,
            "recovery probe mismatch",
        )?;
        let id = current.get(&archive).ok_or("missing recovery probe")?;
        send(stream.get_mut(), &json!({"probe":id}))?;
        let envelope = receive(stream)?;
        let body = receipt(&envelope, self.trust(), self.service()?)?;
        fresh(req)?;
        require(
            body["request"] == *req
                && body["recipient"] == recipient
                && body["archive"] == *id
                && num(&body["issued"])? <= now() + 60,
            "incorrect recovery evidence",
        )?;
        save(&self.directory.join("receipt.json"), &envelope)?;
        Ok(body)
    }
}

fn cleanup(call: &Borg<'_>, body: &Value, new: bool) -> Result<()> {
    let req = &body["request"];
    let target = url(req)?;
    let archive = probe(req)?;
    let repo = Some(s(&body["repository"])?);
    let (_, catalog) = call.inventory(&target, repo)?;
    if new && !catalog.is_empty() {
        require(
            catalog.len() == 1 && catalog.contains_key(&archive),
            "unexpected inventory before probe cleanup",
        )?;
    }
    if let Some(id) = catalog.get(&archive) {
        require(body["archive"] == *id, "probe identity changed")?;
        call.call(&["delete", &format!("{target}::{archive}")], b"")?;
        let (_, after) = call.inventory(&target, repo)?;
        require(
            !after.contains_key(&archive) && (!new || after.is_empty()),
            "probe cleanup incomplete",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolation_probes_require_explicit_failure() {
        let denied = "Repository path not allowed: /home/borg\n";
        let parser = "borg: error: argument <command>: invalid choice:";
        assert!(isolated("Borg", 2, denied));
        assert!(isolated("shell", 1, parser));
        assert!(!isolated("Borg", 2, parser));
        assert!(!isolated("Borg", 0, denied));
        assert!(!isolated(
            "Borg",
            2,
            "Repository path not allowed: /home/borg/other"
        ));
        assert!(!isolated("SFTP", 255, "Connection refused"));
        assert!(!isolated("SCP", 1, ""));
    }
}
