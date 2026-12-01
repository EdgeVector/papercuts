//! Keyed reads and conditional writes over `POST /v1/read` and `POST /v1/write`.
//!
//! Every read names a key. Independent reads share one request. Every write
//! is one list that the node commits as a unit, and the reply comes after
//! the write is on disk. A condition that fails refuses the whole list with
//! HTTP 409. The caller reads again.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};

use crate::lastdb::{truncate, Client};
use crate::schemas;

/// The node accepts at most this many reads in one request.
const MAX_BATCH_QUERIES: usize = 64;
const MAX_PAGES: usize = 500;
/// Keys or records asked for in one page of a range.
const PAGE_LIMIT: usize = 200;
/// A busy node is retried this many times, the first attempt included.
const BUSY_ATTEMPTS: u32 = 4;

pub type Fields = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub hash: String,
    pub range: Option<String>,
}

impl Key {
    pub fn hash(hash: impl Into<String>) -> Self {
        Self {
            hash: hash.into(),
            range: None,
        }
    }

    pub fn hash_range(hash: impl Into<String>, range: impl Into<String>) -> Self {
        Self {
            hash: hash.into(),
            range: Some(range.into()),
        }
    }

    pub fn wire(&self) -> Value {
        json!({"hash": self.hash, "range": self.range})
    }

