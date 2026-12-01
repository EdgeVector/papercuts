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
//! | exact dedupe on file | `Defect` through `symptom_hash`, hash = the symptom hash |
//! | list, the p0 and p1 gate, recount | `Defect` through `state`, hash = the state, ordered by `severity` |
//! | one component, one state | `Defect` through `component`, hash = the component, ordered by `state` |
//! | members of a repair goal | `Defect` through `goal_slug`, hash = the goal slug |
//! | sightings of one papercut | `Sighting`, hash = `slug`, range = `<seen_at>#<reporter>#<4 hex>` |
//! | census | `StateCount` by `state`, seven reads by key |
//!
//! `Defect` is one schema with four fields marked as alternate keys
//! (`field_keys` in the declaration): `state`, `symptom_hash`, `component`
//! and `goal_slug`. It has no projection schema and no key names: a read
//! names the field in `via`. LastDB computes each record's entries from the
//! record in the transaction of the write, so the app sends the primary key
//! and the fields, and no key value. Under one value the records come in
//! the order of the `order_by` fields, each by its type, then by `slug`
//! (the primary key). A record with an empty `goal_slug` has no entry under
//! that key.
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

/// The fields of `Defect` that the declaration marks as alternate keys. A
/// read through one of them names the field in `via`.
pub const VIA_STATE: &str = "state";
pub const VIA_SYMPTOM: &str = "symptom_hash";
pub const VIA_COMPONENT: &str = "component";
pub const VIA_GOAL: &str = "goal_slug";

/// The separator inside the range of a `Sighting`. A time and a reporter
/// never contain it.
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
