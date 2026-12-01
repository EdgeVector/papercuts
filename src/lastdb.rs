//! Minimal LastDB client: HTTP/1.1 over the local Unix socket.
//!
//! The app depends on the daemon and nothing else, so this file has no
//! dependency on the LastDB workspace, on Loom, or on the brain app. It
//! speaks only the app API (`POST /v1/read` and `POST /v1/write`). Every
//! request carries `X-LastDB-Client: papercut`, the name `lastdb ops` groups
//! load by. When the launcher sets `LASTDB_APP`, the request also carries
//! `X-LastDB-App` with that app id.

use std::env;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

pub const CLIENT_HEADER: &str = "papercut";

const SOCKET_FILE_NAME: &str = "folddb.sock";
const REQUEST_TIMEOUT_DEFAULT_SECS: u64 = 60;
const REQUEST_TIMEOUT_ENV: &str = "PAPERCUT_REQUEST_TIMEOUT_SECS";
const SOCKET_ENV: &str = "PAPERCUT_SOCKET_PATH";

/// A busy node is retried this many times, the first attempt included.
/// `service_timeout` and "node is busy" are load signals, not a dead node.
const BUSY_ATTEMPTS: u32 = 4;

fn request_timeout() -> Duration {
    let secs = env::var(REQUEST_TIMEOUT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(REQUEST_TIMEOUT_DEFAULT_SECS);
    Duration::from_secs(secs)
}

/// Order: `LASTDB_SOCKET_PATH` (the launcher's app socket), `PAPERCUT_SOCKET_PATH`,
/// `LASTDB_SOCKET` (an unrestricted install probe's owner socket), then
/// `$LASTDB_HOME/data/folddb.sock`. The default home is `~/.lastdb`.
pub fn resolve_socket_path() -> PathBuf {
    for name in ["LASTDB_SOCKET_PATH", SOCKET_ENV, "LASTDB_SOCKET"] {
        if let Ok(path) = env::var(name) {
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
    }
    let home = env::var("HOME").unwrap_or_default();
    let lastdb_home = env::var("LASTDB_HOME")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("{home}/.lastdb"));
    PathBuf::from(lastdb_home)
        .join("data")
        .join(SOCKET_FILE_NAME)
}

/// A read through a marked field that LastDB is still filling waits up to 10
/// seconds on the node and is then refused with this text. The read is sent
/// again.
pub const KEY_FILLING: &str = "alternate key filling";

/// The node refused the request before it changed anything. A replay is safe.
fn refused_before_commit(status: u16, body: &str) -> bool {
    if status == 503 {
        return true;
    }
    let body = body.to_ascii_lowercase();
    body.contains("node is busy")
        || body.contains("persist_queue_full")
        || body.contains("mutation capture queue remained full")
        || body.contains("retry before local commit")
        || body.contains("too many concurrent reads")
}

/// A read can also be replayed after the node gave up on it.
fn read_is_transient(status: u16, body: &str) -> bool {
    if refused_before_commit(status, body) {
        return true;
    }
    let body = body.to_ascii_lowercase();
    body.contains("service_timeout")
        || body.contains("handler deadline exceeded")
        || body.contains(KEY_FILLING)
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(50 * 2u64.pow(attempt.saturating_sub(1).min(4)))
}

/// The launcher sets this to the app id. Empty means a developer run on the
/// owner socket, which sends no app id.
fn app_id() -> Result<Option<String>> {
    match env::var("LASTDB_APP") {
        Err(_) => Ok(None),
        Ok(value) if value.is_empty() => Ok(None),
        Ok(value) if value.bytes().any(|byte| byte == b'\r' || byte == b'\n') => {
            bail!("LASTDB_APP contains a line break")
        }
        Ok(value) => Ok(Some(value)),
    }
}

#[derive(Clone)]
pub struct Client {
    socket_path: PathBuf,
}

impl Client {
    pub fn from_env() -> Self {
        Self {
            socket_path: resolve_socket_path(),
        }
    }

    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }

    /// A read. Busy answers are retried with backoff; a non-2xx is an error.
    pub fn read(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let (status, value) = self.raw(method, path, body)?;
            if read_is_transient(status, &value.to_string()) && attempt < BUSY_ATTEMPTS {
                std::thread::sleep(backoff(attempt));
                continue;
            }
            if !(200..300).contains(&status) {
                bail!(
                    "lastdb {method} {path} -> HTTP {status}: {}",
                    truncate(&value.to_string(), 400)
                );
            }
            return Ok(value);
        }
    }

    /// A write. Only an answer that says the node changed nothing is retried.
    /// A timeout or a broken connection leaves the outcome unknown, so the
    /// caller gets the error and decides.
    pub fn write(&self, path: &str, body: &Value) -> Result<(u16, Value)> {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let (status, value) = self.raw("POST", path, Some(body))?;
            if refused_before_commit(status, &value.to_string()) && attempt < BUSY_ATTEMPTS {
                std::thread::sleep(backoff(attempt));
                continue;
            }
            return Ok((status, value));
        }
    }

    fn raw(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value)> {
        let deadline = request_timeout();
        let started = Instant::now();
        let mut stream = UnixStream::connect(&self.socket_path)
            .with_context(|| format!("connect {}", self.socket_path.display()))?;
        stream.set_write_timeout(Some(deadline))?;
        stream.set_read_timeout(Some(deadline))?;

        let payload = match body {
            Some(value) => serde_json::to_vec(value)?,
            None => Vec::new(),
        };
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nX-LastDB-Client: {CLIENT_HEADER}\r\nAccept: application/json\r\nConnection: close\r\n"
        );
        if let Some(app_id) = app_id()? {
            head.push_str(&format!("X-LastDB-App: {app_id}\r\n"));
        }
        if body.is_some() {
            head.push_str("Content-Type: application/json\r\n");
            head.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        if !payload.is_empty() {
            stream.write_all(&payload)?;
        }
        stream.flush()?;

        let mut raw = Vec::new();
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let left = deadline
                .checked_sub(started.elapsed())
                .filter(|left| !left.is_zero())
                .ok_or_else(|| {
                    anyhow!(
                        "lastdb {method} {path} timed out after {}s",
                        deadline.as_secs()
                    )
                })?;
            // On macOS this call fails with EINVAL once the node has answered
            // and closed its end. The answer is still in the buffer, so the
            // read below must run; the timeout set before the request holds.
            let _ = stream.set_read_timeout(Some(left));
            let count = match stream.read(&mut buffer) {
                Ok(count) => count,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    bail!(
                        "lastdb {method} {path} timed out after {}s",
                        deadline.as_secs()
                    )
                }
                Err(error) => return Err(error.into()),
            };
            if count == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..count]);
            if let Some(end) = framed_response_end(&raw)? {
                raw.truncate(end);
                break;
            }
        }

        let split = find_header_end(&raw)
            .ok_or_else(|| anyhow!("malformed response from {}", self.socket_path.display()))?;
        let headers = String::from_utf8_lossy(&raw[..split]).to_string();
        let body_bytes = &raw[split + 4..];
        let status = parse_status(&headers)
            .ok_or_else(|| anyhow!("no status line in response: {headers}"))?;
        let decoded = if header_says_chunked(&headers) {
            decode_chunked(body_bytes)?
        } else {
            body_bytes.to_vec()
        };
        let text = String::from_utf8_lossy(&decoded).to_string();
        if text.trim().is_empty() {
            return Ok((status, Value::Null));
        }
        // A non-2xx body can be plain text. Keep it as a string.
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok((status, value))
    }
}