    fn from_wire(value: &Value) -> Option<Self> {
        Some(Self {
            hash: value.get("hash")?.as_str()?.to_string(),
            range: value
                .get("range")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

#[derive(Debug, Clone)]
pub enum Filter {
    /// One record by its primary key. The read sends `key` with no range,
    /// limit or cursor, so the node answers it on its point path.
    Key(Key),
    /// Every record under one hash.
    Hash(String),
    /// The records under one hash of a marked field whose first `order_by`
    /// field holds exactly this value: a whole part, never a part of one.
    FirstPart(String, String),
}

/// One keyed read: a schema, an optional field marked as an alternate key,
/// and a filter.
#[derive(Debug, Clone)]
pub struct Read {
    pub schema: &'static str,
    pub via: Option<&'static str>,
    pub filter: Filter,
}

impl Read {
    /// One record of a hash schema, by its primary key: a point read.
    pub fn key(schema: &'static str, hash: impl Into<String>) -> Self {
        Self {
            schema,
            via: None,
            filter: Filter::Key(Key::hash(hash)),
        }
    }

    /// Every record under one hash of a hash-range schema, a page at a time.
    pub fn under(schema: &'static str, hash: impl Into<String>) -> Self {
        Self {
            schema,
            via: None,
            filter: Filter::Hash(hash.into()),
        }
    }

    /// A read through a field the schema marks as an alternate key.
    pub fn by(schema: &'static str, via: &'static str, filter: Filter) -> Self {
        Self {
            schema,
            via: Some(via),
            filter,
        }
    }

    /// The wire form of one read. A point read carries only the schema and
    /// the key: one record, no page. A range read carries the page limit and
    /// the cursor, and `via` when it reads through a marked field. A prefix
    /// is a list of whole typed values, one for each `order_by` field from
    /// the left.
    fn wire(&self, limit: usize, cursor: Option<&str>, keys_only: bool) -> Value {
        if let Filter::Key(key) = &self.filter {
            debug_assert!(self.via.is_none() && cursor.is_none() && !keys_only);
            let mut wire_key = json!({"hash": key.hash});
            if let Some(range) = &key.range {
                wire_key["range"] = json!(range);
            }
            return json!({
                "schema": schemas::runtime_name(self.schema),
                "key": wire_key,
            });
        }
        let mut query = json!({
            "schema": schemas::runtime_name(self.schema),
            "limit": limit,
        });
        if let Some(field) = self.via {
            query["via"] = json!(field);
        }
        query["range"] = match &self.filter {
            Filter::Key(_) => unreachable!("a point read returned above"),
            Filter::Hash(hash) => json!({"hash": hash}),
            Filter::FirstPart(hash, value) => json!({"hash": hash, "prefix": [value]}),
        };
        if let Some(cursor) = cursor {
            query["cursor"] = json!(cursor);
        }
        if keys_only {
            query["keys_only"] = json!(true);
        }
        query
    }
}

/// One record as a read returned it. `key` is the primary key, also for a
/// read through an alternate key. `revision` guards the next write.
#[derive(Debug, Clone)]
pub struct Row {
    pub key: Key,
    pub fields: Fields,
    pub revision: String,
}

impl Row {
    pub fn get(&self, field: &str) -> &str {
        self.fields.get(field).map_or("", String::as_str)
    }
}

/// The records of one read. `truncated` says the cap stopped the read before
/// the key was complete.
#[derive(Debug, Clone, Default)]
pub struct Rows {
    pub rows: Vec<Row>,
    pub truncated: bool,
}

pub enum WriteOutcome {
    Done,
    /// A record changed between the read and the write, or a key that must be
    /// absent exists. The caller reads again.
    Conflict(String),
}

pub struct Store {
    client: Client,
}

impl Store {
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    fn batch(&self, queries: &[Value]) -> Result<Vec<Value>> {
        ensure!(
            queries.len() <= MAX_BATCH_QUERIES,
            "a read holds at most {MAX_BATCH_QUERIES} queries"
        );
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let response =
                self.client
                    .read("POST", "/v1/read", Some(&json!({"reads": queries})))?;
            let results = response
                .get("results")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("the read has no results"))?;
            ensure!(
                results.len() == queries.len(),
                "the read returned {} results for {} queries",
                results.len(),
                queries.len()
            );
            if results.iter().any(result_is_busy) && attempt < BUSY_ATTEMPTS {
                std::thread::sleep(backoff(attempt));
                continue;
            }
            return results
                .iter()
                .map(|item| {
                    if let Some(message) = item_error(item) {
                        bail!("a keyed read failed: {message}");
                    }
                    Ok(item.clone())
                })
                .collect();
        }
    }

    /// Run independent keyed reads in shared requests. Each read follows its
    /// cursor until its key is complete or it holds `cap` records.
    pub fn read_all(&self, reads: &[Read], cap: usize) -> Result<Vec<Rows>> {
        ensure!(cap > 0, "a read cap must be at least 1");
        if reads.is_empty() {
            return Ok(Vec::new());
        }
        let mut out: Vec<Rows> = reads.iter().map(|_| Rows::default()).collect();
        let mut pending: Vec<(usize, Option<String>)> =
            (0..reads.len()).map(|index| (index, None)).collect();
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            if pending.is_empty() {
                return Ok(out);
            }
            let queries: Vec<Value> = pending
                .iter()
                .map(|(index, cursor)| {
                    let room = cap.saturating_sub(out[*index].rows.len()).max(1);
                    reads[*index].wire(room.min(PAGE_LIMIT), cursor.as_deref(), false)
                })
                .collect();
            let results = self.batch(&queries)?;
            let mut next = Vec::new();
            for ((index, _), response) in pending.iter().zip(&results) {
                let target = &mut out[*index];
                let mut parsed = parse_rows(response)?;
                let room = cap.saturating_sub(target.rows.len());
                let more = next_cursor(response)?;
                if parsed.len() > room {
                    parsed.truncate(room);
                    target.rows.extend(parsed);
                    target.truncated = true;
                    continue;
                }
                target.rows.extend(parsed);
                if more.is_some() && target.rows.len() >= cap {
                    target.truncated = true;
                } else if let Some(cursor) = more {
                    ensure!(
                        seen.insert((*index, cursor.clone())),
                        "a keyed read repeated a cursor"
                    );
                    next.push((*index, Some(cursor)));
                }
            }
            pending = next;
        }
        bail!("a keyed read exceeds {MAX_PAGES} pages")
    }

    /// The count of each keyed range. The app API has no count form, so this
    /// pages a `keys_only` range and counts the keys. A failed or unfinished
    /// page is an error, and the caller prints no number.
    pub fn count(&self, reads: &[Read]) -> Result<Vec<u64>> {
        if reads.is_empty() {
            return Ok(Vec::new());
        }
        ensure!(
            reads
                .iter()
                .all(|read| !matches!(read.filter, Filter::Key(_))),
            "a keyed count takes a range, not a point read"
        );
        let mut totals = vec![0u64; reads.len()];
        let mut pending: Vec<(usize, Option<String>)> =
            (0..reads.len()).map(|index| (index, None)).collect();
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            if pending.is_empty() {
                return Ok(totals);
            }
            let queries: Vec<Value> = pending
                .iter()
                .map(|(index, cursor)| reads[*index].wire(PAGE_LIMIT, cursor.as_deref(), true))
                .collect();
            let results = self.batch(&queries)?;
            let mut next = Vec::new();
            for ((index, _), response) in pending.iter().zip(&results) {
                let keys = response
                    .get("keys")
                    .and_then(Value::as_array)
                    .context("a keyed count has no key array")?;
                totals[*index] = totals[*index].saturating_add(keys.len() as u64);
                if let Some(cursor) = next_cursor(response)? {
                    ensure!(
                        seen.insert((*index, cursor.clone())),
                        "a keyed read repeated a cursor"
                    );
                    next.push((*index, Some(cursor)));
                }
            }
            pending = next;
        }
        bail!("a keyed read exceeds {MAX_PAGES} pages")
    }

