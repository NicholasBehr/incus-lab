//! Operator policy and signed inventory comparisons. All timestamps are UTC.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Inventory {
    pub service: String,
    pub repository: String,
    pub item: String,
    pub profile: String,
    pub trust: String,
    pub writer: String,
    pub transaction: i64,
    pub archives: Catalog,
    pub pairs: Catalog,
    pub revoked: bool,
    pub time: i64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    pub remove: Vec<String>,
    pub hold: Vec<String>,
    pub drill: i64,
    pub full_check: i64,
    pub free_bytes: u64,
    pub reserve_bytes: u64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Audit {
    #[serde(flatten)]
    pub inventory: Inventory,
    pub review: Review,
    pub last_loss: i64,
    pub sequence: u64,
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reclaimed: Option<i64>,
}

impl Review {
    pub fn validate(&self, row: &Inventory) -> Result<()> {
        require(
            (0..=row.time).contains(&self.drill) && (0..=row.time).contains(&self.full_check),
            "Invalid or future review date",
        )?;
        let allowed: BTreeSet<_> = row.archives.values().collect();
        let mut seen = BTreeSet::new();
        for id in self.remove.iter().chain(&self.hold) {
            hexid(id, 64)?;
            require(
                seen.insert(id) && allowed.contains(id),
                "Unknown, duplicate or held review ID",
            )?;
        }
        let removed: BTreeSet<_> = self.remove.iter().collect();
        let mut kept = false;
        for (point, image) in &row.pairs {
            let point = row.archives.get(point).ok_or("missing recovery point")?;
            let image = row.archives.get(image).ok_or("missing paired image")?;
            if !removed.contains(point) {
                kept = true;
                require(!removed.contains(image), "Would remove a required image")?;
            }
        }
        require(kept, "Would remove the last recovery point")
    }
}

impl Audit {
    pub fn blockers(&self, time: i64) -> Vec<&'static str> {
        let checks = &self.review;
        let mut result = vec![];
        if time.saturating_sub(checks.drill) > 90 * DAY {
            result.push("restore drill overdue")
        }
        if time.saturating_sub(checks.full_check) > 40 * DAY {
            result.push("full verification overdue")
        }
        if checks.reserve_bytes == 0 || checks.free_bytes <= checks.reserve_bytes {
            result.push("insufficient or unknown capacity")
        }
        if self.last_loss != 0 && time.saturating_sub(self.last_loss) < 30 * DAY {
            result.push("30-day deletion grace")
        }
        if !checks.hold.is_empty() {
            result.push("recovery hold")
        }
        if self.inventory.revoked {
            result.push("retired history")
        }
        result
    }
    pub fn reclaim_ready(&self, row: &Inventory, time: i64) -> Result<()> {
        let old = &self.inventory;
        require(
            !old.revoked
                && old.archives == row.archives
                && old.transaction == row.transaction
                && old.pairs == row.pairs
                && self.review.remove.is_empty()
                && (0..=31 * DAY).contains(&time.saturating_sub(old.time)),
            "Compact requires a current unchanged audit with no outstanding removals.",
        )?;
        require(
            self.last_loss > 0 && self.last_loss <= time - 30 * DAY,
            "No independently observed deletion past the 30-day grace period.",
        )?;
        let blockers = self.blockers(time);
        require(
            blockers.is_empty(),
            &format!("Reclaim blocked by {}", blockers.join(", ")),
        )
    }
}

