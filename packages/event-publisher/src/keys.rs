//! Only the names associated with compacted guest records survive publication.
//! Each topic has one systemd oneshot, so it has a single writer.
use super::*;
use std::{collections::BTreeSet, path::PathBuf};

pub struct Keys {
    file: PathBuf,
    previous: BTreeSet<String>,
    current: BTreeSet<String>,
    available: Option<bool>,
    complete: bool,
}

impl Keys {
    pub fn open(topic: Topic, host: &str) -> Result<Option<Self>> {
        let Some(dir) = env::var_os("STATE_DIRECTORY") else {
            return Ok(None);
        };
        if !matches!(topic, Topic::Health | Topic::Deployment | Topic::Backup) {
            return Ok(None);
        }
        let path = PathBuf::from(dir).join(format!("{host}-{}.json", topic.name()));
        Self::read(path).map(Some)
    }

    fn read(file: PathBuf) -> Result<Self> {
        let previous: BTreeSet<String> = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeSet::new(),
            Err(e) => return Err(e.into()),
        };
        if !previous.iter().all(|s| valid(s)) {
            return Err("invalid guest key cache".into());
        }
        Ok(Self {
            file,
            previous,
            current: BTreeSet::new(),
            available: None,
            complete: false,
        })
    }

    pub fn observe(&mut self, obs: &Observation) -> Result<()> {
        if self.complete {
            return Err("unexpected observation after scan".into());
        }
        if obs.subject == "host" && self.available.is_none() {
            self.available = obs.data["incus_available"]
                .as_bool()
                .or_else(|| obs.data["available"].as_bool());
        } else if let Some(name) = obs.subject.strip_prefix("guest/") {
            if !valid(name) || !self.current.insert(name.to_owned()) {
                return Err("invalid or duplicate guest".into());
            }
        } else {
            return Err("unexpected scan subject".into());
        }
        Ok(())
    }

    pub fn finish(&mut self, count: usize) -> Result<()> {
        if self.complete || count != self.current.len() + 1 || self.available.is_none() {
            return Err("incomplete guest inventory".into());
        }
        self.complete = true;
        if self.available != Some(true) {
            // On inventory trouble, retain every known key until a complete scan.
            self.current.extend(self.previous.iter().cloned());
        }
        Ok(())
    }

    pub fn removed(&self) -> Result<impl Iterator<Item = &String>> {
        if !self.complete {
            return Err("missing end of guest inventory".into());
        }
        Ok(self.previous.difference(&self.current))
    }

    pub fn commit(self) -> Result<()> {
        if self.current != self.previous {
            let tmp = self.file.with_extension("tmp");
            let mut out = fs::File::create(&tmp)?;
            out.write_all(&serde_json::to_vec(&self.current)?)?;
            out.sync_all()?;
            fs::rename(tmp, &self.file)?;
            fs::File::open(self.file.parent().ok_or("missing cache directory")?)?.sync_all()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(subject: &str, data: Value) -> Observation {
        Observation {
            source: "lab".into(),
            subject: subject.into(),
            data,
            schema: 1,
            observed_at_ms: now(),
            valid_for_seconds: 120,
        }
    }

    #[test]
    fn incomplete_scans_and_unacknowledged_deletes_preserve_known_keys() -> Result<()> {
        let dir = env::temp_dir().join(format!("event-keys-{}-{}", std::process::id(), now()));
        fs::create_dir(&dir)?;
        let file = dir.join("health.json");
        fs::write(&file, br#"["gone","still"]"#)?;
        for available in [false, true] {
            let mut keys = Keys::read(file.clone())?;
            keys.observe(&obs("host", json!({"incus_available":available})))?;
            keys.observe(&obs("guest/still", Value::Null))?;
            assert!(keys.removed().is_err());
            assert!(keys.finish(3).is_err());
            keys.finish(2)?;
            assert_eq!(keys.removed()?.count(), usize::from(available));
            // No commit, simulating an unacknowledged batch.
        }
        let mut keys = Keys::read(file.clone())?;
        keys.observe(&obs("host", json!({"available":true})))?;
        keys.observe(&obs("guest/still", Value::Null))?;
        keys.finish(2)?;
        assert!(keys.removed()?.map(String::as_str).eq(["gone"]));
        keys.commit()?;
        let keys = Keys::read(file.clone())?;
        assert!(keys.previous.iter().map(String::as_str).eq(["still"]));
        fs::write(&file, br#"["../bad"]"#)?;
        assert!(Keys::read(file.clone()).is_err());
        fs::remove_file(file)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
