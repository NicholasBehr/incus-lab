//! Incus wire types, per-topic validation and JSON Schema export.
pub mod release;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topic {
    Health,
    Resources,
    Storage,
    Backup,
    Deployment,
    Operations,
    Inventory,
}
pub const ALL: [Topic; 7] = [
    Topic::Health,
    Topic::Resources,
    Topic::Storage,
    Topic::Backup,
    Topic::Deployment,
    Topic::Operations,
    Topic::Inventory,
];
impl Topic {
    pub fn label(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Resources => "resources",
            Self::Storage => "storage",
            Self::Backup => "backup",
            Self::Deployment => "deployment",
            Self::Operations => "operations",
            Self::Inventory => "inventory",
        }
    }
    pub fn name(self) -> String {
        format!("incus.{}.v1", self.label())
    }
    pub fn parse(s: &str) -> Result<Self> {
        ALL.into_iter()
            .find(|t| t.label() == s)
            .ok_or_else(|| "unknown topic".into())
    }
    pub fn ttl(self) -> u64 {
        match self {
            Self::Operations => 40,
            Self::Health => 120,
            _ => 180,
        }
    }
}
#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Observation<D = Value> {
    pub schema: u8,
    pub source: String,
    pub subject: String,
    pub observed_at_ms: u64,
    pub valid_for_seconds: u64,
    pub data: D,
}
impl<D> Observation<D> {
    pub fn key(&self) -> String {
        format!("{}/{}", self.source, self.subject)
    }
}
pub fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Healthy,
    Degraded,
    Unhealthy,
    Unknown,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct HostHealth {
    pub system: String,
    pub incus_available: bool,
    pub status: Health,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct GuestHealth {
    pub name: String,
    pub instance_id: String,
    pub instance: String,
    pub status: Health,
    pub checks: Option<BTreeMap<String, Health>>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct HostResources {
    pub memory_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub cpu_ticks: u64,
    pub idle_ticks: Option<u64>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Network {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Disk {
    pub usage: Option<u64>,
    pub total: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct GuestResources {
    pub name: String,
    pub instance_id: String,
    pub instance: String,
    pub cpu_ns: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub memory_limit_bytes: Option<u64>,
    pub network: Network,
    pub disks: BTreeMap<String, Disk>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Pool {
    pub health: String,
    pub size_bytes: u64,
    pub allocated_bytes: u64,
    pub free_bytes: u64,
    pub fragmentation_percent: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct HostBackup {
    pub available: bool,
    pub healthy: Option<bool>,
    pub scheduling: Option<bool>,
    pub orphaned_captures: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct BackupReport {
    pub name: String,
    pub instance_id: String,
    pub instance: String,
    pub service_id: Option<String>,
    pub healthy: bool,
    pub phase: String,
    pub protection: String,
    pub signed: bool,
    pub verification: String,
    pub last_capture: Option<u64>,
    pub repository_check: Option<u64>,
    pub next_dispatch: Option<u64>,
    pub next_window: Option<u64>,
    pub pending_since: Option<u64>,
    pub pending_phase: Option<String>,
    pub capacity: Option<String>,
    pub local_exclusive_bytes: Option<u64>,
    pub reason_code: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Unknown {
    Unknown,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct MissingReport {
    pub name: String,
    pub instance_id: String,
    pub instance: String,
    pub status: Unknown,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GuestBackup {
    Report(Box<BackupReport>),
    Missing(MissingReport),
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct HostDeployment {
    pub available: bool,
    pub instances: u64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct DeploymentReport {
    pub name: String,
    pub instance_id: String,
    pub instance: String,
    pub image: Option<String>,
    pub kind: Option<String>,
    pub revision: Option<String>,
    pub current: Option<String>,
    pub available: Option<String>,
    pub github: Option<String>,
    pub github_observed_at: Option<u64>,
    pub github_stale: Option<bool>,
    pub image_sync: String,
    pub action: String,
    pub upgrade_policy: Option<String>,
    pub automatic: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct MissingDeployment {
    pub name: String,
    pub instance_id: String,
    pub instance: String,
    pub image: Option<String>,
    pub kind: Option<String>,
    pub revision: Option<String>,
    pub status: Unknown,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GuestDeployment {
    Report(Box<DeploymentReport>),
    Missing(MissingDeployment),
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Progress {
    pub phase: String,
    pub uploaded: u64,
    pub downloaded: u64,
    pub processed: u64,
    pub remote_read: u64,
    pub remote_reused: u64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Job {
    pub id: String,
    pub operation: String,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub state: String,
    pub services: BTreeMap<String, Progress>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub enum Jobs {
    Report {
        active: Vec<Job>,
        latest: Option<Job>,
    },
    Missing {
        status: Unknown,
    },
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Operations {
    pub backup: Jobs,
    pub deploy: Jobs,
    pub lifecycle_marker: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Member {
    pub name: String,
    pub id: String,
    pub tailscale_dns: Option<String>,
    pub kind: Option<String>,
    pub r#type: String,
    pub state: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "publisher", serde(deny_unknown_fields), schemars(!deny_unknown_fields))]
pub struct Inventory {
    pub tailscale_dns: Option<String>,
    pub instances: Vec<Member>,
}

#[derive(Clone, Copy, PartialEq)]
enum Subject {
    Host,
    Guest,
    Pool,
}

struct Shape {
    subject: Subject,
    check: fn(&Value) -> bool,
    schema: fn() -> Value,
}

fn shape<T: serde::de::DeserializeOwned + JsonSchema>(subject: Subject) -> Shape {
    Shape {
        subject,
        check: |data| T::deserialize(data).is_ok(),
        schema: || {
            let settings = schemars::generate::SchemaSettings::draft2020_12()
                .with(|s| s.inline_subschemas = true);
            let mut v = json!(settings.into_generator().into_root_schema_for::<T>());
            v.as_object_mut().unwrap().remove("$schema");
            v
        },
    }
}

impl Topic {
    // Keep the schema export and validation dispatch on exactly the same types.
    fn shapes(self) -> Vec<Shape> {
        use Subject::{Guest, Host};
        match self {
            Self::Health => vec![shape::<HostHealth>(Host), shape::<GuestHealth>(Guest)],
            Self::Resources => vec![shape::<HostResources>(Host), shape::<GuestResources>(Guest)],
            Self::Storage => vec![shape::<Pool>(Subject::Pool)],
            Self::Backup => vec![shape::<HostBackup>(Host), shape::<GuestBackup>(Guest)],
            Self::Deployment => vec![
                shape::<HostDeployment>(Host),
                shape::<GuestDeployment>(Guest),
            ],
            Self::Operations => vec![shape::<Operations>(Host)],
            Self::Inventory => vec![shape::<Inventory>(Host)],
        }
    }

    pub fn schema(self) -> Value {
        let mut v = json!(schemars::schema_for!(Observation));
        v["title"] = json!(self.name());
        let props = &mut v["properties"];
        props["schema"] = json!({"const":1});
        props["valid_for_seconds"] = json!({"const":self.ttl()});
        props["source"]["pattern"] = json!("^[A-Za-z0-9_-]{1,128}$");
        v["oneOf"] = Value::Array(
            self.shapes()
                .into_iter()
                .map(|shape| {
                    let subject = match shape.subject {
                        Subject::Host => json!({"const":"host"}),
                        Subject::Guest => json!({"pattern":"^guest/[A-Za-z0-9_-]{1,128}$"}),
                        Subject::Pool => json!({"pattern":"^pool/[A-Za-z0-9_-]{1,128}$"}),
                    };
                    json!({"properties":{"subject":subject,"data":(shape.schema)()}})
                })
                .collect(),
        );
        v
    }

    pub fn validate(self, obs: &Observation, host: &str, now_ms: u64) -> Result<()> {
        if obs.source != host
            || !valid(host)
            || obs.schema != 1
            || obs.valid_for_seconds != self.ttl()
            || obs.observed_at_ms > now_ms
            || now_ms - obs.observed_at_ms >= self.ttl() * 1000
        {
            return Err("invalid or expired observation".into());
        }
        let subject = match obs.subject.split_once('/') {
            None if obs.subject == "host" => Subject::Host,
            Some(("guest", n))
                if valid(n)
                    && obs.data["name"] == n
                    && obs.data["instance_id"].as_str().is_some_and(valid) =>
            {
                Subject::Guest
            }
            Some(("pool", n)) if valid(n) => Subject::Pool,
            _ => return Err("invalid observation subject".into()),
        };
        if !self
            .shapes()
            .iter()
            .any(|s| s.subject == subject && (s.check)(&obs.data))
        {
            return Err(format!("invalid {} payload", self.name()).into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_schemas_match_the_publisher() {
        for t in ALL {
            let path = format!(
                "{}/../schemas/{}.json",
                env!("CARGO_MANIFEST_DIR"),
                t.name()
            );
            let committed = std::fs::read_to_string(path).unwrap();
            assert_eq!(
                committed,
                format!("{}\n", serde_json::to_string_pretty(&t.schema()).unwrap()),
                "refresh schemas with cargo run -p event-contract --example export"
            );
        }
    }

    fn sample(topic: Topic, subject: &str, data: Value) -> Observation {
        Observation {
            schema: 1,
            subject: subject.into(),
            source: "lab".into(),
            observed_at_ms: 10_000,
            valid_for_seconds: topic.ttl(),
            data,
        }
    }

    #[test]
    fn each_subject_carries_the_matching_payload() {
        use Topic::*;
        for (topic, subject, data) in [
            (
                Health,
                "host",
                json!({"incus_available":true,"status":"healthy","system":"running"}),
            ),
            (
                Health,
                "guest/app",
                json!({"instance_id":"uuid","name":"app","instance":"Running","status":"healthy","checks":{"database":"healthy"}}),
            ),
            (
                Resources,
                "host",
                json!({"cpu_ticks":10,"rx_bytes":20,"tx_bytes":30}),
            ),
            (
                Resources,
                "guest/app",
                json!({"instance_id":"uuid","name":"app","instance":"Running","network":{"rx_bytes":20,"tx_bytes":30},"disks":{"root":{"usage":10}}}),
            ),
            (
                Storage,
                "pool/fast",
                json!({"health":"ONLINE","size_bytes":20,"allocated_bytes":5,"free_bytes":15}),
            ),
            (Backup, "host", json!({"available":false})),
            (
                Backup,
                "guest/app",
                json!({"instance_id":"uuid","name":"app","instance":"Stopped","status":"unknown"}),
            ),
            (
                Backup,
                "guest/app",
                json!({"instance_id":"uuid","name":"app","instance":"Running","healthy":true,"signed":true,"verification":"recent","protection":"current","phase":"protected"}),
            ),
            (Deployment, "host", json!({"available":true,"instances":1})),
            (
                Deployment,
                "guest/app",
                json!({"instance_id":"uuid","name":"app","instance":"Running","image_sync":"idle","action":"inspect"}),
            ),
            (
                Operations,
                "host",
                json!({"backup":{"active":[],"latest":null},"deploy":{"status":"unknown"},"lifecycle_marker":false}),
            ),
            (
                Inventory,
                "host",
                json!({"instances":[{"name":"app","state":"Running","type":"container","id":"uuid"}]}),
            ),
        ] {
            let mut obs = sample(topic, subject, data);
            assert_eq!(obs.key(), format!("lab/{subject}"));
            topic.validate(&obs, "lab", 10_000).unwrap();
            obs.data = json!({});
            assert!(topic.validate(&obs, "lab", 10_000).is_err());
        }
    }

    #[test]
    fn reject_wrong_source_subject_topic_schema_age_and_nested_types() {
        let mut obs = sample(
            Topic::Health,
            "guest/app",
            json!({"instance_id":"uuid","name":"app","instance":"Running","status":"healthy"}),
        );
        let ok = |o: &Observation| Topic::Health.validate(o, "lab", 10_000).is_ok();
        assert!(ok(&obs));
        assert!(Topic::Health.validate(&obs, "other", 10_000).is_err());
        assert!(Topic::Health.validate(&obs, "lab", 9_999).is_err());
        assert!(Topic::Health.validate(&obs, "lab", 130_000).is_err());
        assert!(Topic::Health.validate(&obs, "lab", 129_999).is_ok());
        obs.schema = 2;
        assert!(!ok(&obs));
        obs.schema = 1;
        obs.valid_for_seconds = Topic::Resources.ttl();
        assert!(!ok(&obs));
        assert!(Topic::Resources.validate(&obs, "lab", 10_000).is_err());
        obs.valid_for_seconds = 120;
        for bad in ["guest/b", "guest/app/path", "host", "pool/app"] {
            obs.subject = bad.into();
            assert!(!ok(&obs));
        }
        obs.subject = "guest/app".into();
        obs.data["checks"] = json!({"db":true});
        assert!(!ok(&obs));
        obs.data["checks"] = json!({"db":"unhealthy"});
        obs.data["new_field"] = json!(1);
        assert_eq!(ok(&obs), !cfg!(feature = "publisher"));
    }
}
