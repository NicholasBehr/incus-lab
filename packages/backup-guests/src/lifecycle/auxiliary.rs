//! Unarchived devices are never persistence roles. Both mappings are fixed
//! Incus filesystem volumes, never paths or devices supplied by an archive.
use super::*;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Media {
    #[serde(default)]
    pub writable: bool,
}

fn filesystem(value: &Value) -> bool {
    value["type"] == "custom"
        && value["content_type"] == "filesystem"
        && ["security.shifted", "zfs.block_mode"].iter().all(|key| {
            let v = &value["config"][key];
            v.is_null() || v == "false"
        })
}

impl Spec {
    pub(super) fn validate_auxiliary(&self, kind: &str) -> Result<()> {
        if self.scratch.is_some() || self.media.is_some() {
            require(
                self.instance_type == "container" && !self.nesting,
                "auxiliary disks require an unprivileged container without nesting",
            )?;
        }
        if let Some(size) = &self.scratch {
            storage::bytes(size)?;
        }
        if self.media.as_ref().is_some_and(|m| m.writable) {
            require(
                kind == "qbittorrent",
                "only qBittorrent may publish to the media library",
            )?;
        }
        Ok(())
    }

    pub(super) fn extra_devices(&self) -> usize {
        usize::from(self.intel_render)
            + usize::from(self.scratch.is_some())
            + usize::from(self.media.is_some())
    }

    fn auxiliary(&self, name: &str) -> BTreeMap<&'static str, Value> {
        let mut devices = BTreeMap::new();
        if self.scratch.is_some() {
            devices.insert("scratch",json!({"type":"disk","pool":"fast","source":format!("{name}-scratch"),"path":"/scratch"}));
        }
        if let Some(media) = &self.media {
            let mut disk = json!({"type":"disk","pool":"bulk","source":"media","path":"/data"});
            if !media.writable {
                disk["readonly"] = json!("true");
            }
            devices.insert("media", disk);
        }
        devices
    }

    pub(super) fn validate_auxiliary_devices(&self, instance: &Value, name: &str) -> Result<()> {
        let cfg = &instance["expanded_config"];
        self.validate_auxiliary(cfg["user.service.kind"].as_str().unwrap_or_default())?;
        for (key, expected) in self.auxiliary(name) {
            require(
                cfg["security.privileged"] == "false"
                    && cfg["security.nesting"] == "false"
                    && instance["devices"][key] == expected
                    && instance["expanded_devices"][key] == expected,
                "missing or unexpected scratch or media device",
            )?;
        }
        Ok(())
    }

    pub fn check_media(&self, project: &str) -> Result<()> {
        if self.media.is_some() {
            require(
                query(project, "storage-pools/bulk")?["driver"] == "zfs"
                    && filesystem(&query(project, "storage-pools/bulk/volumes/custom/media")?),
                "provision the external bulk/media ZFS filesystem first",
            )?;
        }
        Ok(())
    }

    pub fn check_scratch(&self, project: &str, name: &str) -> Result<()> {
        if let Some(size) = &self.scratch {
            let v = query(
                project,
                &format!("storage-pools/fast/volumes/custom/{name}-scratch"),
            )?;
            require(
                filesystem(&v)
                    && v["config"]["snapshots.schedule"]
                        .as_str()
                        .unwrap_or("")
                        .is_empty()
                    && v["used_by"] == json!([format!("/1.0/instances/{name}?project={project}")])
                    && storage::bytes(
                        v["config"]["size"]
                            .as_str()
                            .ok_or("missing scratch quota")?,
                    )? == storage::bytes(size)?
                    && v["config"]["zfs.use_refquota"].as_str().unwrap_or("false") == "false",
                "scratch must be an exclusive filesystem with the declared quota",
            )?;
        }
        Ok(())
    }

    pub(super) fn attach_aux(&self, p: &str, n: &str, key: &str) -> Result<()> {
        if let Some(d) = self.auxiliary(n).get(key) {
            let mut c = incus(p);
            c.args(["config", "device", "add", n, key, "disk"]);
            for (k, v) in d.as_object().unwrap() {
                if k != "type" {
                    c.arg(format!("{k}={}", v.as_str().unwrap()));
                }
            }
            execute(&mut c)?;
        }
        Ok(())
    }

    pub fn provision_auxiliary(&self, p: &str, n: &str) -> Result<()> {
        if let Some(size) = &self.scratch {
            execute(incus(p).args([
                "storage",
                "volume",
                "create",
                "fast",
                &format!("{n}-scratch"),
                "--type",
                "filesystem",
                "zfs.block_mode=false",
                "zfs.use_refquota=false",
                &format!("size={size}"),
            ]))?;
            self.attach_aux(p, n, "scratch")?;
            self.check_scratch(p, n)?;
        }
        self.attach_aux(p, n, "media")
    }

    pub fn initialize_scratch(&self, p: &str, n: &str) -> Result<()> {
        if self.scratch.is_some() {
            self.check_scratch(p, n)?;
            execute(incus(p).args([
                "exec",
                n,
                "--",
                "/run/current-system/sw/bin/guest-scratch",
                "initialize",
            ]))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_disks_are_opt_in_and_read_only_by_default() {
        let mut spec: Spec=serde_json::from_value(json!({"schema":1,"instance_type":"container","profile":"default","root_size":"8GiB","volumes":{"persist":{"pool":"fast","size":"1GiB"}},"nesting":false,"scratch":"2GiB","media":{},"cpu":"1","memory":"1GiB","health":[["/bin/true"]]})).unwrap();
        let mut guest = json!({"name":"demo","type":"container","ephemeral":false,"expanded_config":{"user.service.kind":"reader","user.service.project":"test","security.privileged":"false","security.nesting":"false","security.guestapi":"true"},"expanded_devices":{"root":{"type":"disk","path":"/","pool":"fast"},"persist":{"type":"disk","path":"/persist","pool":"fast","source":"demo-persist"},"eth0":{"type":"nic","network":"incusbr0"}}});
        let check = |v: &Value, s: &Spec, ok: bool| {
            assert_eq!(validate_instance(v, "test", "demo", s).is_ok(), ok);
            assert_eq!(validate_devices(v, "demo", s).is_ok(), ok);
        };
        check(&guest, &spec, false);
        for (key, d) in spec.auxiliary("demo") {
            guest["expanded_devices"][key] = d.clone();
            guest["devices"][key] = d;
        }
        assert_eq!(guest["devices"]["media"]["readonly"], "true");
        check(&guest, &spec, true);
        spec.media = Some(Media { writable: true });
        for field in ["devices", "expanded_devices"] {
            guest[field]["media"]
                .as_object_mut()
                .unwrap()
                .remove("readonly");
        }
        check(&guest, &spec, false);
        guest["expanded_config"]["user.service.kind"] = json!("qbittorrent");
        check(&guest, &spec, true);
        for (device, key, value) in [
            ("scratch", "source", "other-scratch"),
            ("scratch", "dependent", "true"),
            ("media", "pool", "fast"),
            ("media", "source", "/etc"),
            ("media", "path", "/persist/library"),
        ] {
            let mut bad = guest.clone();
            for field in ["devices", "expanded_devices"] {
                bad[field][device][key] = json!(value);
            }
            check(&bad, &spec, false);
        }
    }
}
