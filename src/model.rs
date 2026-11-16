//! The papercut model: states, the rules of each field, the exact symptom
//! hash, the alternate addresses of a `Defect`, and the similarity check.

use std::collections::BTreeSet;
use std::io::Read as _;

use anyhow::{bail, ensure, Context, Result};
use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::schemas::{BY_COMPONENT, BY_GOAL, BY_STATE, BY_SYMPTOM, SEPARATOR};
use crate::store::{Fields, Key};

pub const STATES: [&str; 7] = [
    "open",
    "partial",
    "fixed",
    "verified",
    "wontfix",
    "retired",
    "duplicate",
];
/// The states `close` accepts. `open` and `partial` are set with `set`.
pub const CLOSED_STATES: [&str; 5] = ["fixed", "verified", "wontfix", "retired", "duplicate"];
pub const SEVERITIES: [&str; 4] = ["p0", "p1", "p2", "p3"];
pub const KINDS: [&str; 2] = ["complaint", "specified-fix"];
pub const SIGHTING_TYPES: [&str; 6] = [
    "first", "sighting", "evidence", "close", "reopen", "imported",
];

pub const MAX_TITLE_BYTES: usize = 300;
pub const MAX_SYMPTOM_BYTES: usize = 2 * 1024;
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
const MAX_SLUG_BYTES: usize = 120;

/// Two papercuts are similar at this share of common words.
const SIMILARITY: f64 = 0.6;

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn one_of(label: &str, value: &str, allowed: &[&str]) -> Result<()> {
    ensure!(
        allowed.contains(&value),
        "{label} must be one of: {} (got '{value}')",
        allowed.join(", ")
    );
    Ok(())
}

/// A slug is part of compound ranges, so its alphabet excludes the separator.
pub fn check_slug(label: &str, slug: &str) -> Result<()> {
    ensure!(
        (3..=MAX_SLUG_BYTES).contains(&slug.len())
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !slug.starts_with('-')
            && !slug.ends_with('-'),
        "{label} must be 3 to {MAX_SLUG_BYTES} characters of a-z, 0-9 and '-' (got '{slug}')"
    );
    Ok(())
}

/// A component is the hash of `by_component`. Keep it a short identifier.
pub fn check_component(component: &str) -> Result<()> {
    ensure!(
        (1..=80).contains(&component.len())
            && component.bytes().all(|b| b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'-' | b'_' | b'.' | b'/')),
        "component must be 1 to 80 characters of a-z, 0-9, '-', '_', '.' and '/' (got '{component}')"
    );
    Ok(())
}

pub fn check_len(label: &str, value: &str, max: usize) -> Result<()> {
    ensure!(
        value.len() <= max,
        "{label} is {} bytes; the maximum is {max}. Put long evidence in more than one `papercut see --type evidence`",
        value.len()
    );
    Ok(())
}