    /// One app API write. The node commits every mutation in the list as a
    /// unit and replies after the write is on disk.
    pub fn write(&self, mutations: Vec<Value>) -> Result<WriteOutcome> {
        let count = mutations.len();
        ensure!(count > 0, "a write holds at least one mutation");
        let (status, response) = self
            .client
            .write("/v1/write", &json!({"mutations": mutations}))
            .context("LastDB did not confirm the write; read the record before a retry")?;
        if status == 409 {
            return Ok(WriteOutcome::Conflict(conflict_detail(&response)));
        }
        ensure!(
            status == 200,
            "write -> HTTP {status}: {}",
            truncate(&response.to_string(), 400)
        );
        let revisions = response.get("revisions").and_then(Value::as_array);
        ensure!(
            response.get("written").and_then(Value::as_u64) == Some(count as u64)
                && revisions.is_some_and(|ids| {
                    ids.len() == count
                        && ids
                            .iter()
                            .all(|id| id.as_str().is_some_and(|text| !text.is_empty()))
                }),
            "LastDB did not confirm the write: {}",
            truncate(&response.to_string(), 300)
        );
        Ok(WriteOutcome::Done)
    }
}

/// A 409 names the first mutation whose condition failed. `index` is its
/// position in the list. `reason` is `exists`, `absent` or `revision`.
fn conflict_detail(response: &Value) -> String {
    let Some(error) = response.get("error") else {
        return truncate(&response.to_string(), 300);
    };
    let index = error.get("index").and_then(Value::as_u64);
    let reason = error.get("reason").and_then(Value::as_str);
    let message = error.get("message").and_then(Value::as_str).unwrap_or("");
    let detail = match (index, reason) {
        (Some(index), Some(reason)) if !message.is_empty() => {
            format!("index {index}, reason {reason}: {message}")
        }
        (Some(index), Some(reason)) => format!("index {index}, reason {reason}"),
        _ => response.to_string(),
    };
    truncate(&detail, 300)
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(50 * 2u64.pow(attempt.saturating_sub(1).min(4)))
}

fn result_is_busy(item: &Value) -> bool {
    let Some(error) = item.get("error") else {
        return false;
    };
    if error.get("code").and_then(Value::as_str) == Some("busy") {
        return true;
    }
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    message.contains("service_timeout")
        || message.contains("too many concurrent reads")
        || message.contains("node is busy")
        || message.contains("handler deadline exceeded")
        || message.contains(crate::lastdb::KEY_FILLING)
}

fn item_error(item: &Value) -> Option<String> {
    let error = item.get("error")?;
    if error.is_null() {
        return None;
    }
    Some(format!(
        "{}: {}",
        error.get("code").and_then(Value::as_str).unwrap_or("error"),
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("a keyed read failed")
    ))
}

fn next_cursor(response: &Value) -> Result<Option<String>> {
    match response.get("next_cursor") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(other) => bail!(
            "a keyed read has a bad cursor: {}",
            truncate(&other.to_string(), 80)
        ),
    }
}

fn parse_rows(response: &Value) -> Result<Vec<Row>> {
    response
        .get("records")
        .and_then(Value::as_array)
        .context("a keyed read has no record array")?
        .iter()
        .map(|value| {
            let key = value
                .get("key")
                .and_then(Key::from_wire)
                .context("a record has no primary key")?;
            let revision = value
                .get("revision")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .context("a record has no revision")?
                .to_string();
            let fields = value
                .get("record")
                .and_then(Value::as_object)
                .context("a record has no fields")?
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(name, value)| {
                    let text = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_string);
                    (name.clone(), text)
                })
                .collect();
            Ok(Row {
                key,
                fields,
                revision,
            })
        })
        .collect()
}

/// One mutation of an app API write. `revision` is `None` for a create (no
/// record holds the key) and the read revision for a replace. It carries the
/// primary key and the complete record. LastDB computes the entries of the
/// marked fields from the record, so a mutation holds no alternate address.
pub fn mutation(schema: &str, key: &Key, record: &Fields, revision: Option<&str>) -> Value {
    let complete: serde_json::Map<String, Value> = schemas::fields(schema)
        .into_iter()
        .map(|field| {
            let value = record.get(field).cloned().unwrap_or_default();
            (field.to_string(), Value::String(value))
        })
        .collect();
    let mut body = json!({
        "schema": schemas::runtime_name(schema),
        "key": key.wire(),
        "record": Value::Object(complete),
    });
    match revision {
        Some(revision) => {
            body["op"] = json!("replace");
            body["revision"] = json!(revision);
        }
        None => {
            body["op"] = json!("create");
        }
    }
    body
}
