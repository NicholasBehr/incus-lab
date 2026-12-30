//! Synthetic contract simulator. Only --lifecycle-test runs disposable Incus operations.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};

mod distribution;
type Map<T> = BTreeMap<String, T>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    schema: u32,
    project: String,
    id: String,
    system: String,
    guests: Map<Guest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Guest {
    service: String,
    protected: Vec<String>,
}

// Inputs represent outcomes of independent checks, not self-asserted flags
// from an inventory. A failed lookup must never become ConfirmedUnused.
#[derive(Debug, PartialEq, Eq, Clone)]
enum Evidence {
    ConfirmedUnused,
    Installed {
        system: String,
        key: String,
    },
    Guest {
        owner: String,
        key: String,
        service: String,
        protected: Vec<String>,
        repository: String,
        escrow_repository: String,
        state: State,
    },
    Interrupted,
    Revoked,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum State {
    ReservedEmpty,
    Running,
    HistoryWithoutInstance,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Action {
    Pair,
    AwaitHost,
    Provision,
    Reconcile,
    Recover,
    Current,
    Resume,
    Review,
    Orphan,
}

impl Action {
    fn summary(self) -> &'static str {
        match self {
            Self::Pair => "Pair new installation",
            Self::AwaitHost => "Wait for host enrollment",
            Self::Provision => "Provision guest",
            Self::Reconcile => "Host can create guest",
            Self::Recover => "Select recovery point",
            Self::Current => "Provisioned",
            Self::Resume => "Inspect interrupted operation",
            Self::Review => "Review missing or conflicting evidence",
            Self::Orphan => "Orphaned record",
        }
    }
    fn steps(self) -> &'static str {
        match self {
            Self::Pair => "Boot the verified installer and select this host. Compare the installation key fingerprint at the console. Approve the signed assignment. Verify every physical disk before locally confirming installation. Enroll fresh machine identities and verify the first boot.",
            Self::AwaitHost => "Complete host pairing and first boot before issuing guest credentials.",
            Self::Provision => "Reserve the deployment ID. Create a dedicated encrypted Borg repository and restricted writer. Verify access and read back independent 1Password escrow. Seal credentials to the current host key and publish the signed assignment. The host verifies it, creates the guest locally and checks health and the first backup.",
            Self::Reconcile => "The host rechecks ownership, reservation, empty history and local absence under the lifecycle lock before creating the guest.",
            Self::Recover => "Preserve the repository. Restore an approved paired image and data point with the old owner fenced. Never initialize an empty guest.",
            Self::Current => "No provisioning changes. The host continues normal reconciliation.",
            Self::Resume => "Reconcile the existing reservation, writer, repository and escrow before resuming. Do not allocate a second repository.",
            Self::Review => "Stop. Verify ownership, current installation, revocation, escrow and storage evidence independently.",
            Self::Orphan => "Preserve all data. Review the assignment history before any explicit retirement.",
        }
    }
}

struct Row {
    description: String,
    action: Action,
}

fn plan(hosts: &Map<Host>, evidence: &Map<Evidence>) -> Result<Map<Row>, &'static str> {
    use Action::*;
    use Evidence::*;
    let mut rows = Map::new();
    for (id, h) in hosts {
        if h.schema != 1
            || h.project != "test"
            || h.id != *id
            || !(h.system == "incus" || (h.system == "gateway" && h.guests.is_empty()))
        {
            return Err("expected a synthetic test inventory");
        }
        let (action, active_key) = match evidence.get(id) {
            Some(ConfirmedUnused) => (Pair, None),
            Some(Installed { system, key }) if *system == h.system && !key.is_empty() => {
                (Current, Some(key))
            }
            Some(Interrupted) => (Resume, None),
            _ => (Review, None),
        };
        if rows
            .insert(
                id.clone(),
                Row {
                    description: format!("{} host", h.system),
                    action,
                },
            )
            .is_some()
        {
            return Err("duplicate deployment ID");
        }
        for (child, g) in &h.guests {
            let action = match evidence.get(child) {
                Some(ConfirmedUnused) if active_key.is_some() => Provision,
                Some(ConfirmedUnused) if action == Pair => AwaitHost,
                Some(Interrupted) => Resume,
                Some(Guest {
                    owner,
                    key,
                    service,
                    protected,
                    repository,
                    escrow_repository,
                    state,
                }) if owner == id
                    && Some(key) == active_key
                    && service == &g.service
                    && protected == &g.protected
                    && !repository.is_empty()
                    && repository == escrow_repository
                    && !evidence.iter().any(|(other, item)| {
                        other != child
                            && matches!(item, Guest { repository: r, .. } if r == repository)
                    }) =>
                {
                    match state {
                        State::ReservedEmpty => Reconcile,
                        State::Running => Current,
                        State::HistoryWithoutInstance => Recover,
                    }
                }
                _ => Review,
            };
            let description = format!("{} on {} ({})", g.service, id, g.protected.join(", "));
            if rows
                .insert(
                    child.clone(),
                    Row {
                        description,
                        action,
                    },
                )
                .is_some()
            {
                return Err("duplicate deployment ID");
            }
        }
    }
    for (id, record) in evidence {
        if !rows.contains_key(id) && *record != ConfirmedUnused {
            rows.insert(
                id.clone(),
                Row {
                    description: "unassigned".into(),
                    action: Orphan,
                },
            );
        }
    }
    Ok(rows)
}

