//! A deployment revision owns its policy. No per-instance inputs are accepted.
use serde::{Deserialize, Serialize};

pub const WINDOWS: [&str; 4] = ["night", "morning", "afternoon", "evening"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub mode: String,
    pub windows: Vec<String>,
    pub retention: Retention,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Retention {
    pub last: u16,
    pub within: Option<String>,
    pub daily: u16,
    pub weekly: u16,
    pub monthly: u16,
    pub yearly: u16,
}
impl Retention {
    pub fn flags(&self) -> Result<Vec<String>, String> {
        let mut args = Vec::new();
        for (name, count) in [
            ("last", self.last),
            ("daily", self.daily),
            ("weekly", self.weekly),
            ("monthly", self.monthly),
            ("yearly", self.yearly),
        ] {
            if count > 0 {
                args.push(format!("--keep-{name}={count}"));
            }
        }
        if let Some(interval) = &self.within {
            let valid = interval.as_bytes().split_last().is_some_and(|(unit, n)| {
                b"Hdwmy".contains(unit)
                    && !n.is_empty()
                    && n.iter().all(u8::is_ascii_digit)
                    && interval[..n.len()].parse::<u16>().is_ok_and(|v| v > 0)
            });
            if !valid {
                return Err("invalid Borg retention interval".into());
            }
            args.push(format!("--keep-within={interval}"));
        }
        if args.is_empty() {
            return Err("empty retention policy".into());
        }
        Ok(args)
    }
}
impl Policy {
    pub fn summary(&self) -> Result<String, String> {
        let schedule = if self.windows.is_empty() {
            self.mode.clone()
        } else {
            format!("{} {}", self.mode, self.windows.join(", "))
        };
        Ok(format!(
            "{schedule}   {}",
            self.retention.flags()?.join(" ").replace("--keep-", "")
        ))
    }
    pub fn legacy() -> Self {
        Self {
            mode: "scheduled".into(),
            windows: vec!["night".into()],
            retention: Retention {
                daily: 7,
                weekly: 4,
                monthly: 3,
                ..Default::default()
            },
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(
            (self.mode.as_str(), self.windows.is_empty()),
            ("scheduled", false) | ("manual", true)
        ) || self
            .windows
            .iter()
            .enumerate()
            .any(|(i, w)| !WINDOWS.contains(&w.as_str()) || self.windows[..i].contains(w))
        {
            return Err("expected distinct named backup windows for scheduled mode or no windows for manual mode".into());
        }
        self.retention.flags().map(|_| ())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_is_explicit() {
        let mut p = Policy::legacy();
        p.retention = Retention {
            daily: 7,
            ..Default::default()
        };
        assert_eq!(p.retention.flags().unwrap(), ["--keep-daily=7"]);
        for mode in ["manual", "disabled"] {
            p.mode = mode.into();
            assert!(p.validate().is_err());
        }
        p.windows.clear();
        p.mode = "manual".into();
        assert!(p.validate().is_ok());
        p.mode = "scheduled".into();
        assert!(p.validate().is_err());
        p.windows = vec!["night".into(), "night".into()];
        assert!(p.validate().is_err());
        p.retention = Default::default();
        assert!(p.retention.flags().is_err());
        for interval in ["0d", "-3m", "3M", "12", "999999y", "1h", "1.5d"] {
            p.retention.within = Some(interval.into());
            assert!(p.retention.flags().is_err());
        }
        p.retention.within = Some("2d".into());
        assert!(p.retention.flags().is_ok());
    }
}
