//! The app's use of `lastdb_app_client`: the client name, the request
//! deadline and the retry of a busy node. The crate finds the socket, speaks
//! the app API and names each refusal by a code.

use std::env;
use std::time::Duration;

use anyhow::{Context, Result};
use lastdb_app_client::{Answer, Client, Error};

/// The name `lastdb ops` groups this app's load by.
const CLIENT_NAME: &str = "papercut";
const REQUEST_TIMEOUT_DEFAULT_SECS: u64 = 60;
const REQUEST_TIMEOUT_ENV: &str = "PAPERCUT_REQUEST_TIMEOUT_SECS";

/// A busy node is retried this many times, the first attempt included.
pub const BUSY_ATTEMPTS: u32 = 4;
/// A read through a key that LastDB is still filling waits up to 10 seconds
/// on the node and is then refused with the code `key_filling`. The read is
/// sent again, 30 runs in all (about five minutes).
pub const KEY_FILLING_ATTEMPTS: u32 = 30;

/// The client for the socket the launcher or `lastdb dev exec` names.
pub fn connect() -> Result<Client> {
    let secs = env::var(REQUEST_TIMEOUT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(REQUEST_TIMEOUT_DEFAULT_SECS);
    Ok(Client::connect(CLIENT_NAME)
        .context("connect to LastDB")?
        .with_timeout(Duration::from_secs(secs)))
}

/// The node refused the call because it is loaded: HTTP 503, or the code
/// `busy`. Nothing was changed, so a replay is safe.
pub fn is_busy(error: &Error) -> bool {
    error.is_busy() || error.api().is_some_and(|api| api.code == "busy")
}

/// One read of a list failed with the code `busy`.
pub fn answer_is_busy(answer: &Answer) -> bool {
    matches!(answer, Answer::Error(api) if api.code == "busy")
}

pub fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(50 * 2u64.pow(attempt.saturating_sub(1).min(4)))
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
