//! Keyed reads and native writes over `/api/queries/batch` and
//! `/api/mutations/batch`.
//!
//! Every read names a key. Independent reads share one batch request. Every
//! write is one batch that the node commits as a unit, with a durable
//! receipt.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};

use crate::lastdb::{payload, truncate, Client};
use crate::schemas;

/// The node charges one batch call at most this many examined keys.
const READ_WORK_KEYS: usize = 10_000;
/// The node accepts at most this many queries in one batch.
const MAX_BATCH_QUERIES: usize = 64;
const MAX_PAGES: usize = 500;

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
    /// Every record under one hash.
    Hash(String),
    /// The records under one hash whose range starts with a prefix.
    Prefix(String, String),
}

impl Filter {
    fn wire(&self) -> Value {
        match self {
            Filter::Hash(hash) => json!({"HashKey": hash}),
            Filter::Prefix(hash, prefix) => {
                json!({"HashRangePrefix": {"hash": hash, "prefix": prefix}})
            }
        }
    }
}

/// One keyed read: a schema, an optional named alternate key, and a filter.
#[derive(Debug, Clone)]
pub struct Read {
    pub schema: &'static str,
    pub key_name: Option<&'static str>,
    pub filter: Filter,
}

impl Read {
    pub fn primary(schema: &'static str, hash: impl Into<String>) -> Self {
        Self {
            schema,
            key_name: None,
            filter: Filter::Hash(hash.into()),
        }
    }

    pub fn by(schema: &'static str, key_name: &'static str, filter: Filter) -> Self {
        Self {
            schema,
            key_name: Some(key_name),
            filter,
        }
    }