/// Reduce a reporter name to the alphabet of a range part.
pub fn clean_reporter(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(60)
        .collect();
    if clean.trim_matches('-').is_empty() {
        "unknown".to_string()
    } else {
        clean
    }
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

/// Case, punctuation and spacing do not change the identity of a symptom.
pub fn symptom_hash(symptom: &str) -> String {
    let normalized = words(symptom).collect::<Vec<_>>().join(" ");
    format!("{:x}", Sha256::digest(normalized.as_bytes()))
}

fn word_set(title: &str, symptom: &str) -> BTreeSet<String> {
    words(title)
        .chain(words(symptom))
        .filter(|word| word.len() >= 3)
        .collect()
}

/// The share of common words between two papercuts, 0 to 1.
pub fn similarity(title: &str, symptom: &str, other_title: &str, other_symptom: &str) -> f64 {
    let left = word_set(title, symptom);
    let right = word_set(other_title, other_symptom);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let common = left.intersection(&right).count();
    let total = left.len() + right.len() - common;
    common as f64 / total as f64
}

pub fn is_similar(score: f64) -> bool {
    score >= SIMILARITY
}

/// `papercut-<words of the title>-<yyyymmdd>`.
pub fn slug_from_title(title: &str) -> Result<String> {
    let mut stem = String::new();
    for word in words(title) {
        let word: String = word.chars().filter(char::is_ascii_alphanumeric).collect();
        if word.is_empty() {
            continue;
        }
        if stem.len() + word.len() + 1 > 80 {
            break;
        }
        if !stem.is_empty() {
            stem.push('-');
        }
        stem.push_str(&word);
    }
    ensure!(
        !stem.is_empty(),
        "the title has no letters or digits to build a slug from; pass --slug"
    );
    let slug = format!("papercut-{stem}-{}", Utc::now().format("%Y%m%d"));
    check_slug("slug", &slug)?;
    Ok(slug)
}

fn random_hex4() -> Result<String> {
    let mut bytes = [0u8; 2];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .context("read /dev/urandom")?;
    Ok(format!("{:02x}{:02x}", bytes[0], bytes[1]))
}

/// The primary key of a new sighting: hash = slug, range =
/// `<seen_at>#<reporter>#<4 hex>`.
pub fn sighting_key(slug: &str, seen_at: &str, reporter: &str) -> Result<Key> {
    Ok(Key::hash_range(
        slug,
        format!(
            "{seen_at}{SEPARATOR}{reporter}{SEPARATOR}{}",
            random_hex4()?
        ),
    ))
}

/// Every alternate address of one `Defect`. The app sends them with the
/// record in one native write, so a change of state, severity, component or
/// goal moves the addresses in the same transaction.
pub fn defect_alternates(defect: &Fields) -> Result<Value> {
    let get = |field: &str| defect.get(field).map_or("", String::as_str);
    let (slug, state, severity, component) =
        (get("slug"), get("state"), get("severity"), get("component"));
    check_slug("slug", slug)?;
    one_of("state", state, &STATES)?;
    one_of("severity", severity, &SEVERITIES)?;
    check_component(component)?;
    let symptom = get("symptom_hash");
    if symptom.len() != 64 {
        bail!("the papercut has no symptom hash");
    }
    let goal = get("goal_slug");
    let by_goal = if goal.is_empty() {
        Value::Null
    } else {
        check_slug("goal", goal)?;
        Key::hash_range(goal, slug).wire()
    };
    Ok(json!({
        BY_STATE: Key::hash_range(state, format!("{severity}{SEPARATOR}{slug}")).wire(),
        BY_SYMPTOM: Key::hash(symptom).wire(),
        BY_COMPONENT: Key::hash_range(component, format!("{state}{SEPARATOR}{slug}")).wire(),
        BY_GOAL: by_goal,
    }))
}

/// What a sighting does to a papercut in each state (design section 4.4).
pub struct SightingEffect {
    /// The state after the sighting.
    pub state: &'static str,
    /// The type of the Sighting record.
    pub sighting_type: &'static str,
    /// The sighting arrived while the papercut was in state `fixed`.
    pub after_fix: bool,
    /// The word the command prints first.
    pub result: &'static str,
}

pub fn sighting_effect(state: &str) -> Result<SightingEffect> {
    let effect = |state, sighting_type, after_fix, result| SightingEffect {
        state,
        sighting_type,
        after_fix,
        result,
    };
    Ok(match state {
        "open" => effect("open", "sighting", false, "known"),
        "partial" => effect("partial", "sighting", false, "known"),
        "fixed" => effect("fixed", "sighting", true, "known"),
        // A sighting after a verified fix is a real regression.
        "verified" => effect("open", "reopen", false, "regression"),
        // Tom decided. A sighting never reopens it.
        "wontfix" => effect("wontfix", "sighting", false, "known"),
        // A bookkeeping close. A sighting reopens it.
        "retired" => effect("open", "reopen", false, "reopened"),
        // Reached only when the duplicate chain has no end.
        "duplicate" => effect("duplicate", "sighting", false, "known"),
        other => bail!("unknown state '{other}'"),
    })
}
