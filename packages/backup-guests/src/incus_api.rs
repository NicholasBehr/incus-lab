//! Host-local only. Each request uses a fresh HTTP/1.0 connection so operations
//! cannot be replayed after a broken keep-alive or redirected to another host.
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

fn decode(bytes: &[u8]) -> Result<Value, String> {
    let end = bytes
        .windows(4)
        .position(|s| s == b"\r\n\r\n")
        .ok_or("missing Incus headers")?;
    let header = std::str::from_utf8(&bytes[..end]).map_err(|e| e.to_string())?;
    let mut lines = header.split("\r\n");
    let status = lines.next().and_then(|s| s.split_whitespace().nth(1));
    let body = &bytes[end + 4..];
    for line in lines {
        let (key, value) = line.split_once(':').ok_or("invalid Incus header")?;
        if key.eq_ignore_ascii_case("transfer-encoding")
            || (key.eq_ignore_ascii_case("content-length")
                && value.trim().parse::<usize>() != Ok(body.len()))
        {
            return Err("unexpected Incus response framing".into());
        }
    }
    let response: Value =
        serde_json::from_slice(body).map_err(|e| format!("invalid Incus response: {e}"))?;
    if !matches!(status, Some("200" | "201" | "202"))
        || !matches!(response["type"].as_str(), Some("sync" | "async"))
    {
        return Err(format!("Incus request failed: {}", response["error"]));
    }
    Ok(response)
}

fn request(method: &str, path: &str, body: &[u8]) -> Result<Value, String> {
    if !path.starts_with("/1.0/")
        || !path.bytes().all(|b| b.is_ascii_graphic())
        || path.contains("..")
    {
        return Err("invalid local Incus path".into());
    }
    let exchange = || -> std::io::Result<Vec<u8>> {
        let mut socket = UnixStream::connect("/var/lib/incus/unix.socket")?;
        socket.set_read_timeout(Some(Duration::from_secs(300)))?;
        socket.set_write_timeout(Some(Duration::from_secs(30)))?;
        write!(
            socket,
            "{method} {path} HTTP/1.0\r\nHost: unix.socket\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )?;
        socket.write_all(body)?;
        let mut data = Vec::new();
        socket.read_to_end(&mut data)?;
        Ok(data)
    };
    let bytes = exchange().map_err(|e| format!("Incus {method} {path}: {e}"))?;
    decode(&bytes).map_err(|e| format!("{method} {path}: {e}"))
}

pub fn query<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let mut response = request("GET", path, &[])?;
    if response["type"] != "sync" || response["status_code"] != 200 {
        return Err(format!("unexpected Incus response for {path}"));
    }
    serde_json::from_value(response["metadata"].take()).map_err(|e| format!("Incus {path}: {e}"))
}

pub(crate) fn change(method: &str, path: &str, body: Option<Value>) -> Result<(), String> {
    let bytes = body.map(|v| v.to_string()).unwrap_or_default();
    let response = request(method, path, bytes.as_bytes())?;
    if response["type"] == "sync" && response["status_code"] == 200 {
        return Ok(());
    }
    let id = response["metadata"]["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
        .ok_or("missing Incus operation ID")?;
    if response["type"] != "async" || response["status_code"] != 100 {
        return Err("invalid Incus operation".into());
    }
    let done: Value = query(&format!("/1.0/operations/{id}/wait?project=prod"))?;
    if done["id"] != id || done["status_code"] != 200 || done["err"] != "" {
        return Err(format!("Incus operation {id} failed: {}", done["err"]));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_errors_truncation_and_redirects() {
        let body = r#"{"type":"sync","status_code":200,"metadata":[]}"#;
        for (status, size, success) in [
            (200, body.len(), true),
            (200, 1000, false),
            (302, body.len(), false),
            (500, body.len(), false),
        ] {
            assert_eq!(
                decode(
                    format!("HTTP/1.0 {status} response\r\nContent-Length: {size}\r\n\r\n{body}")
                        .as_bytes()
                )
                .is_ok(),
                success
            );
        }
        assert!(query::<Value>("/1.0/x\r\nInjected: y").is_err());
    }
}