pub(super) fn compare(
    previous: Option<&Audit>,
    row: &Inventory,
) -> (Vec<String>, Vec<&'static str>) {
    let Some(previous) = previous else {
        return (vec![], vec!["missing baseline"]);
    };
    let old = &previous.inventory;
    let mut issues = vec![];
    if old.repository != row.repository {
        issues.push("repository changed")
    }
    if old.item != row.item {
        issues.push("item changed")
    }
    if old.profile != row.profile {
        issues.push("profile changed")
    }
    if old.writer != row.writer {
        issues.push("writer changed")
    }
    if row.transaction < old.transaction || row.time < old.time {
        issues.push("transaction or time regressed")
    }
    if old.revoked && !row.revoked {
        issues.push("revoked writer returned")
    }
    let removed: Vec<_> = old
        .archives
        .keys()
        .filter(|k| !row.archives.contains_key(*k))
        .cloned()
        .collect();
    if old
        .archives
        .iter()
        .any(|(k, v)| row.archives.get(k).is_some_and(|cur| cur != v))
    {
        issues.push("archive ID replaced")
    }
    if removed
        .iter()
        .any(|k| !previous.review.remove.contains(&old.archives[k]))
    {
        issues.push("unexplained loss")
    }
    if old.archives != row.archives && row.transaction == old.transaction {
        issues.push("inventory changed without writer transaction")
    }
    (removed, issues)
}

pub fn stamp(time: i64) -> Result<String> {
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: gmtime_r initializes the caller-owned tm on success.
    let date = unsafe {
        require(
            !libc::gmtime_r(&time, tm.as_mut_ptr()).is_null(),
            "invalid UTC time",
        )?;
        tm.assume_init()
    };
    Ok(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        date.tm_year + 1900,
        date.tm_mon + 1,
        date.tm_mday,
        date.tm_hour,
        date.tm_min,
        date.tm_sec
    ))
}

fn date(value: &str) -> Result<i64> {
    let error = "Use a valid UTC date in YYYY-MM-DD format";
    require(matches("[0-9]{4}-[0-9]{2}-[0-9]{2}", value), error)?;
    // SAFETY: libc::tm is a C struct of integers and a nullable pointer.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = value[..4].parse::<i32>()? - 1900;
    tm.tm_mon = value[5..7].parse::<i32>()? - 1;
    tm.tm_mday = value[8..].parse()?;
    // SAFETY: the initialized structure is exclusively borrowed for normalization.
    let time = unsafe { libc::timegm(&mut tm) };
    require(time >= 0 && stamp(time)?.starts_with(value), error)?;
    Ok(time)
}