fn framed_response_end(raw: &[u8]) -> Result<Option<usize>> {
    let Some(split) = find_header_end(raw) else {
        return Ok(None);
    };
    let body_start = split + 4;
    let headers = String::from_utf8_lossy(&raw[..split]);
    if header_says_chunked(&headers) {
        return Ok(chunked_body_len(&raw[body_start..])?.map(|len| body_start + len));
    }
    if let Some(len) = content_length(&headers)? {
        let end = body_start
            .checked_add(len)
            .ok_or_else(|| anyhow!("Content-Length overflow"))?;
        return Ok((raw.len() >= end).then_some(end));
    }
    if parse_status(&headers)
        .is_some_and(|status| (100..200).contains(&status) || status == 204 || status == 304)
    {
        return Ok(Some(body_start));
    }
    Ok(None)
}

fn content_length(headers: &str) -> Result<Option<usize>> {
    let Some(value) = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim())
    }) else {
        return Ok(None);
    };
    Ok(Some(value.parse().with_context(|| {
        format!("invalid Content-Length `{value}`")
    })?))
}

fn chunked_body_len(body: &[u8]) -> Result<Option<usize>> {
    let mut pos = 0usize;
    loop {
        let Some(relative_line_end) = body[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let line_end = pos + relative_line_end;
        let size_text = String::from_utf8_lossy(&body[pos..line_end]);
        let size_hex = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .with_context(|| format!("bad chunk size `{size_hex}`"))?;
        pos = line_end + 2;
        if size == 0 {
            if body[pos..].starts_with(b"\r\n") {
                return Ok(Some(pos + 2));
            }
            return Ok(body[pos..]
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|end| pos + end + 4));
        }
        let Some(chunk_end) = pos.checked_add(size) else {
            bail!("chunk length overflow");
        };
        if body.len() < chunk_end + 2 {
            return Ok(None);
        }
        if &body[chunk_end..chunk_end + 2] != b"\r\n" {
            bail!("chunk body lacks trailing CRLF");
        }
        pos = chunk_end + 2;
    }
}

fn decode_chunked(body: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let line_end = body[pos..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .map(|p| pos + p)
            .ok_or_else(|| anyhow!("truncated chunk header"))?;
        let size_text = String::from_utf8_lossy(&body[pos..line_end]);
        let size_hex = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .with_context(|| format!("bad chunk size `{size_hex}`"))?;
        pos = line_end + 2;
        if size == 0 {
            break;
        }
        if pos + size > body.len() {
            bail!("truncated chunk body");
        }
        out.extend_from_slice(&body[pos..pos + size]);
        pos += size + 2;
    }
    Ok(out)
}

fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_status(headers: &str) -> Option<u16> {
    headers
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn header_says_chunked(headers: &str) -> bool {
    headers.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        line.starts_with("transfer-encoding:") && line.contains("chunked")
    })
}

pub fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}
