//! The app's use of `lastdb_app_client`: the client name, the request
//! deadline and the retry policy of a read. The generated client finds the
//! socket, speaks the contract types, names each refusal by its code and sends
//! a retryable refusal of the whole request again.

use std::env;
use std::time::Duration;

use anyhow::{Context, Result};
use lastdb_app_client::{CallOptions, Client, Retry};

/// The name `lastdb ops` groups this app's load by.
const CLIENT_NAME: &str = "papercut";
const REQUEST_TIMEOUT_DEFAULT_SECS: u64 = 60;
const REQUEST_TIMEOUT_ENV: &str = "PAPERCUT_REQUEST_TIMEOUT_SECS";

/// A read through a key that LastDB is still filling waits up to 10 seconds
/// on the node and is then refused with the code `key_filling`. The read is
/// sent again, 30 runs in all (about five minutes). The generated client does
/// this for a refusal of the whole request; [`crate::store`] does it for one
/// failed item of a read list, which the node answers inside HTTP 200.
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

/// The options of a read list: the contract retry policy, with as many runs
/// as a key that is still filling needs.
pub fn read_options() -> CallOptions {
    CallOptions {
        retry: Some(Retry {
            attempts: KEY_FILLING_ATTEMPTS,
            ..Retry::DEFAULT
        }),
        ..CallOptions::NONE
    }
}

/// The wait before the next run of a read list whose items were refused with
/// a retryable code.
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
