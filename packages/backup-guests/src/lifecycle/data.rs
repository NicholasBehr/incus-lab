//! Ownership and quota are identical for both /data policies.
use super::*;

impl Spec {
    pub fn set_data_policy(&self, init: &mut Command) {
        if self.unbacked_data {
            init.args(["-c", "user.service.data-backup=false"]);
        }
    }

    pub(super) fn validate_data_policy(&self, instance: &Value) -> Result<()> {
        let flag = &instance["expanded_config"]["user.service.data-backup"];
        require(
            if self.unbacked_data {
                flag == "false"
                    && instance["config"]["user.service.data-backup"] == "false"
                    && self.volumes.contains_key("data")
            } else {
                flag.is_null()
            },
            "data protection policy differs from deployment",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn volume_defaults_and_explicit_policy() {
        let mut raw = json!({"schema":1,"instance_type":"container","profile":"default","root_size":"8GiB","cpu":"1","memory":"1GiB","nesting":false,"health":[],"volumes":{"persist":{"pool":"fast","size":"1GiB"},"data":{"pool":"bulk","size":"2GiB"}}});
        let parse = |v: &Value| parse_deployment(v.to_string().as_bytes());
        let mut minimal = raw.clone();
        minimal.as_object_mut().unwrap().remove("volumes");
        let implicit = parse(&minimal).unwrap();
        assert_eq!(implicit.volumes.len(), 1);
        assert_eq!(implicit.volumes["persist"].size, "4GiB");
        assert_eq!(implicit.volumes["persist"].pool, "fast");
        minimal["volumes"] = json!({"persist":{"pool":"bulk"},"data":{"size":"2GiB"}});
        let mixed = parse(&minimal).unwrap();
        assert_eq!(mixed.volumes["persist"].pool, "bulk");
        assert_eq!(mixed.volumes["data"].pool, "fast");
        assert!(!mixed.unbacked_data);
        minimal["volumes"]["persist"]["backup"] = json!(false);
        assert!(parse(&minimal).is_err());
        raw["volumes"]["data"]["backup"] = json!(null);
        assert!(parse(&raw).is_err());
        raw["volumes"]["data"]["backup"] = json!(true);
        let protected = parse(&raw).unwrap();
        assert_eq!(protected.protected_volumes().len(), 2);
        raw["volumes"]["data"]["backup"] = json!(false);
        let local = parse(&raw).unwrap();
        assert_eq!(local.volumes, protected.volumes);
        assert_eq!(local.protected_volumes(), vec![("persist", "1GiB")]);
        assert!(local.validate_data_policy(&json!({})).is_err());
        let instance = json!({"config":{"user.service.data-backup":"false"},"expanded_config":{"user.service.data-backup":"false"},"expanded_devices":{"data":{"pool":"bulk"}}});
        local.validate_data_policy(&instance).unwrap();
        assert!(protected.validate_data_policy(&instance).is_err());
        raw["volumes"]["data"] = json!({"backup":false,"pool":"fast","source":"app-scratch"});
        assert!(parse(&raw).is_err());
    }
}
