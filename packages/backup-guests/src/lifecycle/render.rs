//! The deployment can request one fixed mapping. No host paths or device
//! numbers are taken from a guest definition or replayed from an archive.
use super::*;
use std::os::unix::fs::{FileTypeExt, MetadataExt};

const NODE: &str = "/dev/dri/renderD128";
const OPTIONS: [(&str, &str); 4] = [
    ("source", NODE),
    ("path", NODE),
    ("gid", "303"),
    ("mode", "0660"),
];

fn device() -> Value {
    let mut render = json!({"type": "unix-char"});
    for (key, value) in OPTIONS {
        render[key] = json!(value);
    }
    render
}

impl Spec {
    pub(super) fn validate_render_request(&self, kind: &str) -> Result<()> {
        require(
            !self.intel_render
                || (matches!(kind, "immich" | "jellyfin")
                    && self.instance_type == "container"
                    && !self.nesting),
            "Intel render access requires an Immich or Jellyfin container without nesting",
        )
    }

    // Check before allocating volumes, interrupting a service or fencing a restore.
    pub fn check_render_host(&self, project: &str) -> Result<()> {
        if !self.intel_render {
            return Ok(());
        }
        let project_config = &query(project, &format!("projects/{project}"))?["config"];
        require(
            project_config["restricted"] == "true"
                && project_config["restricted.devices.unix-char"] == "render-only"
                && project_config["restricted.devices.gpu"] == "block"
                && project_config["restricted.devices.pci"] == "block",
            "apply the Incus render-only project policy before enabling Intel rendering",
        )?;
        let node = fs::symlink_metadata(NODE).map_err(|e| format!("checking {NODE}: {e}"))?;
        require(
            node.file_type().is_char_device()
                && node.rdev() == libc::makedev(226, 128)
                && fs::read_to_string("/sys/class/drm/renderD128/device/vendor")?.trim()
                    == "0x8086",
            "Hardware transcoding requires the Intel DRM device at /dev/dri/renderD128",
        )
    }

    pub fn attach_render_device(&self, project: &str, name: &str) -> Result<()> {
        if !self.intel_render {
            return Ok(());
        }
        let mut command = incus(project);
        command.args(["config", "device", "add", name, "render", "unix-char"]);
        for (key, value) in OPTIONS {
            command.arg(format!("{key}={value}"));
        }
        execute(&mut command)
    }

    pub(super) fn validate_render_device(&self, instance: &Value) -> Result<()> {
        if !self.intel_render {
            return Ok(());
        }
        let config = &instance["expanded_config"];
        self.validate_render_request(config["user.service.kind"].as_str().unwrap_or_default())?;
        let expected = device();
        require(
            instance["type"] == "container"
                && config["security.privileged"] == "false"
                && config["security.nesting"] == "false"
                && instance["devices"]["render"] == expected
                && instance["expanded_devices"]["render"] == expected,
            "missing or unexpected Intel render device or container privileges",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployment_and_restore_require_the_same_explicit_render_device() {
        let mut spec: Spec = serde_json::from_value(json!({
            "schema":1, "instance_type":"container", "profile":"default", "root_size":"1GiB",
            "volumes":{"persist":{"pool":"fast","size":"1GiB"}}, "nesting":false,
            "cpu":"1", "memory":"1GiB", "health":[["/bin/true"]]
        }))
        .unwrap();
        let mut instance = json!({
            "name":"photos", "type":"container", "ephemeral":false,
            "expanded_config":{"user.service.project":"test", "user.service.kind":"immich",
                "security.privileged":"false", "security.nesting":"false", "security.guestapi":"true"},
            "devices":{"render":device()},
            "expanded_devices":{"root":{"type":"disk","path":"/","pool":"fast"},
                "persist":{"type":"disk","path":"/persist","pool":"fast","source":"photos-persist"},
                "eth0":{"type":"nic","network":"incusbr0"}, "render":device()}
        });
        let check = |spec: &Spec, value: &Value, expected| {
            assert_eq!(
                validate_instance(value, "test", "photos", spec).is_ok(),
                expected
            );
            assert_eq!(validate_devices(value, "photos", spec).is_ok(), expected);
        };
        check(&spec, &instance, false);
        spec.intel_render = true;
        check(&spec, &instance, true);
        instance["expanded_config"]["user.service.kind"] = json!("jellyfin");
        check(&spec, &instance, true);
        for (key, value) in [
            ("source", "/dev/dri/card0"),
            ("path", "/dev/null"),
            ("gid", "0"),
            ("mode", "0666"),
            ("major", "226"),
            ("type", "gpu"),
        ] {
            let mut bad = instance.clone();
            for field in ["devices", "expanded_devices"] {
                bad[field]["render"][key] = json!(value);
            }
            check(&spec, &bad, false);
        }
        for field in ["devices", "expanded_devices"] {
            let mut bad = instance.clone();
            bad[field].as_object_mut().unwrap().remove("render");
            check(&spec, &bad, false);
        }
        instance["expanded_config"]["user.service.kind"] = json!("other");
        check(&spec, &instance, false);
        spec.instance_type = "virtual-machine".into();
        assert!(spec.validate_render_request("immich").is_err());
    }
}
