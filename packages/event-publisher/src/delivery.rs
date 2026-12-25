use super::*;
use rdkafka::{
    producer::{BaseProducer, BaseRecord, DeliveryResult, Producer, ProducerContext},
    ClientConfig, ClientContext,
};
use std::{
    io::{BufRead, Read},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
#[derive(Default)]
struct Receipts(AtomicUsize);
impl ClientContext for Receipts {}
impl ProducerContext for Receipts {
    type DeliveryOpaque = ();
    fn delivery(&self, result: &DeliveryResult<'_>, _: ()) {
        match result {
            Ok(_) => {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            Err((e, _)) => eprintln!("Kafka write failed: {e}"),
        }
    }
}
fn credential(input: &str) -> Result<&str> {
    let line = input.strip_suffix('\n').unwrap_or(input);
    if line.is_empty() || line.len() > 256 || !line.bytes().all(|c| c.is_ascii_graphic()) {
        return Err("invalid Kafka SCRAM credential".into());
    }
    Ok(line)
}

#[test]
fn reject_malformed_credentials_without_disclosing_contents() {
    for bad in [
        "",
        "\n",
        " secret",
        "secret\nextra",
        "secret\0",
        "secret\r\n",
    ] {
        assert_eq!(
            credential(bad).unwrap_err().to_string(),
            "invalid Kafka SCRAM credential"
        );
    }
    assert_eq!(credential("example+value=\n").unwrap(), "example+value=");
}

pub(super) fn host_config(broker: &str, ca: &str) -> Result<ClientConfig> {
    let username = fs::read_to_string(client_file("username")?)?;
    let password = fs::read_to_string(client_file("password")?)?;
    config(broker, ca, &username, &password)
}

fn config(broker: &str, ca: &str, username: &str, password: &str) -> Result<ClientConfig> {
    let mut cfg = ClientConfig::new();
    cfg.set("bootstrap.servers", broker)
        .set("security.protocol", "SASL_SSL")
        .set("sasl.mechanism", "SCRAM-SHA-512")
        .set("sasl.username", credential(username)?)
        .set("sasl.password", credential(password)?)
        .set("ssl.ca.location", ca)
        .set("enable.ssl.certificate.verification", "true")
        .set("ssl.endpoint.identification.algorithm", "https")
        .set("allow.auto.create.topics", "false");
    Ok(cfg)
}

pub(super) fn hint(
    broker: &str,
    ca: &str,
    key: &str,
    body: &[u8],
    user: &str,
    password: &str,
) -> Result<()> {
    let p: BaseProducer<Receipts> = config(broker, ca, user, password)?
        .set("acks", "all")
        .set("enable.idempotence", "false")
        .set("retries", "3")
        .set("message.timeout.ms", "30000")
        .create_with_context(Receipts::default())?;
    p.send(
        BaseRecord::to(event_contract::release::TOPIC)
            .key(key)
            .payload(body),
    )
    .map_err(|(e, _)| e)?;
    p.flush(Duration::from_secs(35))?;
    if p.client().context().0.load(Ordering::Relaxed) != 1 {
        return Err("release hint not acknowledged".into());
    }
    println!("GitHub release hint acknowledged");
    Ok(())
}

fn connect(broker: &str, ca: &str) -> Result<BaseProducer<Receipts>> {
    Ok(host_config(broker, ca)?
        .set("acks", "all")
        .set("retries", "0")
        .set("message.timeout.ms", "4000")
        .set("queue.buffering.max.kbytes", "4096")
        .create_with_context(Receipts::default())?)
}
pub fn doctor(broker: &str, ca: &str) -> Result<()> {
    let p = connect(broker, ca)?;
    let metadata = p.client().fetch_metadata(None, Duration::from_secs(6))?;
    for name in scope()?
        .map(|m| m.into_keys().collect::<Vec<_>>())
        .unwrap_or_else(|| ALL.map(|t| t.name()).to_vec())
    {
        if !metadata.topics().iter().any(|m| {
            m.name() == name
                && m.error().is_none()
                && !m.partitions().is_empty()
                && m.partitions().iter().all(|p| p.leader() >= 0)
        }) {
            return Err(format!("{name} unavailable").into());
        }
    }
    Ok(())
}
pub fn send(topic: Topic, host: &str, broker: &str, ca: &str) -> Result<()> {
    let name = topic.name();
    if !permitted(&name, 'w')? {
        io::copy(&mut io::stdin().take(16 * 1024 * 1024), &mut io::sink())?;
        println!("{name} excluded by Kafka policy");
        return Ok(());
    }
    let p = connect(broker, ca)?;
    let mut keys = keys::Keys::open(topic, host)?;
    let mut sent = 0;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if let (Some(state), Some(count)) = (&mut keys, line.strip_prefix("END ")) {
            state.finish(count.parse()?)?;
            continue;
        }
        if line.len() > 512 * 1024 {
            return Err("sample too large".into());
        }
        let obs: Observation = serde_json::from_str(&line)?;
        topic.validate(&obs, host, now())?;
        if let Some(state) = &mut keys {
            state.observe(&obs)?;
        }
        // Serialize the validated value so duplicate JSON keys cannot reach consumers.
        let line = serde_json::to_vec(&obs)?;
        if line.len() > 512 * 1024 {
            return Err("sample too large".into());
        }
        p.send(BaseRecord::to(&name).key(&obs.key()).payload(&line))
            .map_err(|(e, _)| e)?;
        sent += 1;
    }
    if sent == 0 {
        return Err("no observations collected".into());
    }
    if let Some(state) = &keys {
        for guest in state.removed()? {
            let key = format!("{host}/guest/{guest}");
            // A Kafka tombstone has a key and no payload, not JSON null.
            p.send(BaseRecord::<str, [u8]>::to(&name).key(&key))
                .map_err(|(e, _)| e)?;
            sent += 1;
        }
    }
    p.flush(Duration::from_secs(5))?;
    let ack = p.client().context().0.load(Ordering::Relaxed);
    println!("{name}  {ack}/{sent} acknowledged");
    if ack != sent {
        return Err("unconfirmed observations discarded".into());
    }
    if let Some(state) = keys {
        state.commit()?;
    }
    Ok(())
}
