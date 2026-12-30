use super::*;

fn hosts() -> Map<Host> {
    serde_json::from_str(
        r#"{"vm":{"id":"vm","schema":1,"system":"incus","project":"test",
        "guests":{"events":{"service":"kafka","protected":["persist"]}}}}"#,
    )
    .unwrap()
}

fn action(e: &Map<Evidence>) -> Action {
    plan(&hosts(), e).unwrap()["events"].action
}

#[test]
fn unknown_is_not_unused() {
    let mut e = example();
    assert_eq!(action(&e), Action::Current);
    e.remove("events");
    assert_eq!(action(&e), Action::Review);
    e.insert("events".into(), Evidence::ConfirmedUnused);
    assert_eq!(action(&e), Action::Provision);
    e.insert("vm".into(), Evidence::ConfirmedUnused);
    assert_eq!(action(&e), Action::AwaitHost);
    assert_eq!(plan(&hosts(), &e).unwrap()["vm"].action, Action::Pair);
}

#[test]
fn fresh_and_recovery_are_distinct() {
    let mut e = example();
    for (value, expected) in [
        (State::ReservedEmpty, Action::Reconcile),
        (State::HistoryWithoutInstance, Action::Recover),
    ] {
        if let Evidence::Guest { state, .. } = e.get_mut("events").unwrap() {
            *state = value;
        }
        assert_eq!(action(&e), expected);
    }
    e.insert("events".into(), Evidence::Interrupted);
    assert_eq!(action(&e), Action::Resume);
    e.insert("events".into(), Evidence::Revoked);
    assert_eq!(action(&e), Action::Review);
}

#[test]
fn mismatches_block_creation() {
    for field in [
        "owner",
        "key",
        "service",
        "protected",
        "escrow",
        "repository",
    ] {
        let mut e = example();
        if let Evidence::Guest {
            owner,
            key,
            service,
            protected,
            escrow_repository,
            repository,
            state,
        } = e.get_mut("events").unwrap()
        {
            *state = State::ReservedEmpty;
            match field {
                "owner" => owner.clear(),
                "key" => key.clear(),
                "service" => service.clear(),
                "protected" => protected.clear(),
                "escrow" => escrow_repository.clear(),
                _ => repository.clear(),
            }
        }
        assert_eq!(action(&e), Action::Review);
    }
}

#[test]
fn orphan_cannot_share_repository() {
    let mut e = example();
    e.insert("old".into(), e["events"].clone());
    assert_eq!(action(&e), Action::Review);
    assert_eq!(plan(&hosts(), &e).unwrap()["old"].action, Action::Orphan);
}

#[test]
fn reject_production_and_gateway_children() {
    let mut h = hosts();
    h.get_mut("vm").unwrap().project = "prod".into();
    assert!(plan(&h, &example()).is_err());
    let mut h = hosts();
    h.get_mut("vm").unwrap().system = "gateway".into();
    assert!(plan(&h, &example()).is_err());
}
