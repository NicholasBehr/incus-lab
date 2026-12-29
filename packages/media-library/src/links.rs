//! Configure local connections and authenticated remote manager policy. Preserve unrelated clients and applications.
pub(crate) mod policy;
mod profiles;
use super::*;

pub fn key() -> Result<String> {
    let xml = fs::read_to_string("config.xml")?;
    let key = xml
        .split_once("<ApiKey>")
        .and_then(|(_, s)| s.split_once("</ApiKey>"))
        .map(|(s, _)| s.trim())
        .ok_or("app not initialized")?;
    check(
        key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()),
        "unexpected API key format",
    )?;
    Ok(key.to_string())
}

struct App<'a> {
    role: &'a str,
    key: &'a str,
    remote: Option<&'a str>,
}
impl App<'_> {
    fn call(&self, method: &str, path: &str, body: &Value) -> Result<Value> {
        let base = match self.role {
            "radarr" => "7878/api/v3",
            "sonarr" => "8989/api/v3",
            "prowlarr" => "9696/api/v1",
            _ => return Err("unknown app".into()),
        };
        let mut opts = format!(
            "noproxy = \"*\"\nheader = \"X-Api-Key: {}\"\nrequest = {method}\n",
            self.key
        );
        if !body.is_null() {
            opts += &format!(
                "header = \"Content-Type: application/json\"\ndata-binary = {}\n",
                api::quoted(&body.to_string())?
            );
        }
        let url = match self.remote {
            Some(origin) => format!("{origin}/api/v3/{path}"),
            None => format!("http://127.0.0.1:{base}/{path}"),
        };
        api::request_with_status(&url, &opts, matches!(method, "PUT" | "DELETE"))
            .map_err(|_| format!("{} {method} {path} failed", self.role).into())
    }
    fn list(&self, path: &str) -> Result<Vec<Value>> {
        self.call("GET", path, &Value::Null)?
            .as_array()
            .cloned()
            .ok_or("expected array".into())
    }
    fn upsert(&self, resource: &str, item: &Value) -> Result<()> {
        if let Some(id) = item["id"].as_u64() {
            self.call("PUT", &format!("{resource}/{id}"), item)?;
        } else {
            self.call("POST", resource, item)?;
        }
        Ok(())
    }
    fn connection(
        &self,
        resource: &str,
        implementation: &str,
        properties: Value,
        fields: Value,
    ) -> Result<()> {
        let name = format!("incus-lab-{implementation}");
        let mut existing = self
            .list(resource)?
            .into_iter()
            .filter(|d| d["name"] == name);
        let mut item = match existing.next() {
            Some(d) => {
                check(
                    existing.next().is_none() && d["implementation"] == implementation,
                    "managed name conflict",
                )?;
                d
            }
            None => self
                .list(&format!("{resource}/schema"))?
                .into_iter()
                .find(|d| d["implementation"] == implementation)
                .ok_or("missing schema")?,
        };
        item["name"] = json!(name);
        item["enable"] = json!(true);
        for (key, v) in properties.as_object().unwrap() {
            item[key] = v.clone();
        }
        for (key, v) in fields.as_object().unwrap() {
            let f = item["fields"]
                .as_array_mut()
                .ok_or("missing fields")?
                .iter_mut()
                .find(|f| f["name"] == *key)
                .ok_or("incompatible API schema")?;
            f["value"] = v.clone();
        }
        self.upsert(resource, &item)
    }
    fn manager(&self, c: &Value) -> Result<()> {
        let (cat, prefix) = if self.role == "radarr" {
            ("movies", "movie")
        } else {
            ("tv", "tv")
        };
        let root = format!("/data/media/{cat}");
        let local = format!("/data/torrents/{cat}/");
        let remote = format!("{}/{cat}/", string(c, "save_root")?);
        let mut mappings = self.list("remotepathmapping")?.into_iter().filter(|m| {
            m["host"] == c["host"]
                && m["remotePath"]
                    .as_str()
                    .is_some_and(|s| s.trim_end_matches('/') == remote.trim_end_matches('/'))
        });
        let missing = if let Some(m) = mappings.next() {
            check(
                m["localPath"] == local && mappings.next().is_none(),
                "conflicting remote mapping",
            )?;
            false
        } else {
            true
        };
        if !self.list("rootfolder")?.iter().any(|r| r["path"] == root) {
            self.upsert("rootfolder", &json!({"path":root}))?;
        }
        if missing {
            self.upsert(
                "remotepathmapping",
                &json!({"host":c["host"],"remotePath":remote,"localPath":local}),
            )?;
        }
        for (path, flag) in [
            ("config/mediamanagement", "copyUsingHardlinks"),
            ("config/downloadclient", "enableCompletedDownloadHandling"),
        ] {
            let mut settings = self.call("GET", path, &Value::Null)?;
            if settings[flag] != true {
                check(settings[flag].is_boolean(), "unknown setting")?;
                settings[flag] = json!(true);
                self.upsert(path, &settings)?;
            }
        }
        self.connection("downloadclient","QBittorrent",
            json!({"priority":1,"removeCompletedDownloads":false,"removeFailedDownloads":false}),
            json!({"host":c["host"],"port":c["port"],"useSsl":true,"urlBase":string(c,"base")?.trim_end_matches('/'),"username":c["username"],"password":c["password"],"initialState":0,
                (format!("{prefix}Category")):cat,(format!("{prefix}ImportedCategory")):""}))
    }
}

pub fn ready(role: &str, key: &str) -> Result<()> {
    App {
        role,
        key,
        remote: None,
    }
    .call("GET", "system/status", &Value::Null)?;
    Ok(())
}
pub fn validate(role: &str, c: &Value) -> Result<()> {
    if role == "prowlarr" {
        let name = string(c, "prowlarr")?;
        check(
            name.starts_with("prowlarr.")
                && name.ends_with(".ts.net")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
            "invalid Prowlarr endpoint",
        )?;
    } else {
        api::endpoint(c)?;
        string(c, "username")?;
        string(c, "password")?;
        check(string(c, "save_root")?.starts_with('/'), "invalid root")?;
    }
    Ok(())
}
pub fn apply(role: &str, c: &Value) -> Result<()> {
    validate(role, c)?;
    let key = key()?;
    let app = App {
        role,
        key: &key,
        remote: None,
    };
    if role == "prowlarr" {
        for name in ["Radarr", "Sonarr"] {
            let (url, api_key) = super::enroll::manager(c, &name.to_ascii_lowercase())?;
            app.connection("applications",name,json!({"syncLevel":"fullSync"}),
                json!({"prowlarrUrl":format!("https://{}",string(c,"prowlarr")?),"baseUrl":url,"apiKey":api_key}))?;
        }
        Ok(())
    } else {
        app.manager(c)
    }
}
