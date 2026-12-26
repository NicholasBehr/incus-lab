//! Local client for the pinned T3 server. Never persist or log bearer tokens,
//! tool output, prompts from other turns or HTTP error bodies.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use std::io::Read;

const ORIGIN: &str = "http://127.0.0.1:3773";
const CALLBACK: &str = "http://127.0.0.1:49152/callback";
const VERSION: &str = "2025-06-18";
type Response<T> = std::result::Result<T, &'static str>;

fn nonce() -> Response<String> {
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| "entropy")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn field<'a>(v: &'a Value, key: &str) -> Response<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or("invalid-response")
}

#[derive(Default)]
pub struct Client {
    token: String,
    expires: i64,
    session: String,
    pub epoch: String,
}

impl Client {
    // curl reads all sensitive parameters from a pipe. Disable user config,
    // proxying and redirects. Bound response size and wall time.
    fn post(&mut self, path: &str, data: Value) -> Response<Value> {
        let (mime, body) = if let Some(form) = data.as_str() {
            ("application/x-www-form-urlencoded", form.to_string())
        } else {
            ("application/json", data.to_string())
        };
        let mut config = format!("data-raw = {}\n", json!(body));
        if !self.token.is_empty() {
            config += &format!(
                "header = {}\n",
                json!(format!("Authorization: Bearer {}", self.token))
            );
        }
        if !self.session.is_empty() {
            config += &format!(
                "header = {}\n",
                json!(format!("Mcp-Session-Id: {}", self.session))
            );
        }
        let mut child = Command::new("curl")
            .args([
                "-q",
                "--silent",
                "--noproxy",
                "*",
                "--max-time",
                "12",
                "--max-filesize",
                "4194304",
                "--include",
                "-H",
                "Accept: application/json, text/event-stream",
                "-H",
                &format!("Content-Type: {mime}"),
                "-H",
                &format!("MCP-Protocol-Version: {VERSION}"),
                "--config",
                "-",
                &format!("{ORIGIN}{path}"),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "curl-unavailable")?;
        let written = child.stdin.take().unwrap().write_all(config.as_bytes());
        let result = child.wait_with_output().map_err(|_| "transport")?;
        if !result.status.success() || written.is_err() {
            return Err("transport");
        }
        let text = std::str::from_utf8(&result.stdout).map_err(|_| "invalid-response")?;
        let (headers, body) = text.split_once("\r\n\r\n").ok_or("invalid-response")?;
        match headers.split_whitespace().nth(1) {
            Some("200" | "201" | "202") => (),
            Some("401" | "403") => return Err("unauthorized"),
            Some("404") => {
                self.session.clear();
                return Err("session-missing");
            }
            _ => return Err("http-error"),
        }
        for line in headers.lines() {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("mcp-session-id") {
                    self.session = v.trim().to_string();
                }
            }
        }
        if body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(body).map_err(|_| "invalid-response")
    }

    fn login(&mut self, at: i64) -> Response<()> {
        *self = Self::default();
        // Same machine owner as the T3 CLI. The short bootstrap session can
        // grant orchestration only to the auto-level observer client.
        let output = Command::new("timeout")
            .args([
                "15",
                "t3code",
                "auth",
                "session",
                "issue",
                "--base-dir",
                "/var/lib/t3code/.t3",
                "--scope",
                "access:write",
                "--scope",
                "orchestration:read",
                "--scope",
                "orchestration:operate",
                "--ttl",
                "30s",
                "--token-only",
            ])
            .stderr(Stdio::null())
            .output()
            .map_err(|_| "local-auth")?;
        if !output.status.success() {
            return Err("local-auth");
        }
        self.token = String::from_utf8(output.stdout)
            .map_err(|_| "local-auth")?
            .trim()
            .to_owned();
        let pairing = self.post(
            "/api/auth/pairing-token",
            json!({"access":"auto","label":"Incus watch dispatcher"}),
        );
        self.token.clear();
        let pairing = pairing?;
        let registration = self.post(
            "/oauth/mcp/register",
            json!({
                "client_name":"Incus watch dispatcher",
                "redirect_uris":[CALLBACK],
                "token_endpoint_auth_method":"none"
            }),
        )?;
        let client = field(&registration, "client_id")?;
        let verifier = nonce()?;
        let state = nonce()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let decision=self.post("/oauth/mcp/decision",json!({
            "authorization":{
                "response_type":"code","client_id":client,"redirect_uri":CALLBACK,
                "code_challenge":challenge,"code_challenge_method":"S256",
                "state":state,"resource":format!("{ORIGIN}/mcp")
            },
            "decision":{"_tag":"pairing-code","access":"auto","code":field(&pairing,"credential")?}
        }))?;
        let query = field(&decision, "redirectTo")?
            .strip_prefix(&format!("{CALLBACK}?"))
            .ok_or("callback")?;
        let param = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(name));
        if param("state=") != Some(&state) {
            return Err("callback");
        }
        let code = param("code=").ok_or("callback")?;
        if !client
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        {
            return Err("client-id");
        }
        let form = format!(
            "grant_type=authorization_code&client_id={client}&code={code}\
            &redirect_uri={CALLBACK}&code_verifier={verifier}"
        );
        let grant = self.post("/oauth/mcp/token", json!(form))?;
        self.token = field(&grant, "access_token")?.to_string();
        self.expires = at
            + grant["expires_in"]
                .as_i64()
                .ok_or("token")?
                .clamp(60, 2592000)
                * 1000
            - 30000;
        self.epoch = nonce()?;
        Ok(())
    }

    pub fn connect(&mut self, at: i64) -> Response<()> {
        if self.expires <= at {
            self.login(at)?;
        }
        if !self.session.is_empty() {
            return Ok(());
        }
        let init=self.post("/mcp",json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"incus-observe","version":"1"}
        }}))?;
        if init["result"]["protocolVersion"] != VERSION || self.session.is_empty() {
            self.session.clear();
            return Err("initialize");
        }
        self.post(
            "/mcp",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )?;
        Ok(())
    }

    pub fn call(&mut self, name: &str, args: Value) -> Response<Value> {
        let mut v = self.post(
            "/mcp",
            json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":args}
            }),
        )?;
        let result = v.get_mut("result").ok_or("invalid-result")?;
        if result["isError"] == true {
            let e: Value =
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap_or(""))
                    .unwrap_or_default();
            return Err(match e["code"].as_str() {
                Some("runtime_mode_escalation_denied") => "mode-denied",
                Some(
                    "thread_not_found" | "not_found" | "thread_archived" | "thread_not_sendable",
                ) => "thread-unavailable",
                _ => "tool-rejected",
            });
        }
        if !result["structuredContent"].is_object() {
            return Err("invalid-result");
        }
        Ok(result["structuredContent"].take())
    }
}