fn example() -> Map<Evidence> {
    use Evidence::*;
    Map::from([
        ("physical".into(), ConfirmedUnused),
        ("exit".into(), ConfirmedUnused),
        (
            "vm".into(),
            Installed {
                system: "incus".into(),
                key: "fixture-key".into(),
            },
        ),
        ("documents".into(), ConfirmedUnused),
        ("archive".into(), ConfirmedUnused),
        (
            "events".into(),
            Guest {
                owner: "vm".into(),
                key: "fixture-key".into(),
                service: "kafka".into(),
                protected: vec!["persist".into()],
                repository: "fixture-repo".into(),
                escrow_repository: "fixture-repo".into(),
                state: State::Running,
            },
        ),
    ])
}

// Show each decision independently. No state or authority survives this process.
fn walkthrough(hosts: &Map<Host>) -> Result<(), &'static str> {
    let mut evidence = example();
    let show = |stage: &str, facts: &Map<Evidence>| -> Result<(), &'static str> {
        let rows = plan(hosts, facts)?;
        let row = rows.get("documents").ok_or("missing documents fixture")?;
        println!("{stage:38} {}", row.action.summary());
        Ok(())
    };
    show("Host has no installation", &evidence)?;
    evidence.insert(
        "physical".into(),
        Evidence::Installed {
            system: "incus".into(),
            key: "new-installation".into(),
        },
    );
    show("Installation paired and verified", &evidence)?;
    evidence.insert("documents".into(), Evidence::Interrupted);
    show("Interrupted before escrow readback", &evidence)?;
    for (stage, state) in [
        (
            "Escrow verified, fresh grant published",
            State::ReservedEmpty,
        ),
        ("First health check and backup passed", State::Running),
        (
            "Instance absent, history present",
            State::HistoryWithoutInstance,
        ),
    ] {
        evidence.insert(
            "documents".into(),
            Evidence::Guest {
                owner: "physical".into(),
                key: "new-installation".into(),
                service: "paperless".into(),
                protected: vec!["persist".into(), "data".into()],
                repository: "docs-repo".into(),
                escrow_repository: "docs-repo".into(),
                state,
            },
        );
        show(stage, &evidence)?;
    }
    evidence.insert("physical".into(), Evidence::Revoked);
    show("Host installation revoked", &evidence)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() > 1 {
        return Err(
            "usage: provision-demo [deployment-id | --walkthrough | --distribution | --lifecycle-test | --host-loop | --host-once]".into(),
        );
    }
    let inventory = std::fs::read(
        option_env!("DEMO_INVENTORY").ok_or("run via nix run path:.#provision-demo")?,
    )?;
    let hosts = serde_json::from_slice(&inventory)?;
    if args.first().is_some_and(|arg| arg == "--distribution") {
        return distribution::demo(&hosts, false);
    }
    if args.first().is_some_and(|arg| arg == "--lifecycle-test") {
        return distribution::lifecycle_test();
    }
    if let Some(arg @ ("--host-loop" | "--host-once")) = args.first().map(String::as_str) {
        return distribution::agent::serve(&hosts, arg == "--host-once");
    }
    let rows = plan(&hosts, &example())?;
    println!("Synthetic test inventory. Read-only preview. No credentials or network access.");
    if args.first().is_some_and(|arg| arg == "--walkthrough") {
        return Ok(walkthrough(&hosts)?);
    }
    let selected = if let Some(id) = args.first() {
        id.clone()
    } else {
        for (id, row) in &rows {
            println!("{id:14} {:38} {}", row.description, row.action.summary());
        }
        if !io::stdin().is_terminal() {
            return Ok(());
        }
        print!("Deployment ID to inspect (Enter to exit) > ");
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if input.trim().is_empty() {
            return Ok(());
        }
        input.trim().to_owned()
    };
    let row = rows.get(&selected).ok_or("unknown deployment ID")?;
    println!(
        "{} — {}\n{}\n{}",
        selected,
        row.description,
        row.action.summary(),
        row.action.steps()
    );
    Ok(())
}

#[cfg(test)]
mod tests;
