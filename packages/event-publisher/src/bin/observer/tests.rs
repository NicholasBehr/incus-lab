use super::*;
use cache::{current, history, ingest};
use dispatch::{deliver, evaluate, queue, register};

const HOST: &str = SOURCES[0];
const START: i64 = 1_800_000_000_000;

fn databases() -> Result<(Connection, Connection)> {
    let feed = Connection::open_in_memory()?;
    cache::initialize(&feed)?;
    let db = Connection::open_in_memory()?;
    dispatch::initialize(&db)?;
    Ok((feed, db))
}
fn send(
    feed: &mut Connection,
    source: &str,
    topic: &str,
    subject: &str,
    stamp: i64,
    data: Value,
) -> Result<()> {
    ingest(
        feed,
        json!({"name":topic,"next":2,"record":{
            "source":source,"topic":topic,"subject":subject,"time":stamp,"ttl":120,"data":data
        }}),
        stamp,
    )
}

fn queued(db: &Connection) -> i64 {
    db.query_row(
        "SELECT count(*) FROM deliveries WHERE status IN ('queued','pending')",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn inventory_expiry_hosts_and_tombstones() -> Result<()> {
    let (mut feed, _) = databases()?;
    send(
        &mut feed,
        HOST,
        "health",
        "guest/app",
        START,
        json!({"instance_id":"old","status":"healthy"}),
    )?;
    assert!(!current(&feed, HOST, START)?[0].fresh);
    send(
        &mut feed,
        HOST,
        "inventory",
        "host",
        START,
        json!({"instances":[{"name":"app","id":"old"}]}),
    )?;
    assert!(current(&feed, HOST, START)?.iter().all(|r| r.fresh));
    assert!(current(&feed, HOST, START + 120_000)?
        .iter()
        .all(|r| !r.fresh));
    send(
        &mut feed,
        "lab-b",
        "inventory",
        "host",
        START,
        json!({"instances":[{"name":"app","id":"b"}]}),
    )?;
    send(
        &mut feed,
        "lab-b",
        "health",
        "guest/app",
        START,
        json!({"instance_id":"b","status":"unhealthy"}),
    )?;
    let rows = current(&feed, HOST, START)?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r.data["status"] == "healthy"));
    assert!(current(&feed, "lab-b", START)?
        .iter()
        .any(|r| r.data["status"] == "unhealthy"));
    let records = history(&feed, HOST, Some("app"), START, 100)?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].data["instance_id"], "old");
    send(
        &mut feed,
        HOST,
        "inventory",
        "host",
        START + 5,
        json!({"instances":[{"name":"app","id":"new"}]}),
    )?;
    assert_eq!(current(&feed, HOST, START + 5)?.len(), 1);
    send(
        &mut feed,
        HOST,
        "health",
        "guest/app",
        START + 10,
        Value::Null,
    )?;
    send(
        &mut feed,
        HOST,
        "health",
        "guest/app",
        START + 9,
        json!({"instance_id":"new","status":"healthy"}),
    )?;
    assert_eq!(current(&feed, HOST, START + 12)?.len(), 1);
    Ok(())
}

#[test]
fn offsets_and_retention() -> Result<()> {
    let (mut feed, _) = databases()?;
    for i in 0..128 {
        send(
            &mut feed,
            HOST,
            "health",
            "host",
            START + i,
            json!({"status":"healthy"}),
        )?;
    }
    ingest(
        &mut feed,
        json!({"name":"health","next":999,"record":null}),
        START + 130,
    )?;
    assert_eq!(
        feed.query_row("SELECT next FROM offsets WHERE name='health'", [], |r| r
            .get::<_, i64>(0))?,
        999
    );
    assert_eq!(history(&feed, HOST, None, START, 1000)?.len(), 128);
    assert!(ingest(
        &mut feed,
        json!({"name":"health","next":1000,"record":{"time":START}}),
        START
    )
    .is_err());
    assert_eq!(
        feed.query_row("SELECT next FROM offsets WHERE name='health'", [], |r| r
            .get::<_, i64>(0))?,
        999
    );
    for i in 0..128 {
        send(
            &mut feed,
            HOST,
            "health",
            "host",
            START + 2 * WEEK + i,
            json!({"status":"healthy"}),
        )?;
    }
    assert_eq!(history(&feed, HOST, None, START, 1000)?.len(), 128);
    Ok(())
}

