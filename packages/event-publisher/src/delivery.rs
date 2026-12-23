use super::*;
use rdkafka::{
    producer::{BaseProducer, BaseRecord, DeliveryResult, Producer, ProducerContext},
    ClientConfig, ClientContext,
};
use std::{
    io::BufRead,
    path::PathBuf,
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
fn connect(broker: &str) -> Result<BaseProducer<Receipts>> {
    let dir = PathBuf::from(env::var("CREDENTIALS_DIRECTORY")?);
    let mut client = ClientConfig::new();
    for (opt, file) in [
        ("ssl.ca.location", "ca.pem"),
        ("ssl.certificate.location", "client.pem"),
        ("ssl.key.location", "client.key"),
    ] {
        client.set(
            opt,
            dir.join(file).to_str().ok_or("invalid credential path")?,
        );
    }
    Ok(client
        .set("bootstrap.servers", broker)
        .set("security.protocol", "ssl")
        .set("ssl.endpoint.identification.algorithm", "https")
        .set("acks", "all")
        .set("retries", "0")
        .set("message.timeout.ms", "4000")
        .set("queue.buffering.max.kbytes", "4096")
        .set("allow.auto.create.topics", "false")
        .create_with_context(Receipts::default())?)
}
pub fn doctor(broker: &str) -> Result<()> {
    let p = connect(broker)?;
    let metadata = p.client().fetch_metadata(None, Duration::from_secs(6))?;
    for t in ALL {
        if !metadata.topics().iter().any(|m| {
            m.name() == t.name()
                && m.error().is_none()
                && !m.partitions().is_empty()
                && m.partitions().iter().all(|p| p.leader() >= 0)
        }) {
            return Err(format!("{} unavailable", t.name()).into());
        }
    }
    Ok(())
}
pub fn send(topic: Topic, host: &str, broker: &str) -> Result<()> {
    let p = connect(broker)?;
    let name = topic.name();
    let mut sent = 0;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.len() > 512 * 1024 {
            return Err("sample too large".into());
        }
        let obs: Observation = serde_json::from_str(&line)?;
        if obs.source != host
            || obs.schema != 1
            || obs.valid_for_seconds != topic.ttl()
            || now().abs_diff(obs.observed_at_ms) > topic.ttl() * 1000
        {
            return Err("invalid or expired observation".into());
        }
        p.send(BaseRecord::to(&name).key(&obs.key()).payload(&line))
            .map_err(|(e, _)| e)?;
        sent += 1;
    }
    if sent == 0 {
        return Err("no observations collected".into());
    }
    p.flush(Duration::from_secs(5))?;
    let ack = p.client().context().0.load(Ordering::Relaxed);
    println!("{name}  {ack}/{sent} acknowledged");
    if ack != sent {
        return Err("unconfirmed observations discarded".into());
    }
    Ok(())
}
