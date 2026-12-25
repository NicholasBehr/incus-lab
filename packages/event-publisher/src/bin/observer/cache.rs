//! Only the feed service can write this database. Record and offset advance
//! together, including skipped records and tombstones.
use super::*;
use rusqlite::{OpenFlags, OptionalExtension};
use std::io::{BufRead, BufReader};

const STORE: &str = "/var/lib/incus-observe/events.sqlite";

pub fn read() -> Result<Connection> {
    if !Path::new(STORE).exists() {
        return Err("No cache. Run deploy setup NAME kafka on the trusted workstation.".into());
    }
    let db = Connection::open_with_flags(STORE, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(15))?;
    Ok(db)
}

pub fn initialize(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(15))?;
    db.execute_batch(
        "PRAGMA max_page_count=65536;
         CREATE TABLE IF NOT EXISTS offsets(name TEXT PRIMARY KEY, next INTEGER);
         CREATE TABLE IF NOT EXISTS records(
           id INTEGER PRIMARY KEY AUTOINCREMENT, topic TEXT, subject TEXT, stamp INTEGER,
           expiry INTEGER, data TEXT);
         CREATE INDEX IF NOT EXISTS by_subject ON records(topic,subject,stamp);
         CREATE TABLE IF NOT EXISTS latest(topic TEXT,subject TEXT,id INTEGER,
           PRIMARY KEY(topic,subject));",
    )?;
    Ok(())
}

pub fn ingest(db: &mut Connection, item: Value, at: i64) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute(
        "INSERT OR REPLACE INTO offsets VALUES(?,?)",
        params![
            item["name"].as_str().ok_or("Missing topic")?,
            item["next"].as_i64().ok_or("Missing offset")?
        ],
    )?;
    let rec = &item["record"];
    if let Some(stamp) = rec["time"].as_i64().filter(|s| (1..=at).contains(s)) {
        let topic = rec["topic"].as_str().ok_or("Missing topic")?;
        let subject = format!(
            "{}/{}",
            rec["source"].as_str().ok_or("Missing source")?,
            rec["subject"].as_str().ok_or("Missing subject")?
        );
        let previous = tx
            .query_row(
                "SELECT stamp,data FROM records JOIN latest USING(id)
             WHERE latest.topic=? AND latest.subject=?",
                params![topic, subject],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let data = rec["data"].to_string();
        if !previous.is_some_and(|(old, value)| old > stamp || (old == stamp && value == data)) {
            let expiry = stamp + 1000 * rec["ttl"].as_i64().unwrap_or(300);
            tx.execute(
                "INSERT INTO records VALUES(NULL,?,?,?,?,?)",
                params![topic, subject, stamp, expiry, data],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT OR REPLACE INTO latest VALUES(?,?,?)",
                params![topic, subject, id],
            )?;
            if id % 128 == 0 {
                let pages: i64 = tx.query_row(
                    "SELECT page_count-freelist_count FROM pragma_page_count,pragma_freelist_count",
                    [],
                    |r| r.get(0),
                )?;
                let keep = if pages > 32768 { 64 } else { 50000 };
                tx.execute(
                    "DELETE FROM latest WHERE id IN (SELECT id FROM records WHERE stamp<?)",
                    [at - WEEK],
                )?;
                tx.execute(
                    "DELETE FROM records WHERE (id<=? OR stamp<?) AND id NOT IN (SELECT id FROM latest)",
                    params![id-keep,at-WEEK],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn feed() -> Result<()> {
    let mut db = Connection::open(STORE)?;
    initialize(&db)?;
    let offsets = db
        .prepare("SELECT name,next FROM offsets")?
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, json!(r.get::<_, i64>(1)?)))
        })?
        .collect::<rusqlite::Result<serde_json::Map<_, _>>>()?;
    let mut child = Command::new("events")
        .args([
            "_observe",
            &SOURCES.join(","),
            "/etc/ssl/certs/ca-certificates.crt",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| {
        serde_json::to_writer(child.stdin.take().unwrap(), &offsets)?;
        for line in BufReader::new(child.stdout.take().unwrap()).lines() {
            ingest(&mut db, serde_json::from_str(&line?)?, now()?)?;
        }
        Err("Kafka stream closed".into())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

pub struct Record {
    pub id: i64,
    pub topic: String,
    pub subject: String,
    pub stamp: i64,
    pub fresh: bool,
    pub data: Value,
}

impl Record {
    fn from_row(row: &rusqlite::Row<'_>, prefix: &str, at: i64) -> Result<Self> {
        let stamp = row.get(3)?;
        Ok(Self {
            id: row.get(0)?,
            topic: row.get(1)?,
            subject: row
                .get::<_, String>(2)?
                .strip_prefix(prefix)
                .ok_or("Wrong source")?
                .to_owned(),
            stamp,
            fresh: stamp <= at && at < row.get::<_, i64>(4)?,
            data: serde_json::from_str(&row.get::<_, String>(5)?)?,
        })
    }

    pub fn json(&self, history: bool) -> Value {
        let mut value = json!({
            "id": self.id, "topic": self.topic, "subject": self.subject,
            "time": self.stamp, "data": self.data
        });
        if !history {
            value["fresh"] = json!(self.fresh);
        }
        value
    }
}

pub fn current(db: &Connection, host: &str, at: i64) -> Result<Vec<Record>> {
    let prefix = format!("{host}/");
    let mut stmt = db.prepare(
        "SELECT records.* FROM records JOIN latest USING(id) WHERE instr(records.subject,?)=1",
    )?;
    let mut rows = stmt.query([&prefix])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let item = Record::from_row(row, &prefix, at)?;
        if !item.data.is_null() {
            records.push(item);
        }
    }
    let mut members = std::collections::HashMap::new();
    if let Some(inventory) = records
        .iter()
        .find(|r| r.fresh && r.topic == "inventory" && r.subject == "host")
    {
        for guest in inventory.data["instances"]
            .as_array()
            .ok_or("Invalid inventory")?
        {
            members.insert(
                format!("guest/{}", guest["name"].as_str().ok_or("Invalid guest")?),
                guest["id"].clone(),
            );
        }
    }
    records.retain_mut(|r| {
        if r.subject.starts_with("guest/") {
            match members.get(&r.subject) {
                Some(id) => return id == &r.data["instance_id"],
                None => r.fresh = false,
            }
        }
        true
    });
    Ok(records)
}

pub fn history(
    db: &Connection,
    host: &str,
    name: Option<&str>,
    since: i64,
    limit: i64,
) -> Result<Vec<Record>> {
    let prefix = format!("{host}/");
    let mut stmt = db.prepare(
        "SELECT * FROM records WHERE stamp>=?1 AND instr(subject,?2)=1
           AND (?3 IS NULL OR subject=?2||?3 OR subject=?2||'guest/'||?3)
           ORDER BY id DESC LIMIT ?4",
    )?;
    let mut rows = stmt.query(params![since, prefix, name, limit])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        records.push(Record::from_row(row, &prefix, 0)?);
    }
    Ok(records)
}
