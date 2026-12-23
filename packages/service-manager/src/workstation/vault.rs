use super::*;
use zeroize::Zeroizing;

/// Use readable JSON for every vault write. Signatures and chain digests
/// continue to use the canonical wire encoding.
pub(crate) fn vault_json(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(crate) fn item_id(v: &Value) -> Result<&str> {
    let id = s(v)?;
    valid("[a-z0-9]{26}", id)?;
    Ok(id)
}
pub(crate) fn items(vault: &str) -> Result<Value> {
    decode(run(
        Command::new("op").args(["item", "list", "--vault", vault, "--format=json"]),
        b"",
    )?)
}
fn read_item(vault: &str, title: &str, id: &str) -> Result<Value> {
    let output = Zeroizing::new(run(
        Command::new("op").args(["item", "get", id, "--vault", vault, "--format=json"]),
        b"",
    )?);
    let item = decode(output.as_slice())?;
    recovery_field(&item, vault, title, id)
}
fn recovery_field(item: &Value, vault: &str, title: &str, id: &str) -> Result<Value> {
    require(
        item["id"] == id && item["vault"]["id"] == vault && item["title"] == title,
        "vault readback mismatch",
    )?;
    let mut fields = list(&item["fields"])?
        .iter()
        .filter(|v| v["label"] == "recovery");
    let field = fields.next().ok_or("missing recovery field")?;
    require(
        fields.next().is_none() && field["type"] == "CONCEALED",
        "ambiguous or exposed recovery field",
    )?;
    decode(s(&field["value"])?)
}

// The local journal contains only public intent and the immutable vault ID.
// Never create a second item when the outcome of an earlier write is unknown.
pub(super) fn store_item(
    vault: &str,
    title: &str,
    material: &Value,
    state: &Path,
) -> Result<(String, Value)> {
    let rows = items(vault)?;
    let mut found = list(&rows)?.iter().filter(|r| r["title"] == title);
    let path = state.join("vault.json");
    let last = if path.try_exists()? {
        Some(decode(fs::read(&path)?)?)
    } else {
        None
    };
    let created;
    let row = if let Some(row) = found.next() {
        require(
            found.next().is_none(),
            "ambiguous recovery items. Reconcile in 1Password",
        )?;
        row
    } else {
        require(
            last.is_none(),
            "uncertain vault create. Inspect the vault before retrying",
        )?;
        let template = json!({
            "title":title,
            "category":"SECURE_NOTE",
            "fields":[{
                "id":"recovery",
                "label":"recovery",
                "type":"CONCEALED",
                "value":text(vault_json(material)?)?
            }]
        });
        save(&path, &json!({"vault":vault,"title":title,"item":null}))?;
        let input = Zeroizing::new(vault_json(&template)?);
        let output = Zeroizing::new(run(
            Command::new("op").args(["item", "create", "-", "--vault", vault, "--format=json"]),
            &input,
        )?);
        created = decode(output.as_slice())?;
        &created
    };
    let id = item_id(&row["id"])?;
    require(
        row["vault"]["id"] == vault && row["title"] == title,
        "unexpected vault response",
    )?;
    if let Some(last) = last {
        fields(&last, "vault title item")?;
        require(
            last["vault"] == vault
                && last["title"] == title
                && (last["item"].is_null() || last["item"] == id),
            "escrow identity changed",
        )?;
    }
    let restored = read_item(vault, title, id)?;
    require(restored == *material, "recovery item mismatch")?;
    save(&path, &json!({"vault":vault,"title":title,"item":id}))?;
    Ok((id.to_owned(), restored))
}

fn validate_record(cfg: &Value, sid: &str, data: &Value) -> Result<Value> {
    let trust = &cfg["trust"];
    let req = json!({"name":name(s(&data["service"])?)?,"id":sid,"trust":trust});
    let repo = hexid(s(&data["repository"])?, 64)?;
    require(
        data["service_id"] == sid
            && data["schema"] == 1
            && data["host"] == trust["host"]
            && data["pin23"] == trust["pin23"]
            && data["url"] == url(&req)?
            && data["absolute_path"] == format!("/home/borg/{}", basename(&req)?)
            && data["maintenance_item"] == cfg["maintenanceItem"]
            && data["remote"] == "borg-1.4"
            && data["encryption"] == "repokey-blake2"
            && s(&data["key"])?.starts_with(&format!("BORG_KEY {repo}\n")),
        "unsafe or mismatched escrow",
    )?;
    hexid(s(&data["password"])?, 64)?;
    name(s(&data["kind"])?)?;
    valid(r"[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+", s(&data["source"])?)?;
    Ok(req)
}
// The two sites may share a vault. A selection is always scoped to one
// logical host, even when a foreign service ID was supplied explicitly.
fn in_scope(cfg: &Value, data: &Value, specific: bool) -> Result<bool> {
    let own = name(s(&data["host"])?)? == s(&cfg["trust"]["host"])?;
    require(!specific || own, "Recovery item belongs to another host")?;
    Ok(own)
}

pub fn vault_records(cfg: &Value, selected: Option<&str>) -> Result<Vec<(String, Value, Value)>> {
    let records = scoped_records(cfg, selected)?;
    require(
        !records.is_empty(),
        "no matching recovery items in pinned vault",
    )?;
    Ok(records)
}

pub(super) fn scoped_records(
    cfg: &Value,
    selected: Option<&str>,
) -> Result<Vec<(String, Value, Value)>> {
    let vault = s(&cfg["trust"]["vault"])?;
    let rows = items(vault)?;
    let mut seen = BTreeSet::new();
    let mut records = vec![];
    for row in list(&rows)? {
        let title = s(&row["title"])?;
        let Some(sid) = title.strip_prefix("Incus Borg ") else {
            continue;
        };
        hexid(sid, 32)?;
        if selected.is_some_and(|v| v != sid) {
            continue;
        }
        let id = item_id(&row["id"])?;
        let data = read_item(vault, title, id)?;
        require(seen.insert(sid.to_owned()), "duplicate escrow service ID")?;
        if !in_scope(cfg, &data, selected.is_some())? {
            continue;
        }
        let req = validate_record(cfg, sid, &data)?;
        for identity in [s(&data["repository"])?, s(&data["url"])?] {
            require(
                seen.insert(identity.to_owned()),
                "duplicate escrow identity",
            )?;
        }
        records.push((id.to_owned(), req, data));
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vault_readback_rejects_misdirected_or_unconcealed_fields() -> Result<()> {
        let field = json!({"label":"recovery","type":"CONCEALED","value":"{}"});
        let mut item = json!({"id":"item","title":"title","vault":{"id":"vault"},"fields":[field]});
        let read = |item: &Value| recovery_field(item, "vault", "title", "item");
        assert_eq!(read(&item)?, json!({}));
        for key in ["id", "title", "vault"] {
            let mut wrong = item.clone();
            wrong[key] = json!("other");
            assert!(read(&wrong).is_err());
        }
        item["fields"][0]["type"] = json!("STRING");
        assert!(read(&item).is_err());
        item["fields"] = json!([field, field]);
        assert!(read(&item).is_err());
        Ok(())
    }
    #[test]
    fn recovery_record_is_bound_to_profile_and_path() -> Result<()> {
        let cfg = json!({"trust":{"host":"lab","storage":"test@box","pin23":"pin"},"maintenanceItem":"admin"});
        let sid = "1".repeat(32);
        let repo = "a".repeat(64);
        let data = json!({
            "service":"app",
            "service_id":sid,
            "schema":1,
            "host":"lab","pin23":"pin",
            "repository":repo,
            "url":"ssh://test@box:23/./borg/app-111111111111",
            "absolute_path":"/home/borg/app-111111111111",
            "maintenance_item":"admin",
            "remote":"borg-1.4",
            "encryption":"repokey-blake2",
            "key":format!("BORG_KEY {repo}\nblob"),
            "kind":"container",
            "source":"user/project",
            "password":"c".repeat(64)
        });
        validate_record(&cfg, &sid, &data)?;
        assert!(in_scope(&cfg, &data, false)?);
        let foreign = json!({"host":"another"});
        assert!(!in_scope(&cfg, &foreign, false)?);
        assert!(in_scope(&cfg, &foreign, true).is_err());
        assert!(in_scope(&cfg, &Value::Null, false).is_err());
        for field in [
            "url",
            "absolute_path",
            "pin23",
            "maintenance_item",
            "repository",
            "service_id",
            "key",
            "password",
            "kind",
            "source",
        ] {
            let mut changed = data.clone();
            changed[field] = json!("../");
            assert!(validate_record(&cfg, &sid, &changed).is_err(), "{field}");
        }
        Ok(())
    }
}
