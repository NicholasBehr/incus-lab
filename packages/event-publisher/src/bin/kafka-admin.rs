//! Local broker setup, ACL and SCRAM rotation, and read-only readiness.
#[path = "admin/native.rs"]
mod native;
use event_contract::{release::TOPIC as RELEASE, ALL};
use rdkafka::{
    admin::{
        AdminClient, AdminOptions, NewTopic, OwnedResourceSpecifier, ResourceSpecifier,
        TopicReplication,
    },
    client::DefaultClientContext,
    ClientConfig,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    future::Future,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
    time::Duration,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Admin = AdminClient<DefaultClientContext>;
type Rules = BTreeMap<String, String>;
type Topics = BTreeMap<String, Rules>;
type Users = BTreeSet<String>;
const LEGACY: &str = "CN=incus-publisher";
const GITHUB: &str = "github-release";
const HOSTNAME: &str = "/persist/kafka/hostname";
const POLICY: &str = "/persist/kafka-access/policies.json";

fn identity(user: &str) -> Result<&str> {
    let (id, slot) = user.rsplit_once('-').ok_or("Missing credential slot")?;
    if !matches!(slot, "a" | "b") {
        return Err("Invalid credential slot".into());
    }
    bounds(id)?;
    Ok(id)
}

fn bounds(id: &str) -> Result<Rules> {
    if id == GITHUB {
        return Ok(Rules::from([(RELEASE.to_owned(), "w".into())]));
    }
    let rights = if id == "incus-lab"
        || id.strip_prefix("publish-").is_some_and(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) {
        "rw"
    } else if id.strip_prefix("observe-").is_some_and(|s| {
        (1..=63).contains(&s.len())
            && !s.starts_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }) {
        "r"
    } else {
        return Err("Unknown Kafka identity".into());
    };
    let mut rules: Rules = ALL
        .into_iter()
        .map(|t| (t.name(), rights.to_owned()))
        .collect();
    rules.insert(RELEASE.into(), "r".into());
    Ok(rules)
}

fn validate(id: &str, rules: &Rules) -> Result<()> {
    let allowed = bounds(id)?;
    for (topic, mode) in rules {
        if !matches!(mode.as_str(), "r" | "w" | "rw")
            || !allowed.get(topic).is_some_and(|max| max.contains(mode))
        {
            return Err("Invalid Kafka topic policy".into());
        }
    }
    Ok(())
}

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Acl {
    user: String,
    topic: String,
    operation: char,
}
#[derive(Default)]
struct Policies(BTreeMap<String, Rules>);
impl Policies {
    fn load() -> Result<Self> {
        let path = Path::new(POLICY);
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let policies = Self(serde_json::from_reader(File::open(path)?)?);
        for (id, rules) in &policies.0 {
            validate(id, rules)?;
        }
        Ok(policies)
    }
    fn access(&self, id: &str) -> Result<Rules> {
        if let Some(policy) = self.0.get(id) {
            return Ok(policy.clone());
        }
        let mut preset = bounds(id)?;
        for mode in preset.values_mut() {
            if mode == "rw" {
                *mode = "w".to_owned()
            }
        }
        Ok(preset)
    }
    fn grants(&self, users: &Users) -> Result<BTreeSet<Acl>> {
        let mut grants = BTreeSet::new();
        for user in users {
            let rules = if user == LEGACY {
                ALL.into_iter()
                    .map(|t| (t.name(), "w".to_owned()))
                    .collect()
            } else {
                self.access(identity(user)?)?
            };
            for (topic, mode) in rules {
                for operation in mode.chars() {
                    grants.insert(Acl {
                        user: user.clone(),
                        topic: topic.clone(),
                        operation,
                    });
                }
            }
        }
        Ok(grants)
    }
    fn update(&self, client: &Admin, users: &Users) -> Result<()> {
        let current = managed(client)?;
        let expected = self.grants(users)?;
        if expected == current {
            return Ok(());
        }
        native::change_acls(client, current.difference(&expected), false)?;
        native::change_acls(client, expected.difference(&current), true)?;
        // The controller can acknowledge before metadata reaches this broker.
        for _ in 0..20 {
            if managed(client)? == expected {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err("Publisher ACL mismatch".into())
    }

    fn authorized(&self, client: &Admin, migrate: bool) -> Result<Users> {
        let current = managed(client)?;
        let mut users: Users = current.iter().map(|a| a.user.clone()).collect();
        let mut expected = self.grants(&users)?;
        if current != expected {
            // Only complete 2.x grants lacking the new release read may migrate.
            expected.retain(|a| a.topic != RELEASE);
            if !migrate
                || !self.0.is_empty()
                || current != expected
                || users
                    .iter()
                    .any(|u| u != LEGACY && !matches!(identity(u), Ok("incus-lab" | GITHUB)))
            {
                return Err("Incomplete publisher ACLs".into());
            }
        }
        if migrate {
            users.remove(LEGACY);
        }
        if !users.is_subset(&native::credentials(client)?) {
            return Err("Publisher credential mismatch".into());
        }
        if migrate {
            self.update(client, &users)?;
        }
        Ok(users)
    }

    fn edit(&mut self, client: &Admin) -> Result<()> {
        let users = self.authorized(client, false)?;
        let mut ids = Users::from(["incus-lab".to_owned(), GITHUB.to_owned()]);
        for user in native::credentials(client)? {
            ids.insert(identity(&user)?.to_owned());
        }
        ids.extend(self.0.keys().cloned());
        let request: Value = serde_json::from_reader(io::stdin().lock())?;
        if request.is_null() {
            let mut result = json!({});
            for id in &ids {
                result[id] = json!({"current":self.access(id)?,"allowed":bounds(id)?});
            }
            println!("{result}");
            return Ok(());
        }
        let id = request["identity"].as_str().ok_or("Missing identity")?;
        if !ids.contains(id) || request["previous"] != json!(self.access(id)?) {
            return Err("Unknown identity or stale policy".into());
        }
        let desired: Rules = serde_json::from_value(request["desired"].clone())?;
        validate(id, &desired)?;
        let disable = desired.is_empty();
        self.0.insert(id.into(), desired);
        save(POLICY, &serde_json::to_string_pretty(&self.0)?)?;
        self.update(client, &users)?;
        if disable {
            for slot in native::credentials(client)? {
                if identity(&slot)? == id {
                    retire(client, &slot)?;
                }
            }
        }
        self.authorized(client, false)?;
        println!("true");
        Ok(())
    }
}

fn managed(client: &Admin) -> Result<BTreeSet<Acl>> {
    let grants = native::acls(client)?;
    for grant in &grants {
        let valid = if grant.user == LEGACY {
            grant.operation == 'w' && ALL.into_iter().any(|t| t.name() == grant.topic)
        } else {
            bounds(identity(&grant.user)?)?
                .get(&grant.topic)
                .is_some_and(|m| m.contains(grant.operation))
        };
        if !valid {
            return Err("Unexpected Kafka ACL".into());
        }
    }
    Ok(grants)
}

fn save(path: &str, value: &str) -> Result<()> {
    let path = Path::new(path);
    let parent = path.parent().ok_or("Missing parent directory")?;
    let temp = path.with_extension(format!("stage-{}", std::process::id()));
    let mut file = File::create_new(&temp)?;
    let result = (|| -> io::Result<()> {
        writeln!(file, "{value}")?;
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn retire(client: &Admin, user: &str) -> Result<()> {
    // KAFKA-20774: REMOVE can discard a surviving verifier on replay. First
    // fence the retired slot with ACLs, then replace its password at random.
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let discarded: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    native::set_password(client, user, &discarded)
}

fn command(args: &[&str]) -> Result<()> {
    if !Command::new(args[0]).args(&args[1..]).status()?.success() {
        return Err(format!("Failed to run {}", args.join(" ")).into());
    }
    Ok(())
}
fn status(args: &[&str]) -> Result<Value> {
    let out = Command::new("timeout").arg("10").args(args).output()?;
    if !out.status.success() {
        return Err(format!("Failed to run {}", args.join(" ")).into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn broker_name(state: &Value) -> Result<&str> {
    let me = &state["Self"];
    let name = me["DNSName"].as_str().unwrap_or("");
    let host = name.strip_suffix('.').unwrap_or(name);
    let valid = host
        .strip_suffix(".ts.net")
        .and_then(|s| s.split_once('.'))
        .is_some_and(|(node, domain)| {
            (node == "kafka"
                || node
                    .strip_prefix("kafka-")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
                && !domain.is_empty()
                && !domain.starts_with('-')
                && !domain.ends_with('-')
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    if !valid
        || host.len() > 64
        || state["BackendState"] != "Running"
        || me["Online"] != true
        || !me["Tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|v| v == "tag:kafka"))
    {
        return Err("Expected an online Kafka Tailscale identity with tag:kafka".into());
    }
    Ok(host)
}

fn bootstrap(args: &[&str]) -> Result<()> {
    let state = status(&["tailscale", "status", "--json"])?;
    let host = broker_name(&state)?;
    let exists = Path::new(HOSTNAME).try_exists()?;
    if (args == ["status"] && !exists) || (exists && fs::read_to_string(HOSTNAME)?.trim() != host) {
        return Err("broker: enrollment needed".into());
    }
    if args != ["status"] {
        if args.get(1).is_some_and(|&name| name != host) {
            return Err("Broker identity mismatch".into());
        }
        if !exists {
            save(HOSTNAME, host)?;
            command(&["systemctl", "restart", "kafka", "kafka-topics"])?;
        }
        command(&["systemctl", "start", "service-tailscale-serve"])?;
    }
    command(&[
        "systemctl",
        "is-active",
        "--quiet",
        "service-tailscale-serve",
    ])?;
    println!("broker: ready");
    Ok(())
}

fn password() -> Result<String> {
    let mut value = String::new();
    io::stdin().take(130).read_to_string(&mut value)?;
    if value.ends_with('\n') {
        value.pop();
    }
    if !(32..=128).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Invalid SCRAM password".into());
    }
    Ok(value)
}

fn probe(user: &str, expected: Rules) -> Result<()> {
    let mut config = ClientConfig::new();
    config
        .set("bootstrap.servers", "127.0.0.1:19093")
        .set("security.protocol", "SASL_PLAINTEXT")
        .set("sasl.mechanism", "SCRAM-SHA-512")
        .set("sasl.username", user)
        .set("sasl.password", password()?)
        .set("topic.metadata.refresh.interval.ms", "-1");
    // Retry loopback from a fresh bootstrap if metadata switched to TLS.
    for _ in 0..3 {
        let client: Admin = config.create()?;
        if let Ok(metadata) = client.inner().fetch_metadata(None, Duration::from_secs(4)) {
            if !expected.is_empty()
                && expected.keys().all(|k| {
                    metadata
                        .topics()
                        .iter()
                        .any(|t| t.name() == k && t.error().is_none())
                })
            {
                return Ok(());
            }
        }
    }
    Err("Credential or broker access unavailable".into())
}

fn enroll(client: &Admin, policies: &Policies, args: &[&str]) -> Result<()> {
    let [action, user, ..] = args else {
        return Err("Expected operation and credential".into());
    };
    let id = identity(user)?;
    match args {
        ["probe", _] => return probe(user, policies.access(id)?),
        ["apply", _, host] => {
            let password = password()?;
            if *host == "--loopback" {
                if status(&["guest-state", "identity"])?["project"] != "test"
                    || Path::new(HOSTNAME).try_exists()?
                {
                    return Err("Loopback requires an isolated test guest".into());
                }
            } else if fs::read_to_string(HOSTNAME)?.trim() != *host {
                return Err("Unexpected Kafka address".into());
            }
            let mut users = policies.authorized(client, false)?;
            let access = policies.access(id)?;
            if access.is_empty() {
                return Err("Kafka enrollment disabled".into());
            }
            native::set_password(client, user, &password)?;
            users.insert(user.to_string());
            policies.update(client, &users)?;
            if id != GITHUB && policies.0.contains_key(id) {
                println!("{}", json!(access));
            }
        }
        ["revoke", _] => {
            let mut users = policies.authorized(client, false)?;
            users.remove(*user);
            policies.update(client, &users)?;
            if native::credentials(client)?.contains(*user) {
                retire(client, user)?;
            }
        }
        ["check", _] => (),
        _ => return Err("Expected apply USER HOST or check|probe|revoke USER".into()),
    }
    if policies.authorized(client, false)?.contains(*user) != (*action != "revoke") {
        return Err("Publisher credential mismatch".into());
    }
    Ok(())
}

// AdminClient has its own poll thread. Park until that thread returns the
// request instead of introducing a second async runtime for two calls.
fn wait<F: Future>(future: F) -> F::Output {
    struct Notify(thread::Thread);
    impl Wake for Notify {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Notify(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut task = std::pin::pin!(future);
    loop {
        match task.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park(),
        }
    }
}

fn reconcile(client: &Admin, topics: &Topics) -> Result<()> {
    let timeout = Duration::from_secs(10);
    let current = client.inner().fetch_metadata(None, timeout)?;
    let mut missing = Vec::new();
    let mut resources = Vec::new();
    for (name, config) in topics {
        resources.push(ResourceSpecifier::Topic(name));
        if !current.topics().iter().any(|topic| topic.name() == name) {
            let mut new = NewTopic::new(name, 1, TopicReplication::Fixed(1));
            for (key, value) in config {
                new = new.set(key, value);
            }
            missing.push(new);
        }
    }
    let opts = AdminOptions::new().request_timeout(Some(timeout));
    if !missing.is_empty() {
        for created in wait(client.create_topics(&missing, &opts))? {
            created.map_err(|e| format!("Create Kafka topic failed: {e:?}"))?;
        }
    }
    let configs = wait(client.describe_configs(&resources, &opts))?;
    if configs.len() != topics.len() {
        return Err("Incomplete topic configuration".into());
    }
    for response in configs {
        let config = response.map_err(|e| format!("Describe Kafka topic failed: {e:?}"))?;
        let OwnedResourceSpecifier::Topic(name) = &config.specifier else {
            return Err("Unexpected Kafka resource".into());
        };
        let mut changes = Vec::new();
        for (key, value) in topics.get(name).ok_or("Unexpected Kafka topic")? {
            if config.get(key).and_then(|e| e.value.as_ref()) != Some(value) {
                changes.push((key.as_str(), value.as_str()));
            }
        }
        if !changes.is_empty() {
            native::configure(client, name, &changes)?;
        }
    }
    Ok(())
}

fn ready(client: &Admin, topics: &Topics) -> Result<()> {
    let metadata = client
        .inner()
        .fetch_metadata(None, Duration::from_secs(5))?;
    for name in topics.keys() {
        let topic = metadata
            .topics()
            .iter()
            .find(|t| t.name() == name)
            .ok_or_else(|| format!("Missing topic {name}"))?;
        let [part] = topic.partitions() else {
            return Err(format!("Invalid topic partitions {name}").into());
        };
        if topic.error().is_some()
            || part.id() != 0
            || part.error().is_some()
            || part.leader() != 1
            || part.replicas() != [1]
            || part.isr() != [1]
        {
            return Err(format!("Topic unavailable {name}").into());
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let [definition, action, tail @ ..] = args.as_slice() else {
        return Err("Expected topics file and action".into());
    };
    let topics: Topics = serde_json::from_reader(File::open(definition)?)?;
    if topics.keys().ne(bounds("incus-lab")?.keys()) {
        return Err("Unexpected Kafka topic set".into());
    }
    let mut policies = Policies::load()?;
    let client: Admin = ClientConfig::new()
        .set("bootstrap.servers", "127.0.0.1:19092")
        .set("socket.timeout.ms", "10000")
        .create()?;
    match (*action, tail) {
        ("enroll", ["status" | "enroll"] | ["bootstrap", _]) => bootstrap(tail),
        ("enroll", ["policy"]) => policies.edit(&client),
        ("enroll", ["retire-github"]) => {
            for user in policies.authorized(&client, false)? {
                if identity(&user)? == GITHUB {
                    enroll(&client, &policies, &["revoke", &user])?;
                }
            }
            Ok(())
        }
        ("enroll", _) => enroll(&client, &policies, tail),
        ("apply" | "check", []) => {
            let migrate = *action == "apply";
            if migrate {
                reconcile(&client, &topics)?;
            }
            policies.authorized(&client, migrate)?;
            ready(&client, &topics)
        }
        _ => Err("Unknown Kafka command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn role_bounds_and_defaults() {
        assert_eq!(identity("observe-t3-lab-a").unwrap(), "observe-t3-lab");
        assert_eq!(
            identity("publish-0123456789abcdef0123456789abcdef-b").unwrap(),
            "publish-0123456789abcdef0123456789abcdef"
        );
        for bad in [
            "incus-lab-c",
            "publish-012345-a",
            "observe--x-a",
            "observe-x-bb",
            "CN=incus-publisher",
            "observe-*-a",
        ] {
            assert!(identity(bad).is_err());
        }
        let policy = Policies::default();
        let topic = "incus.backup.v1";
        assert_eq!(policy.access("incus-lab").unwrap()[topic], "w");
        assert_eq!(policy.access("incus-lab").unwrap()[RELEASE], "r");
        for (who, topic, mode) in [
            ("observe-t3", topic, "rw"),
            ("incus-lab", RELEASE, "w"),
            (GITHUB, topic, "w"),
            (GITHUB, RELEASE, "r"),
            ("incus-lab", "other", "r"),
            ("incus-lab", topic, "wr"),
        ] {
            assert!(validate(who, &Rules::from([(topic.into(), mode.into())])).is_err());
        }
        let mut policy = policy;
        let scoped = Rules::from([(topic.to_owned(), "rw".to_owned())]);
        validate("incus-lab", &scoped).unwrap();
        policy.0.insert("incus-lab".into(), scoped);
        let clients = Users::from(["incus-lab-a".to_owned(), "incus-lab-b".to_owned()]);
        assert_eq!(policy.grants(&clients).unwrap().len(), 4);
        policy.0.insert("incus-lab".into(), Rules::new());
        assert!(policy.grants(&clients).unwrap().is_empty());
    }
    #[test]
    fn broker_identity() {
        let mut status = json!({"BackendState":"Running","Self":{"DNSName":"kafka-1.example.ts.net.","Tags":["tag:kafka"],"Online":true}});
        assert_eq!(broker_name(&status).unwrap(), "kafka-1.example.ts.net");
        for bad in [
            "other.example.ts.net",
            "kafka.example.ts.net..",
            "kafka-.example.ts.net",
            "kafka.example.net",
        ] {
            status["Self"]["DNSName"] = json!(bad);
            assert!(broker_name(&status).is_err());
        }
        status["Self"]["DNSName"] = json!("kafka.example.ts.net");
        status["Self"]["Online"] = json!(false);
        assert!(broker_name(&status).is_err());
        status["Self"]["Online"] = json!(true);
        status["Self"]["Tags"] = json!(["tag:app"]);
        assert!(broker_name(&status).is_err());
    }
}
