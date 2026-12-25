//! Explicit partition assignment. The local store owns the offsets.
use super::*;
use event_contract::release::{ReleaseHint, TOPIC};
use rdkafka::{
    consumer::{BaseConsumer, Consumer},
    error::RDKafkaErrorCode,
    Message, Offset, TopicPartitionList,
};
use std::time::Duration;

fn parse(
    sources: &str,
    name: &str,
    key: &[u8],
    payload: Option<&[u8]>,
    time: u64,
) -> Option<Value> {
    if name == TOPIC {
        let hint: ReleaseHint = serde_json::from_slice(payload?).ok()?;
        hint.validate("NicholasBehr/incus-lab", key).ok()?;
        return Some(
            json!({"source":sources.split(',').next()?,"topic":"releases","subject":"github","time":time,"data":hint}),
        );
    }
    let (host, _) = std::str::from_utf8(key).ok()?.split_once('/')?;
    if !sources.split(',').any(|source| source == host) {
        return None;
    }
    let topic = ALL.into_iter().find(|t| t.name() == name)?;
    if payload.is_none() && matches!(topic, Topic::Health | Topic::Deployment | Topic::Backup) {
        let guest = std::str::from_utf8(key)
            .ok()?
            .strip_prefix(&format!("{host}/guest/"))?;
        return valid(guest).then(||json!({"source":host,"topic":topic.label(),"subject":format!("guest/{guest}"),"time":time,"data":null}));
    }
    let obs: Observation = serde_json::from_slice(payload?).ok()?;
    if obs.key().as_bytes() != key || obs.observed_at_ms > now() {
        return None;
    }
    // Historical records are useful too. The cache enforces expiry on reads.
    topic.validate(&obs, host, obs.observed_at_ms).ok()?;
    Some(
        json!({"source":host,"topic":topic.label(),"time":obs.observed_at_ms,"subject":obs.subject,"ttl":obs.valid_for_seconds,"data":obs.data}),
    )
}

pub fn consume(host: &str, ca: &str) -> Result<()> {
    if !host.split(',').all(valid) {
        return Err("invalid source".into());
    }
    let offsets: Value = serde_json::from_reader(io::stdin())?;
    let c: BaseConsumer = delivery::host_config(&endpoint(&Value::Null)?, ca)?
        .set("group.id", "t3-observe")
        .set("enable.auto.commit", "false")
        .set("enable.auto.offset.store", "false")
        .set("auto.offset.reset", "earliest")
        .set("queued.max.messages.kbytes", "2048")
        .set("fetch.max.bytes", "1048576")
        .create()?;
    let mut list = TopicPartitionList::new();
    for name in ALL.into_iter().map(Topic::name).chain([TOPIC.to_string()]) {
        if !permitted(&name, 'r')? {
            continue;
        }
        let (low, high) = c.fetch_watermarks(&name, 0, Duration::from_secs(10))?;
        let offset = offsets[&name]
            .as_i64()
            .filter(|n| (low..=high).contains(n))
            .unwrap_or_else(|| low.max(high - 512));
        list.add_partition_offset(&name, 0, Offset::Offset(offset))?;
    }
    if list.count() == 0 {
        return Err("no readable topics".into());
    }
    if offsets["probe"] == true {
        return Ok(());
    }
    c.assign(&list)?;
    while let Some(result) = c.poll(Duration::from_secs(240)) {
        let msg = match result {
            Err(e)
                if e.rdkafka_error_code() == Some(RDKafkaErrorCode::GroupAuthorizationFailed) =>
            {
                continue
            }
            result => result?,
        };
        let rec = msg
            .key()
            .filter(|key| key.len() <= 512 && msg.payload_len() <= 524288)
            .and_then(|key| {
                parse(
                    host,
                    msg.topic(),
                    key,
                    msg.payload(),
                    msg.timestamp().to_millis().unwrap_or_default().max(0) as u64,
                )
            });
        println!(
            "{}",
            json!({"name":msg.topic(),"next":msg.offset()+1,"record":rec})
        );
    }
    Err("observation stream idle".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verify_source_key_and_deletion() {
        let t = "incus.health.v1";
        let obs=json!({"schema":1,"source":"lab","subject":"host","observed_at_ms":1,"valid_for_seconds":120,"data":{"system":"running","incus_available":true,"status":"healthy"}}).to_string();
        assert!(parse("lab", t, b"lab/host", Some(obs.as_bytes()), 2).is_some());
        assert!(parse("lab", t, b"lab/guest/foo", Some(obs.as_bytes()), 2).is_none());
        assert_eq!(
            parse("other,lab", t, b"lab/host", Some(obs.as_bytes()), 2).unwrap()["source"],
            "lab"
        );
        assert!(parse("other", t, b"lab/host", Some(obs.as_bytes()), 2).is_none());
        assert!(parse("lab", t, b"lab/guest/foo", None, 2).is_some());
        assert!(parse("lab", t, b"else/guest/foo", None, 2).is_none());
    }
}
