//! Keyed reads and conditional writes over `POST /app/read` and `POST /app/write`.
//!
//! Every read names a key. Independent reads share one request. Every write
//! is one list that the node commits as a unit, and the reply comes after
//! the write is on disk. A condition that fails refuses the whole list with
//! HTTP 409. The caller reads again.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure, Context, Result};
use lastdb_api::write::{OpCreate, OpReplace};
use lastdb_api::{
    FieldValues, FilePatch, KeyInput, OnlyTrue, OrderValue, Range, RangeAll, RangeFieldPrefix,
    ReadByKey, ReadByRange, ReadKeyList, ReadKeysPage, ReadRecordsPage, SchemaName, WriteCreate,
    WriteReplace,
};
use lastdb_app_client::{
    ApiError, CallOptions, Client, Error as ClientError, ErrorEnvelope, ReadItem, ReadRequest,
    ReadResult, WriteItem, WriteReply, WriteRequest,
};
use serde_json::Value;

use crate::lastdb::{backoff, read_options, truncate, KEY_FILLING_ATTEMPTS};
use crate::schemas;

const MAX_PAGES: usize = 500;
/// Keys or records asked for in one page of a range.
const PAGE_LIMIT: usize = 200;

/// One mutation of a write list.
pub type Mutation = WriteItem;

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

    fn to_input(&self) -> KeyInput {
        KeyInput {
            hash: self.hash.clone(),
            range: self.range.clone(),
        }
    }

    fn from_reply(key: &lastdb_api::Key) -> Option<Self> {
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
    fn to_item(&self, limit: usize, cursor: Option<&str>, keys_only: bool) -> ReadItem {
        let schema = SchemaName(schemas::runtime_name(self.schema));
        let range = match &self.filter {
            Filter::Key(key) => {
                debug_assert!(self.via.is_none() && cursor.is_none() && !keys_only);
                return ReadItem::ByKey(ReadByKey {
                    database: None,
                    schema,
                    key: key.to_input(),
                    via: None,
                    limit: None,
                    cursor: None,
                    keys_only: None,
                    file: None,
                    file_dir: None,
                });
            }
            Filter::Hash(hash) => Range::All(RangeAll { hash: hash.clone() }),
            Filter::FirstPart(hash, value) => Range::FieldPrefix(RangeFieldPrefix {
                hash: Some(hash.clone()),
                prefix: vec![OrderValue::String(value.clone())],
            }),
        };
        ReadItem::ByRange(ReadByRange {
            database: None,
            schema,
            range,
            via: self.via.map(str::to_owned),
            limit: Some(limit),
            cursor: cursor.map(str::to_owned),
            keys_only: keys_only.then_some(true),
            file: None,
            file_dir: None,
        })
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

    /// One read list, one answer for each read, in order. The generated
    /// client splits a list over the node's limit and sends a retryable
    /// refusal of the whole request again. A read item refused with a
    /// retryable code (a busy node, a key that LastDB is still filling) is
    /// answered inside HTTP 200, so the list is sent again here. Any other
    /// failed read is an error.
    fn batch(&self, reads: &[ReadItem]) -> Result<Vec<ReadResult>> {
        let request = ReadRequest {
            reads: reads.to_vec(),
        };
        let options = read_options();
        let mut attempt = 0u32;
        let results = loop {
            attempt += 1;
            let results = self
                .client
                .read(&request, &options)
                .context("a keyed read failed")?
                .results;
            let retryable = results.iter().any(|result| {
                matches!(result, ReadResult::Error(envelope) if ApiError::item(envelope).retryable())
            });
            if retryable && attempt < KEY_FILLING_ATTEMPTS {
                std::thread::sleep(backoff(attempt));
                continue;
            }
            break results;
        };
        ensure!(
            results.len() == reads.len(),
            "a keyed read returned {} answers for {} queries",
            results.len(),
            reads.len()
        );
        for result in &results {
            if let ReadResult::Error(envelope) = result {
                bail!(
                    "a keyed read failed: {}: {}",
                    envelope.error.code.as_str(),
                    envelope.error.message
                );
            }
        }
        Ok(results)
    }

    /// True only when each named schema has no primary key at all. This uses
    /// one bounded key-list read per schema in one request. A key, a cursor,
    /// a failed read, or an answer of the wrong shape is not proof of an empty
    /// schema and therefore returns false (or an error for the failed read).
    pub fn primary_keys_are_empty(&self, schema_names: &[&str]) -> Result<bool> {
        let reads: Vec<ReadItem> = schema_names
            .iter()
            .map(|schema| {
                ReadItem::KeyList(ReadKeyList {
                    database: None,
                    schema: SchemaName(schemas::runtime_name(schema)),
                    keys_only: OnlyTrue,
                    limit: Some(1),
                    cursor: None,
                })
            })
            .collect();
        let answers = self.batch(&reads)?;
        for answer in answers {
            let page = into_keys(answer)?;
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
            let queries: Vec<ReadItem> = pending
                .iter()
                .map(|(index, cursor)| {
                    let room = cap.saturating_sub(out[*index].rows.len()).max(1);
                    reads[*index].to_item(room.min(PAGE_LIMIT), cursor.as_deref(), false)
                })
                .collect();
            let results = self.batch(&queries)?;
            let mut next = Vec::new();
            for ((index, _), response) in pending.iter().zip(&results) {
                let target = &mut out[*index];
                let page = into_records(response.clone())?;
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
            let queries: Vec<ReadItem> = pending
                .iter()
                .map(|(index, cursor)| reads[*index].to_item(PAGE_LIMIT, cursor.as_deref(), true))
                .collect();
            let results = self.batch(&queries)?;
            let mut next = Vec::new();
            for ((index, _), response) in pending.iter().zip(&results) {
                let page = into_keys(response.clone()).context("a keyed count has no key array")?;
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
    /// unit and replies after the write is on disk. The generated client
    /// sends a refusal made before the node changed anything (a busy node)
    /// again. A timeout or a broken connection leaves the outcome unknown, so
    /// the caller gets the error and decides.
    pub fn write(&self, mutations: Vec<Mutation>) -> Result<WriteOutcome> {
        let count = mutations.len();
        ensure!(count > 0, "a write holds at least one mutation");
        let result = self
            .client
            .write(&WriteRequest { mutations }, &CallOptions::NONE);
        match result {
            Err(error) => {
                if let Some(api) = error.api().filter(|api| api.is_conflict()) {
                    return Ok(WriteOutcome::Conflict(conflict_detail(api)));
                }
                Err(error)
                    .context("LastDB did not confirm the write; read the record before a retry")
            }
            Ok(WriteReply::Applied(applied)) => {
                let revisions = applied.revisions;
                ensure!(
                    revisions.len() == count && revisions.iter().all(|id| !id.is_empty()),
                    "LastDB did not confirm the write: {} revisions for {count} mutations",
                    revisions.len()
                );
                Ok(WriteOutcome::Done)
            }
            Ok(WriteReply::Pending(_)) => {
                bail!("LastDB did not confirm the write: the node kept it as a proposal")
            }
        }
    }
}

/// A 409 names the first mutation whose condition failed. `index` is its
/// position in the list. `reason` is `exists`, `absent` or `revision`.
fn conflict_detail(error: &ApiError) -> String {
    let refusal = &error.error;
    let detail = match (refusal.index, refusal.reason) {
        (Some(index), Some(reason)) if !refusal.message.is_empty() => {
            format!(
                "index {index}, reason {}: {}",
                reason.as_str(),
                refusal.message
            )
        }
        (Some(index), Some(reason)) => format!("index {index}, reason {}", reason.as_str()),
        _ => error.to_string(),
    };
    truncate(&detail, 300)
}

fn next_cursor(cursor: Option<String>) -> Option<String> {
    cursor.filter(|text| !text.is_empty())
}

/// The records page of one read answer.
fn into_records(result: ReadResult) -> Result<ReadRecordsPage> {
    match result {
        ReadResult::Records(page) => Ok(page),
        ReadResult::Keys(_) => bail!("a key page answered a record read"),
        ReadResult::Error(envelope) => Err(refusal(&envelope).into()),
    }
}

/// The keys page of one `keys_only` read answer.
fn into_keys(result: ReadResult) -> Result<ReadKeysPage> {
    match result {
        ReadResult::Keys(page) => Ok(page),
        ReadResult::Records(_) => bail!("a record page answered a key read"),
        ReadResult::Error(envelope) => Err(refusal(&envelope).into()),
    }
}

/// The refusal of one failed read item as a client error.
fn refusal(envelope: &ErrorEnvelope) -> ClientError {
    ClientError::Api(Box::new(ApiError::item(envelope)))
}

fn parse_rows(records: &[lastdb_api::Record]) -> Result<Vec<Row>> {
    records
        .iter()
        .map(|value| {
            let key = Key::from_reply(&value.key).context("a record has no primary key")?;
            ensure!(!value.revision.is_empty(), "a record has no revision");
            let fields = value
                .record
                .0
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
    let schema = SchemaName(schemas::runtime_name(schema));
    let record = FieldValues(complete);
    match revision {
        Some(revision) => WriteItem::Replace(WriteReplace {
            database: None,
            schema,
            op: OpReplace,
            key: key.to_input(),
            record,
            revision: revision.to_owned(),
            file: FilePatch::Absent,
            inline_file: FilePatch::Absent,
        }),
        None => WriteItem::Create(WriteCreate {
            database: None,
            schema,
            op: OpCreate,
            key: key.to_input(),
            record,
            file: None,
            inline_file: None,
        }),
    }
}