pub(super) fn interactive_review(row: &Inventory, previous: &Review) -> Result<Review> {
    let mut held: BTreeSet<_> = previous.hold.iter().cloned().collect();
    let mut ids = vec![];
    println!("  #  TYPE   CAPTURE (UTC)        ARCHIVE ID    ROOT IMAGE    PRIOR REVIEW");
    for (name, ident) in row.archives.iter().rev() {
        ids.push(ident);
        let (kind, stamp, image) = if let Some(image) = row.pairs.get(name) {
            ("point", crate::workstation::point_time(name)?, image)
        } else {
            ("image", "-".to_owned(), name)
        };
        let image = hexid(image.rsplit('-').next().ok_or("missing image")?, 64)?;
        let flag = if held.contains(ident) {
            "held"
        } else if previous.remove.contains(ident) {
            "removal approved"
        } else {
            ""
        };
        println!(
            "{:3}  {kind:5}  {stamp:19}  {:.12}  {:.12}  {flag}",
            ids.len(),
            ident,
            image
        );
    }
    let pick = |q: &str| -> Result<BTreeSet<String>> {
        let raw = prompt(&format!("{q} (comma-separated rows, Enter for none) > "))?;
        if raw.is_empty() {
            return Ok(BTreeSet::new());
        }
        raw.split(',')
            .map(|v| {
                let index = v
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| ids.get(i))
                    .ok_or("Invalid row selection")?;
                Ok((*index).clone())
            })
            .collect()
    };
    if !held.is_empty() {
        let released = pick("Release existing holds")?;
        require(released.is_subset(&held), "Only held rows can be released")?;
        held.retain(|id| !released.contains(id));
    }
    held.extend(pick("Add holds")?);
    let remove = pick("Approve removals from the host prune preview")?;
    let ask_date = |label: &str, old: i64| -> Result<i64> {
        let display = if old == 0 {
            "unknown".to_owned()
        } else {
            stamp(old)?[..10].to_owned()
        };
        let raw = prompt(&format!(
            "{label} UTC (YYYY-MM-DD, Enter keeps {display}) > "
        ))?;
        if raw.is_empty() {
            Ok(old)
        } else {
            date(&raw)
        }
    };
    let capacity = |label: &str| -> Result<u64> {
        let raw = prompt(&format!("{label} (whole GiB, Enter records unknown) > "))?;
        if raw.is_empty() {
            return Ok(0);
        }
        raw.parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(1 << 30))
            .ok_or_else(|| "Expected a whole number of GiB".into())
    };
    Ok(Review {
        hold: held.into_iter().collect(),
        remove: remove.into_iter().collect(),
        full_check: ask_date("Full data check", previous.full_check)?,
        drill: ask_date("Restore drill", previous.drill)?,
        free_bytes: capacity("Free storage")?,
        reserve_bytes: capacity("Required reserve")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utc_dates() {
        assert_eq!(date("1970-01-01").unwrap(), 0);
        assert!(date("2024-02-29").is_ok());
        for d in ["2023-02-29", "2026-13-01", "2026-04-31", "2026-1-1", "-1"] {
            assert!(date(d).is_err())
        }
    }
    #[test]
    fn protect_pairs_and_holds() {
        let ids = ["a", "b", "c"].map(|c| c.repeat(64));
        let row = Inventory {
            archives: ["a", "b", "i"]
                .map(String::from)
                .into_iter()
                .zip(ids.clone())
                .collect(),
            pairs: ["a", "b"].map(|k| (k.into(), "i".into())).into(),
            ..Default::default()
        };
        let mut review = Review {
            remove: vec![ids[0].clone()],
            ..Default::default()
        };
        assert!(review.validate(&row).is_ok());
        for id in &ids {
            review.remove.push(id.clone());
            assert!(review.validate(&row).is_err());
            review.remove.pop();
        }
        review.hold.push(ids[0].clone());
        assert!(review.validate(&row).is_err());
    }
    #[test]
    fn grace_and_hold_block_reclaim() {
        let time = 100 * DAY;
        let mut prior = Audit {
            inventory: Inventory {
                time,
                ..Default::default()
            },
            last_loss: time - 30 * DAY,
            review: Review {
                drill: time,
                full_check: time,
                free_bytes: 2,
                reserve_bytes: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(prior.reclaim_ready(&prior.inventory, time).is_ok());
        prior.last_loss += 1;
        assert!(prior.reclaim_ready(&prior.inventory, time).is_err());
        prior.last_loss -= 1;
        prior.review.hold.push("held".into());
        assert!(prior.reclaim_ready(&prior.inventory, time).is_err());
        prior.review.hold.clear();
        assert!(prior
            .reclaim_ready(&prior.inventory, time + 32 * DAY)
            .is_err());
    }

    #[test]
    fn inventory_drift_and_replays_block_release() {
        let prior = Audit {
            inventory: Inventory {
                archives: [("point".to_owned(), "a".repeat(64))].into(),
                time: 10,
                transaction: 2,
                revoked: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut row = prior.inventory.clone();
        assert_eq!(compare(None, &row).1, ["missing baseline"]);
        assert!(compare(Some(&prior), &row).1.is_empty());
        row.archives.insert("point".into(), "b".repeat(64));
        assert_eq!(
            compare(Some(&prior), &row).1,
            [
                "archive ID replaced",
                "inventory changed without writer transaction"
            ]
        );
        row.archives.clear();
        row.transaction += 1;
        assert_eq!(compare(Some(&prior), &row).1, ["unexplained loss"]);
        row = prior.inventory.clone();
        row.revoked = false;
        row.transaction = 1;
        row.writer = "new".into();
        assert_eq!(
            compare(Some(&prior), &row).1,
            [
                "writer changed",
                "transaction or time regressed",
                "revoked writer returned"
            ]
        );
    }

    #[test]
    fn reject_invalid_review_fields() {
        let review = json!(Review::default());
        for (field, bad) in [
            ("hold", json!(true)),
            ("reserve_bytes", json!(-1)),
            ("free_bytes", json!(false)),
            ("extra", json!(1)),
            ("full_check", json!(0.25)),
        ] {
            let mut v = review.clone();
            v[field] = bad;
            assert!(serde_json::from_value::<Review>(v).is_err());
        }
    }
}