#[test]
fn watches_survive_restart_and_match_new_job_once() -> Result<()> {
    let (mut feed, _) = databases()?;
    let path = std::env::temp_dir().join(format!("observe-watch-{}.sqlite", std::process::id()));
    std::fs::File::create_new(&path)?;
    let db = Connection::open(&path)?;
    dispatch::initialize(&db)?;
    register(
        &db,
        &[],
        HOST,
        "backup",
        None,
        "completed",
        (START, "thread-a"),
    )?;
    drop(db);
    let mut db = Connection::open(&path)?;
    dispatch::initialize(&db)?;
    for i in [-1, 1, 2] {
        send(
            &mut feed,
            HOST,
            "operations",
            "host",
            START + 20 + i,
            json!({"backup":{"latest":{"state":"completed","id":i.to_string(),"finished_ms":START+i}}}),
        )?;
        let rows = current(&feed, HOST, START + 30)?;
        evaluate(&mut db, &rows, &[], "lab-b", START + 30)?;
        if i == 1 {
            assert_eq!(queued(&db), 0);
        }
        evaluate(&mut db, &rows, &[], HOST, START + 30)?;
        assert_eq!(queued(&db), i64::from(i > 0));
    }
    send(
        &mut feed,
        HOST,
        "backup",
        "host",
        START + 40,
        json!({"status":"failed"}),
    )?;
    let snapshot = current(&feed, HOST, START + 40)?;
    assert!(dispatch::state(
        snapshot.iter().find(|r| r.topic == "backup").unwrap(),
        "backup"
    )
    .is_none());
    drop(db);
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn sustain_cooldown_and_replacement_identity() -> Result<()> {
    let (mut feed, mut db) = databases()?;
    let rules = [
        json!({"name":"critical","topic":"health","condition":"unhealthy","sustain":300,"cooldown":3600}),
    ];
    for i in [0, 90, 240, 330, 420, 510, 540, 600] {
        let at = START + i * 1000;
        send(
            &mut feed,
            HOST,
            "health",
            "host",
            at,
            json!({"status":"unhealthy","untrusted":"evil"}),
        )?;
        evaluate(&mut db, &current(&feed, HOST, at)?, &rules, HOST, at)?;
        assert_eq!(queued(&db), i64::from(i >= 540));
    }
    for i in (0..=600).step_by(60) {
        let at = START + i * 1000 + 20;
        let id = if i < 300 { "new" } else { "replacement" };
        send(
            &mut feed,
            HOST,
            "inventory",
            "host",
            at,
            json!({"instances":[{"name":"app","id":id}]}),
        )?;
        send(
            &mut feed,
            HOST,
            "health",
            "guest/app",
            at,
            json!({"instance_id":id,"status":"unhealthy"}),
        )?;
        evaluate(&mut db, &current(&feed, HOST, at)?, &rules, HOST, at)?;
        assert_eq!(queued(&db), 1 + i64::from(i == 600));
    }
    deliver(&mut db, START + 800_000, |prompt| {
        assert!(prompt.contains("critical guest/app"));
        assert!(!prompt.contains("evil"));
        Ok("thread-id".into())
    })?;
    assert_eq!(queued(&db), 0);
    Ok(())
}

#[test]
fn coalesce_cap_expire_and_never_replay_ambiguous_delivery() -> Result<()> {
    let (_, mut db) = databases()?;
    queue(&db, "notice", START)?;
    deliver(&mut db, START, |_| Ok("thread-id".into()))?;
    deliver(&mut db, START, |_| panic!("sent twice"))?;
    queue(&db, "timeout", START)?;
    deliver(&mut db, START, |_| Err("timeout".into()))?;
    deliver(&mut db, START, |_| panic!("retried ambiguous delivery"))?;
    for _ in 0..41 {
        queue(&db, "notice", START + 100)?;
    }
    let mut attempts = 0;
    let mut success = |_: &str| {
        attempts += 1;
        Ok("thread-id".into())
    };
    for i in 0..5 {
        deliver(&mut db, START + 100 + i, &mut success)?;
    }
    assert_eq!(queued(&db), 1);
    queue(&db, "new", START + 3_599_999)?;
    deliver(&mut db, START + 3_599_999, &mut success)?;
    assert_eq!(queued(&db), 1);
    deliver(&mut db, START + 3_600_000, &mut success)?;
    assert_eq!(attempts, 5);
    assert_eq!(queued(&db), 0);
    Ok(())
}

#[test]
fn watch_burst_is_bound_once_and_never_launched_as_diagnostics() -> Result<()> {
    let (mut feed, mut db) = databases()?;
    for n in 0..120 {
        let thread = format!("thread-{n}");
        let id = dispatch::register(&db, &[], HOST, "health", None, "healthy", (START, &thread))?;
        assert!(dispatch::cancel(&db, id, Some("other")).is_err());
        if n % 2 == 0 {
            dispatch::cancel(&db, id, Some(&thread))?;
        }
    }
    send(
        &mut feed,
        HOST,
        "health",
        "host",
        START + 1,
        json!({"status":"healthy","untrusted":"evil"}),
    )?;
    let rows = current(&feed, HOST, START + 1)?;
    for i in 1..=100 {
        evaluate(&mut db, &rows, &[], HOST, START + i)?;
    }
    assert_eq!(queued(&db), 60);
    let unique:i64=db.query_row("SELECT COUNT(DISTINCT request) FROM bindings JOIN deliveries ON deliveries.id=delivery WHERE detail NOT LIKE '%evil%' AND origin='thread-'||(watch-1)",[],|r| r.get(0))?;
    assert_eq!(unique, 60);
    deliver(&mut db, START + 100, |_| panic!("wrong channel"))?;
    evaluate(&mut db, &[], &[], HOST, START + 2 * WEEK + 1)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM bindings", [], |r| r.get::<_, i64>(0))?,
        0
    );
    Ok(())
}
