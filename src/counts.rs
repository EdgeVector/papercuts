//! The number of papercuts in each state.
//!
//! `StateCount` holds one record per state, and the state is its key. A write
//! that creates a `Defect`, or moves one to another state, changes the counts
//! of the two states in the same `/app/v6/write` request: a `replace` at the
//! revision the command read. When two commands race on one count, the node
//! refuses the later write with HTTP 409 and that command reads again, so no
//! change is lost. `census` is then seven reads by key.
//!
//! The app never recomputes a count by itself and has no second way to read
//! one. A missing count record is an error that names `papercut recount`, in
//! `census` and in a write that would change that count. The sole exception
//! is the first file into a proven-empty store: it creates all seven records
//! with the Defect and its first Sighting. `recount` lists the `Defect` keys
//! of each state and writes the exact numbers.

use crate::model::STATES;
use crate::schemas::STATE_COUNT;
use crate::store::{self, Fields, Key, Mutation, Read, Rows};
use anyhow::{bail, ensure, Result};

pub const RECOUNT_HINT: &str =
    "run `papercut recount` to write the exact count of each state from the papercut keys";

/// One count record as a read returned it.
struct Held {
    /// `None` when the record does not hold a decimal number.
    count: Option<u64>,
    revision: String,
}

/// The count records of every state, at the revisions one read returned.
pub struct Counts {
    /// In `STATES` order. `None` where no record holds the state.
    held: Vec<Option<Held>>,
}

/// The seven point reads of the count records, in `STATES` order.
pub fn reads() -> Vec<Read> {
    STATES
        .iter()
        .map(|state| Read::key(STATE_COUNT, *state))
        .collect()
}

fn index(state: &str) -> Result<usize> {
    match STATES.iter().position(|known| *known == state) {
        Some(at) => Ok(at),
        None => bail!("unknown state '{state}'"),
    }
}

fn record(state: &str, count: u64) -> Fields {
    let mut fields = Fields::new();
    fields.insert("state".to_string(), state.to_string());
    fields.insert("count".to_string(), count.to_string());
    fields
}

impl Counts {
    /// `found` holds the results of `reads()`, in the same order.
    pub fn from_rows(found: Vec<Rows>) -> Result<Self> {
        ensure!(
            found.len() == STATES.len(),
            "the count read returned {} results for {} states",
            found.len(),
            STATES.len()
        );
        let mut held = Vec::with_capacity(STATES.len());
        for (state, rows) in STATES.iter().zip(found) {
            ensure!(
                !rows.truncated && rows.rows.len() <= 1,
                "the read of the count of '{state}' is incomplete; {RECOUNT_HINT}"
            );
            let Some(row) = rows.rows.into_iter().next() else {
                held.push(None);
                continue;
            };
            ensure!(
                row.key.hash == *state,
                "the read of the count of '{state}' returned the record at '{}'",
                row.key.hash
            );
            held.push(Some(Held {
                count: row.get("count").parse::<u64>().ok(),
                revision: row.revision,
            }));
        }
        Ok(Self { held })
    }

    fn count(&self, state: &str) -> Result<u64> {
        match &self.held[index(state)?] {
            Some(Held {
                count: Some(count), ..
            }) => Ok(*count),
            Some(Held { count: None, .. }) => {
                bail!("the count record of state '{state}' does not hold a number; {RECOUNT_HINT}")
            }
            None => bail!("the count record of state '{state}' is missing; {RECOUNT_HINT}"),
        }
    }

    /// The count of every state, in `STATES` order. A missing or unreadable
    /// record is an error: `census` prints no number rather than a zero.
    pub fn all(&self) -> Result<Vec<u64>> {
        let missing: Vec<&str> = STATES
            .iter()
            .zip(&self.held)
            .filter(|(_, held)| held.is_none())
            .map(|(state, _)| *state)
            .collect();
        ensure!(
            missing.is_empty(),
            "the count records of {} are missing; {RECOUNT_HINT}",
            missing.join(", ")
        );
        STATES.iter().map(|state| self.count(state)).collect()
    }

    /// The count before a recount, for the report. `None` where no record is.
    pub fn previous(&self) -> Vec<Option<u64>> {
        self.held
            .iter()
            .map(|held| held.as_ref().and_then(|held| held.count))
            .collect()
    }

    /// Whether every expected count record is absent. A partial set or an
    /// unreadable count is not fresh and must keep the normal recount path.
    pub fn all_missing(&self) -> bool {
        self.held.iter().all(Option::is_none)
    }

    /// The seven conditional creates for the first papercut in a
    /// proven-empty store. Each key remains conditioned absent, so a racing
    /// writer or recount makes the whole write conflict and the caller reads
    /// again instead of replaying these zero values.
    pub fn initial(&self) -> Result<Vec<Mutation>> {
        ensure!(
            self.all_missing(),
            "count records are not all absent; {RECOUNT_HINT}"
        );
        Ok(STATES
            .iter()
            .map(|state| {
                store::mutation(
                    STATE_COUNT,
                    &Key::hash(*state),
                    &record(state, if *state == "open" { 1 } else { 0 }),
                    None,
                )
            })
            .collect())
    }

    /// The count mutations of one `Defect` change. `from` is its state before
    /// the write, `None` for a new papercut. `to` is its state after. A change
    /// that keeps the state changes no count.
    pub fn moved(&self, from: Option<&str>, to: &str) -> Result<Vec<Mutation>> {
        if from == Some(to) {
            return Ok(Vec::new());
        }
        let mut mutations = Vec::new();
        if let Some(from) = from {
            let Some(less) = self.count(from)?.checked_sub(1) else {
                bail!("the count of state '{from}' is 0, but a papercut leaves that state; {RECOUNT_HINT}");
            };
            mutations.push(self.replace(from, less)?);
        }
        let more = self.count(to)? + 1;
        mutations.push(self.replace(to, more)?);
        Ok(mutations)
    }

    fn replace(&self, state: &str, count: u64) -> Result<Mutation> {
        let Some(held) = &self.held[index(state)?] else {
            bail!("the count record of state '{state}' is missing; {RECOUNT_HINT}");
        };
        Ok(store::mutation(
            STATE_COUNT,
            &Key::hash(state),
            &record(state, count),
            Some(held.revision.as_str()),
        ))
    }

    /// The write of a recount: one mutation for every state, a `create` where
    /// no record is and a `replace` at the read revision where one is. A
    /// replace is sent also when the number does not change, so the write
    /// fails when any count changed after this read.
    pub fn exact(&self, totals: &[u64]) -> Result<Vec<Mutation>> {
        ensure!(
            totals.len() == STATES.len(),
            "a recount needs {} totals, got {}",
            STATES.len(),
            totals.len()
        );
        Ok(STATES
            .iter()
            .zip(&self.held)
            .zip(totals)
            .map(|((state, held), total)| {
                store::mutation(
                    STATE_COUNT,
                    &Key::hash(*state),
                    &record(state, *total),
                    held.as_ref().map(|held| held.revision.as_str()),
                )
            })
            .collect())
    }
}
