//! Keyed reads and conditional writes over `POST /v1/read` and `POST /v1/write`.
//!
//! Every read names a key. Independent reads share one request. Every write
//! is one list that the node commits as a unit, and the reply comes after
//! the write is on disk. A condition that fails refuses the whole list with
//! HTTP 409. The caller reads again.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

use lastdb_app_client::{self as sdk, Answer, Client, Error as ClientError};

use crate::lastdb::{
    answer_is_busy, backoff, is_busy, truncate, BUSY_ATTEMPTS, KEY_FILLING_ATTEMPTS,
};
use crate::schemas;

/// The node accepts at most this many reads in one request.
const MAX_BATCH_QUERIES: usize = sdk::READS_PER_REQUEST;
const MAX_PAGES: usize = 500;
/// Keys or records asked for in one page of a range.
const PAGE_LIMIT: usize = 200;

/// One mutation of a write list.
pub type Mutation = sdk::Write;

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

    fn to_sdk(&self) -> sdk::Key {
        sdk::Key {
            hash: Some(self.hash.clone()),
            range: self.range.clone(),
        }
    }

    fn from_sdk(key: &sdk::Key) -> Option<Self> {
        Some(Self {
            hash: key.hash.clone()?,
            range: key.range.clone(),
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

    /// The client form of one read. A point read carries only the schema and
    /// the key: one record, no page. A range read carries the page limit and
    /// the cursor, and `via` when it reads through a marked field. A prefix
    /// is a list of whole typed values, one for each `order_by` field from
    /// the left.
    fn to_sdk(&self, limit: usize, cursor: Option<&str>, keys_only: bool) -> sdk::Read {
        let schema = schemas::runtime_name(self.schema);
        let range = match &self.filter {
            Filter::Key(key) => {
                debug_assert!(self.via.is_none() && cursor.is_none() && !keys_only);
                return sdk::Read::key(&schema, key.to_sdk());
            }
            Filter::Hash(hash) => json!({"hash": hash}),
            Filter::FirstPart(hash, value) => json!({"hash": hash, "prefix": [value]}),
        };
        let mut read =
            sdk::Read::range(&schema, range).limit(u32::try_from(limit).unwrap_or(u32::MAX));
        if let Some(field) = self.via {
            read = read.via(field);
        }
        if let Some(cursor) = cursor {
            read = read.cursor(cursor);
        }
        if keys_only {
            read = read.keys_only();
        }
        read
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

    /// One request of at most 64 reads, one answer for each, in order. A busy
    /// node is asked again. A read through a key that LastDB is still filling
    /// is sent again by its code. Any other failed read is an error.
    fn batch(&self, reads: &[sdk::Read]) -> Result<Vec<Answer>> {
        ensure!(
            reads.len() <= MAX_BATCH_QUERIES,
            "a read holds at most {MAX_BATCH_QUERIES} queries"
        );
        let answers = sdk::retry_key_filling(KEY_FILLING_ATTEMPTS, || {
            let mut attempt = 0u32;
            loop {
                attempt += 1;
                let result = self.client.read(reads);
                let busy = match &result {
                    Ok(answers) => answers.iter().any(answer_is_busy),
                    Err(error) => is_busy(error),
                };
                if busy && attempt < BUSY_ATTEMPTS {
                    std::thread::sleep(backoff(attempt));
                    continue;
                }
                let answers = result?;
                if let Some(Answer::Error(api)) = answers
                    .iter()
                    .find(|answer| matches!(answer, Answer::Error(api) if api.is_key_filling()))
                {
                    return Err(ClientError::from(api.clone()));
                }
                return Ok(answers);
            }
        })?;
        ensure!(
            answers.len() == reads.len(),
            "a keyed read returned {} answers for {} queries",
            answers.len(),
            reads.len()
        );
        for answer in &answers {
            if let Answer::Error(api) = answer {
                bail!("a keyed read failed: {}: {}", api.code, api.message);
            }
        }
        Ok(answers)
    }

    /// True only when each named schema has no primary key at all. This uses
    /// one bounded key-list read per schema in one request. A key, a cursor,
    /// a failed read, or an answer of the wrong shape is not proof of an empty
    /// schema and therefore returns false (or an error for the failed read).
    pub fn primary_keys_are_empty(&self, schema_names: &[&str]) -> Result<bool> {
        let reads: Vec<sdk::Read> = schema_names
            .iter()
            .map(|schema| sdk::Read::key_list(&schemas::runtime_name(schema)).limit(1))
            .collect();
        let answers = self.batch(&reads)?;
        for answer in answers {
            let page = answer.into_keys()?;
            if !page.keys.is_empty() || next_cursor(page.next_cursor).is_some() {
                return Ok(false);
            }
        }
        Ok(true)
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
            let queries: Vec<sdk::Read> = pending
                .iter()
                .map(|(index, cursor)| {
                    let room = cap.saturating_sub(out[*index].rows.len()).max(1);
                    reads[*index].to_sdk(room.min(PAGE_LIMIT), cursor.as_deref(), false)
                })
                .collect();
            let results = self.batch(&queries)?;
            let mut next = Vec::new();
            for ((index, _), response) in pending.iter().zip(&results) {
                let target = &mut out[*index];
                let page = response.clone().into_records()?;
                let more = next_cursor(page.next_cursor);
                let mut parsed = parse_rows(&page.records)?;
                let room = cap.saturating_sub(target.rows.len());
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
            let queries: Vec<sdk::Read> = pending
                .iter()
                .map(|(index, cursor)| reads[*index].to_sdk(PAGE_LIMIT, cursor.as_deref(), true))
                .collect();
            let results = self.batch(&queries)?;
            let mut next = Vec::new();
            for ((index, _), response) in pending.iter().zip(&results) {
                let page = response
                    .clone()
                    .into_keys()
                    .context("a keyed count has no key array")?;
                totals[*index] = totals[*index].saturating_add(page.keys.len() as u64);
                if let Some(cursor) = next_cursor(page.next_cursor) {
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
    /// unit and replies after the write is on disk. A busy node refused the
    /// list before it changed anything, so only that refusal is sent again.
    /// A timeout or a broken connection leaves the outcome unknown, so the
    /// caller gets the error and decides.
    pub fn write(&self, mutations: Vec<Mutation>) -> Result<WriteOutcome> {
        let count = mutations.len();
        ensure!(count > 0, "a write holds at least one mutation");
        let mut attempt = 0u32;
        let result = loop {
            attempt += 1;
            match self.client.write(&mutations, None) {
                Err(error) if is_busy(&error) && attempt < BUSY_ATTEMPTS => {
                    std::thread::sleep(backoff(attempt));
                }
                other => break other,
            }
        };
        match result {
            Err(ClientError::Conflict(api)) => Ok(WriteOutcome::Conflict(conflict_detail(&api))),
            Err(error) => Err(error)
                .context("LastDB did not confirm the write; read the record before a retry"),
            Ok(sdk::Written::Applied { revisions }) => {
                ensure!(
                    revisions.len() == count && revisions.iter().all(|id| !id.is_empty()),
                    "LastDB did not confirm the write: {} revisions for {count} mutations",
                    revisions.len()
                );
                Ok(WriteOutcome::Done)
            }
            Ok(sdk::Written::Pending { .. }) => {
                bail!("LastDB did not confirm the write: the node kept it as a proposal")
            }
        }
    }
}

/// A 409 names the first mutation whose condition failed. `index` is its
/// position in the list. `reason` is `exists`, `absent` or `revision`.
fn conflict_detail(error: &sdk::ApiError) -> String {
    let detail = match (error.index, &error.reason) {
        (Some(index), Some(reason)) if !error.message.is_empty() => {
            format!("index {index}, reason {reason}: {}", error.message)
        }
        (Some(index), Some(reason)) => format!("index {index}, reason {reason}"),
        _ => error.to_string(),
    };
    truncate(&detail, 300)
}

fn next_cursor(cursor: Option<String>) -> Option<String> {
    cursor.filter(|text| !text.is_empty())
}

fn parse_rows(records: &[sdk::Record]) -> Result<Vec<Row>> {
    records
        .iter()
        .map(|value| {
            let key = Key::from_sdk(&value.key).context("a record has no primary key")?;
            ensure!(!value.revision.is_empty(), "a record has no revision");
            let fields = value
                .record
                .as_object()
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
                revision: value.revision.clone(),
            })
        })
        .collect()
}

/// One mutation of an app API write. `revision` is `None` for a create (no
/// record holds the key) and the read revision for a replace. It carries the
/// primary key and the complete record. LastDB computes the entries of the
/// marked fields from the record, so a mutation holds no alternate address.
pub fn mutation(schema: &str, key: &Key, record: &Fields, revision: Option<&str>) -> Mutation {
    let complete: serde_json::Map<String, Value> = schemas::fields(schema)
        .into_iter()
        .map(|field| {
            let value = record.get(field).cloned().unwrap_or_default();
            (field.to_string(), Value::String(value))
        })
        .collect();
    let schema = schemas::runtime_name(schema);
    let record = Value::Object(complete);
    match revision {
        Some(revision) => Mutation::replace(&schema, key.to_sdk(), record, revision),
        None => Mutation::create(&schema, key.to_sdk(), record),
    }
}
