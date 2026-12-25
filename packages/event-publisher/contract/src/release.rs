//! A wake-up signal for the trusted catalog scanner. Never use a field
//! from this record as an import selector, command or download location.
use super::*;

pub const TOPIC: &str = "github.releases.v1";

#[derive(Serialize, Deserialize, JsonSchema, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseHint {
    pub repository: String,
    pub revision: String,
    pub run_id: u64,
}

impl ReleaseHint {
    pub fn schema() -> Value {
        let mut schema = json!(schemars::schema_for!(ReleaseHint));
        schema["properties"]["revision"]["pattern"] = json!("^([0-9a-f]{40}|[0-9a-f]{64})$");
        schema["properties"]["run_id"]["minimum"] = json!(1);
        schema["properties"]["repository"]["pattern"] = json!("^[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+$");
        schema
    }

    pub fn validate(&self, repo: &str, key: &[u8]) -> Result<()> {
        let valid_name = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        };
        if self.run_id == 0
            || !repo
                .split_once('/')
                .is_some_and(|(a, b)| valid_name(a) && valid_name(b))
            || !self.repository.eq_ignore_ascii_case(repo)
            || key != self.repository.as_bytes()
            || !matches!(self.revision.len(), 40 | 64)
            || !self
                .revision
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("invalid GitHub release hint".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schema_matches_export() {
        assert_eq!(
            include_str!("../../schemas/github.releases.v1.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&ReleaseHint::schema()).unwrap()
            )
        );
    }

    #[test]
    fn bound_to_repository_key_and_full_revision() {
        let repo = "Example/lab";
        let mut hint = ReleaseHint {
            repository: repo.into(),
            revision: "a".repeat(64),
            run_id: 8,
        };
        assert!(hint.validate("example/lab", repo.as_bytes()).is_ok());
        assert!(hint.validate("other/repo", repo.as_bytes()).is_err());
        assert!(hint.validate(repo, b"other/key").is_err());
        for invalid in ["1".repeat(7), "g".repeat(40), "0".repeat(63)] {
            hint.revision = invalid;
            assert!(hint.validate(repo, repo.as_bytes()).is_err());
        }
        hint.revision = "1".repeat(40);
        assert!(hint.validate(repo, repo.as_bytes()).is_ok());
        hint.run_id = 0;
        assert!(hint.validate(repo, repo.as_bytes()).is_err());
    }
}