    fn wire(&self) -> Value {
        let mut query = json!({
            "schema_name": schemas::runtime_name(self.schema),
            "filter": self.filter.wire(),
        });
        if let Some(name) = self.key_name {
            query["key_name"] = json!(name);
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
    pub revision: Value,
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
            "a read batch holds at most {MAX_BATCH_QUERIES} queries"
        );
        let response = self.client.read(
            "POST",
            "/api/queries/batch",
            Some(&json!({"queries": queries})),
        )?;
        let results = payload(&response)
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("the read batch has no results"))?;
        ensure!(
            results.len() == queries.len(),
            "the read batch returned {} results for {} queries",
            results.len(),
            queries.len()
        );
        results
            .iter()
            .map(|item| {
                ensure!(
                    item["status"]
                        .as_u64()
                        .is_some_and(|status| (200..300).contains(&status)),
                    "a keyed read failed: {}",
                    truncate(&item.to_string(), 400)
                );
                Ok(payload(&item["response"]).clone())
            })
            .collect()
    }

    /// Run independent keyed reads in shared batch requests. Each read follows
    /// its cursor until its key is complete or it holds `cap` records.
    pub fn read_all(&self, reads: &[Read], cap: usize) -> Result<Vec<Rows>> {
        let mut out: Vec<Rows> = reads.iter().map(|_| Rows::default()).collect();
        let mut pending: Vec<(usize, Option<Value>)> =
            (0..reads.len()).map(|index| (index, None)).collect();
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            if pending.is_empty() {
                return Ok(out);
            }
            // Each record costs one address plus the work of each field, and
            // every query in the batch shares the budget.
            let widest = pending
                .iter()
                .map(|(index, _)| schemas::field_count(reads[*index].schema))
                .max()
                .unwrap_or(1);
            let per_record = 1 + 6 * widest;
            let limit = (READ_WORK_KEYS / 2 / (per_record * pending.len())).clamp(1, 128);
            let queries: Vec<Value> = pending
                .iter()
                .map(|(index, cursor)| {
                    let mut query = reads[*index].wire();
                    query["limit"] = json!(limit);
                    if let Some(cursor) = cursor {
                        query["cursor"] = cursor.clone();
                    }
                    query
                })
                .collect();
            let results = self.batch(&queries)?;
            let mut next = Vec::new();
            for ((index, _), response) in pending.iter().zip(&results) {
                ensure!(response["ok"] == true, "a keyed read did not complete");
                let target = &mut out[*index];
                target.rows.extend(parse_rows(response)?);
                match response.get("has_more").and_then(Value::as_bool) {
                    Some(false) => {}
                    Some(true) if target.rows.len() >= cap => target.truncated = true,
                    Some(true) => {
                        let cursor = response
                            .get("next_cursor")
                            .filter(|value| !value.is_null() && value.as_str() != Some(""))
                            .context("a keyed read has no continuation cursor")?;
                        ensure!(
                            seen.insert((*index, cursor.to_string())),
                            "a keyed read repeated a cursor"
                        );
                        next.push((*index, Some(cursor.clone())));
                    }
                    None => bail!("a keyed read has no completion flag"),
                }
            }
            pending = next;
        }
        bail!("a keyed read exceeds {MAX_PAGES} pages")
    }

    /// The exact count of each keyed read, in one batch request. No record
    /// leaves the node.
    pub fn count(&self, reads: &[Read]) -> Result<Vec<u64>> {
        if reads.is_empty() {
            return Ok(Vec::new());
        }
        let queries: Vec<Value> = reads
            .iter()
            .map(|read| {
                let mut query = read.wire();
                query["response_format"] = json!("count");
                query
            })
            .collect();
        self.batch(&queries)?
            .iter()
            .map(|response| {
                ensure!(
                    response["exact"] == true,
                    "the node did not return an exact keyed count"
                );
                response["total_count"]
                    .as_u64()
                    .context("the keyed count has no total")
            })
            .collect()
    }

    /// One native batch. The node commits every mutation in it as a unit and
    /// acknowledges after the flush to disk.
    pub fn write(&self, mutations: Vec<Value>) -> Result<WriteOutcome> {
        let count = mutations.len();
        let (status, response) = self
            .client
            .write("/api/mutations/batch", &json!({"mutations": mutations}))
            .context("LastDB did not confirm the write; read the record before a retry")?;
        let receipt = payload(&response);
        if status == 409 {
            return Ok(WriteOutcome::Conflict(truncate(&receipt.to_string(), 300)));
        }
        ensure!(
            status == 200,
            "write -> HTTP {status}: {}",
            truncate(&receipt.to_string(), 400)
        );
        ensure!(
            receipt["durability"] == "durable"
                && receipt["count"].as_u64() == Some(count as u64)
                && receipt["mutation_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.len() == count),
            "LastDB did not return a durable receipt for the write: {}",
            truncate(&receipt.to_string(), 300)
        );
        Ok(WriteOutcome::Done)
    }
}

fn parse_rows(response: &Value) -> Result<Vec<Row>> {
    response
        .get("results")
        .and_then(Value::as_array)
        .context("a keyed read has no record array")?
        .iter()
        .map(|value| {
            let key = value
                .get("key")
                .and_then(Key::from_wire)
                .context("a record has no primary key")?;
            let revision = value.get("revision").cloned().unwrap_or(Value::Null);
            ensure!(
                revision.as_str().is_some_and(|text| !text.is_empty()),
                "a record has no revision"
            );
            let fields = value
                .get("fields")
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

/// One mutation of a native batch. `expected` is `None` for a create (the key
/// must be absent) and the read revision for a replace.
pub fn mutation(
    schema: &str,
    key: &Key,
    record: &Fields,
    alternates: Value,
    expected: Option<&Value>,
) -> Value {
    let complete: serde_json::Map<String, Value> = schemas::fields(schema)
        .into_iter()
        .map(|field| {
            let value = record.get(field).cloned().unwrap_or_default();
            (field.to_string(), Value::String(value))
        })
        .collect();
    let (mutation_type, condition) = match expected {
        Some(revision) => ("replace", json!({"type": "revision", "revision": revision})),
        None => ("create", json!({"type": "absent"})),
    };
    json!({
        "type": "mutation",
        "schema": schemas::runtime_name(schema),
        "key_value": key.wire(),
        "record": complete,
        "alternates": alternates,
        "mutation_type": mutation_type,
        "expected": condition,
        "durability": "durable",
    })
}
