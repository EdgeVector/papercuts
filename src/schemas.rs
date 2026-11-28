//! LastDB schemas of the papercuts app (owner: `papercuts`).
//!
//! `lastdb-app.json` is the one owner of the declarations. The registry
//! publishes its `schemas` list, and this file reads the same list at compile
//! time, so the binary and the published interface cannot differ.
//!
//! LastDB is a key lookup store. A scan does not exist. Each question the app
//! asks is a read by key, or a range under one hash.
//!
//! | Question | Read |
//! |---|---|
//! | one papercut | `Defect` by `slug` |
//! | exact dedupe on file | `Defect`, key `by_symptom`, hash = `symptom_hash` |
//! | list, the p0 and p1 gate, recount | `Defect`, key `by_state`, hash = `state`, range = `<severity>#<slug>` |
//! | one component, one state | `Defect`, key `by_component`, hash = `component`, range = `<state>#<slug>` |
//! | members of a repair goal | `Defect`, key `by_goal`, hash = `goal_slug`, range = `slug` |
//! | sightings of one papercut | `Sighting`, hash = `slug`, range = `<seen_at>#<reporter>#<4 hex>` |
//! | census | `StateCount` by `state`, seven reads by key |
//!
//! `Defect` is one schema with four named alternate keys. It has no
//! projection schema. The declaration states the kind and range type of each
//! key (`record_keys`). The app sends the primary key and every alternate
//! address in one write, so a state change moves the record's addresses in
//! the same transaction as its field values.
//!
//! `StateCount` holds one record per state: the number of papercuts in it.
//! It holds no copy of a `Defect` field. Each write that creates a `Defect`
//! or changes its state changes the two counts in the same request (see
//! `counts.rs`). The installer places the
//! schemas. The app does not declare them when it runs.

use std::sync::OnceLock;

use serde_json::Value;

pub const APP_ID: &str = "papercuts";
pub const DEFECT: &str = "Defect";
pub const SIGHTING: &str = "Sighting";
pub const STATE_COUNT: &str = "StateCount";

pub const BY_STATE: &str = "by_state";
pub const BY_SYMPTOM: &str = "by_symptom";
pub const BY_COMPONENT: &str = "by_component";
pub const BY_GOAL: &str = "by_goal";

/// The separator inside a compound range. A slug, severity, state and
/// reporter never contain it.
pub const SEPARATOR: char = '#';

fn manifest() -> &'static Value {
    static MANIFEST: OnceLock<Value> = OnceLock::new();
    MANIFEST.get_or_init(|| {
        let manifest: Value = serde_json::from_str(include_str!("../lastdb-app.json"))
            .expect("lastdb-app.json must parse");
        assert_eq!(
            manifest["app_id"], APP_ID,
            "lastdb-app.json names another app"
        );
        manifest
    })
}

fn declarations() -> &'static [Value] {
    manifest()["schemas"]
        .as_array()
        .expect("lastdb-app.json must list the schemas")
}

/// The complete typed declarations, as `lastdb-app.json` lists them.
pub fn all() -> Vec<Value> {
    declarations().to_vec()
}

/// The address of a schema on the node: `<app_id>/<name>`.
pub fn runtime_name(name: &str) -> String {
    format!("{APP_ID}/{name}")
}

/// The declared fields of one schema, in declaration order.
pub fn fields(name: &str) -> Vec<&'static str> {
    declarations()
        .iter()
        .find(|schema| schema["name"] == name)
        .and_then(|schema| schema["fields"].as_array())
        .map(|fields| fields.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}
