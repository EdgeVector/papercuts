//! `papercut`: record friction as a small `Defect` plus an append-only
//! `Sighting` list in LastDB.
//!
//! `papercut file` never asks the caller to decide whether a papercut is new.
//! It answers `new`, `known`, `regression` or `reopened`, and records the
//! sighting in the same call.

mod counts;
mod lastdb;
mod model;
mod schemas;
mod store;

use std::io::Read as _;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::counts::Counts;
use crate::schemas::{
    DEFECT, SIGHTING, STATE_COUNT, VIA_COMPONENT, VIA_GOAL, VIA_STATE, VIA_SYMPTOM,
};
use crate::store::{Fields, Filter, Key, Mutation, Read, Row, Rows, Store, WriteOutcome};

/// A write that loses a race reads again this many times. Every new papercut
/// and every state change also changes the count records, so concurrent
/// commands meet there; a short random pause spreads the retries.
const WRITE_ATTEMPTS: usize = 8;
/// The similarity check reads at most this many papercuts per state.
const SIMILAR_CAP: usize = 200;
/// A `list` that filters or sorts on the client reads the whole key, to at
/// most this many papercuts per read.
const FULL_READ_CAP: usize = 50_000;
/// Exit status when `file` finds similar papercuts and writes nothing.
const EXIT_SIMILAR: u8 = 3;

#[derive(Parser)]
#[command(
    name = "papercut",
    version,
    about = "Papercuts over LastDB: a small Defect record plus an append-only Sighting list"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Report a papercut. Answers new, known, regression or reopened.
    File(FileArgs),
    /// Record a sighting or evidence on a known papercut.
    See(SeeArgs),
    /// Close a papercut: fixed, verified, wontfix, retired or duplicate.
    Close(CloseArgs),
    /// Change fields of a papercut, or set its state to open or partial.
    Set(SetArgs),
    /// List papercuts by state, component or goal. Never prints a symptom.
    List(ListArgs),
    /// Count papercuts in each state. Seven reads by key of the count records.
    Census(JsonFlag),
    /// Write the exact count of each state from the papercut keys. Run it when
    /// a count record is missing or a count is in doubt. It is safe to repeat.
    Recount(JsonFlag),
    /// List the sightings of one papercut, oldest first.
    Sightings(SightingsArgs),
    /// Print the count for a state and severities. Exits non-zero when the read fails.
    Count(CountArgs),
    /// Print one papercut.
    Show(ShowArgs),
    /// Print the schema declarations as JSON. Reads no node.
    Schemas,
    /// Check that the node serves the papercuts schemas.
    Ping,
}

#[derive(Args)]
struct JsonFlag {
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct FileArgs {
    /// One line: what is wrong.
    #[arg(long)]
    title: String,
    /// The observed symptom, at most 2 KiB. Its normalized text is the dedupe key.
    #[arg(long)]
    symptom: String,
    /// The tool, app or area.
    #[arg(long)]
    component: String,
    /// The owner/name repository.
    #[arg(long, default_value = "")]
    repo: String,
    #[arg(long, default_value = "p2")]
    severity: String,
    #[arg(long, default_value = "complaint")]
    kind: String,
    /// The slug of a new papercut. The default comes from the title and the date.
    #[arg(long)]
    slug: Option<String>,
    /// Detail for this sighting, at most 8 KiB: exact output, repro, suggested fix. `-` reads stdin.
    #[arg(long, default_value = "")]
    text: String,
    /// A URL, run id or slug for this sighting.
    #[arg(long = "ref", default_value = "")]
    reference: String,
    /// Who reports. The default is PAPERCUT_REPORTER, then USER.
    #[arg(long)]
    reporter: Option<String>,
    /// Comma-separated tags.
    #[arg(long, default_value = "")]
    tags: String,
    /// Create a new papercut although similar ones exist.
    #[arg(long)]
    new: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct SeeArgs {
    slug: String,
    /// Detail for this sighting, at most 8 KiB. `-` reads stdin.
    #[arg(long, default_value = "")]
    text: String,
    #[arg(long = "ref", default_value = "")]
    reference: String,
    #[arg(long)]
    reporter: Option<String>,
    /// sighting, evidence or imported.
    #[arg(long = "type", default_value = "sighting")]
    sighting_type: String,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct CloseArgs {
    slug: String,
    /// fixed, verified, wontfix, retired or duplicate.
    #[arg(long)]
    state: String,
    /// What you checked. `-` reads stdin.
    #[arg(long)]
    evidence: String,
    /// The slug of the decision record. Required for wontfix.
    #[arg(long)]
    decision_ref: Option<String>,
    /// The change that fixed it, for example "EdgeVector/repo #12".
    #[arg(long)]
    fixed_by: Option<String>,
    /// The live check you ran. Required for verified.
    #[arg(long)]
    verified_by: Option<String>,
    /// The slug of the papercut this one repeats. Required for duplicate.
    #[arg(long)]
    duplicate_of: Option<String>,
    #[arg(long = "ref", default_value = "")]
    reference: String,
    #[arg(long)]
    reporter: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct SetArgs {
    slug: String,
    #[arg(long)]
    severity: Option<String>,
    #[arg(long)]
    component: Option<String>,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    repo: Option<String>,
    #[arg(long)]
    kind: Option<String>,
    #[arg(long)]
    tags: Option<String>,
    /// The repair goal this papercut is a member of. An empty value clears it.
    #[arg(long)]
    goal: Option<String>,
    /// open or partial. Use `papercut close` for the other states.
    #[arg(long)]
    state: Option<String>,
    /// Why. Recorded as a Sighting with the change.
    #[arg(long, default_value = "")]
    note: String,
    #[arg(long = "ref", default_value = "")]
    reference: String,
    #[arg(long)]
    reporter: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum ListSort {
    /// Newest sighting first.
    LastSeen,
    /// Most sightings first.
    SeenCount,
}

#[derive(Args)]
struct ListArgs {
    /// The default is open. With --goal the default is every state.
    #[arg(long)]
    state: Option<String>,
    /// Comma-separated severities, for example p0,p1.
    #[arg(long)]
    severity: Option<String>,
    #[arg(long)]
    component: Option<String>,
    #[arg(long)]
    goal: Option<String>,
    /// Only fixed papercuts that were seen again after the fix.
    #[arg(long, conflicts_with = "state")]
    after_fix: bool,
    /// Only papercuts of this owner/name repository.
    #[arg(long)]
    repo: Option<String>,
    /// Only papercuts last seen before this UTC date, YYYY-MM-DD.
    #[arg(long)]
    seen_before: Option<chrono::NaiveDate>,
    /// The default order is severity, then slug.
    #[arg(long)]
    sort: Option<ListSort>,
    #[arg(long, default_value_t = 100)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct SightingsArgs {
    slug: String,
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Print the whole text of each sighting.
    #[arg(long)]
    full: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct CountArgs {
    /// Comma-separated states.
    #[arg(long, default_value = "open")]
    state: String,
    /// Comma-separated severities, for example p0,p1. The default is every severity.
    #[arg(long)]
    severity: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct ShowArgs {
    slug: String,
    #[arg(long)]
    json: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let text = format!("{error:#}");
            eprintln!("papercut: error: {text}");
            if text.contains("no schema is named") || text.contains("App schema not loaded") {
                eprintln!(
                    "papercut: the app schemas are not on this node. Install the app from lastdb-app.json so LastDB places its schemas."
                );
            }
            ExitCode::from(1)
        }
    }
}

fn run(command: Command) -> Result<u8> {
    if let Command::Schemas = command {
        println!("{}", serde_json::to_string_pretty(&schemas::all())?);
        return Ok(0);
    }
    let store = Store::new(lastdb::connect()?);
    match command {
        Command::File(args) => file(&store, args),
        Command::See(args) => see(&store, args),
        Command::Close(args) => close(&store, args),
        Command::Set(args) => set(&store, args),
        Command::List(args) => list(&store, args),
        Command::Census(args) => census(&store, args.json),
        Command::Recount(args) => recount(&store, args.json),
        Command::Sightings(args) => sightings(&store, args),
        Command::Count(args) => count(&store, args),
        Command::Show(args) => show(&store, args),
        Command::Ping => {
            // One request proves the socket, the app id when the launcher set
            // one, and the schemas. The Defect key is not a papercut slug; an
            // empty result is a healthy node.
            store.read_all(
                &[
                    Read::key(DEFECT, "_papercut_ping"),
                    Read::key(STATE_COUNT, "open"),
                ],
                1,
            )?;
            println!("ok {}", store.client().socket().display());
            Ok(0)
        }
        Command::Schemas => Ok(0),
    }
}

/* ------------------------------------------------------------------ *
 * Shared steps
 * ------------------------------------------------------------------ */

fn reporter(flag: Option<&str>) -> String {
    let raw = flag
        .map(str::to_string)
        .or_else(|| std::env::var("PAPERCUT_REPORTER").ok())
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_default();
    model::clean_reporter(&raw)
}

/// `-` reads the text from stdin.
fn text_arg(label: &str, value: &str) -> Result<String> {
    let text = if value == "-" {
        let mut buffer = String::new();
        std::io::stdin()
            .read_to_string(&mut buffer)
            .with_context(|| format!("read {label} from stdin"))?;
        buffer
    } else {
        value.to_string()
    };
    let text = text.trim().to_string();
    model::check_len(label, &text, model::MAX_TEXT_BYTES)?;
    Ok(text)
}

fn csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

fn defect_by_slug(store: &Store, slug: &str) -> Result<Option<Row>> {
    let mut rows = store.read_all(&[Read::key(DEFECT, slug)], 1)?;
    Ok(rows.remove(0).rows.into_iter().next())
}

fn require_defect(store: &Store, slug: &str) -> Result<Row> {
    defect_by_slug(store, slug)?.with_context(|| format!("no papercut '{slug}'"))
}

/// Run `reads` and the seven count reads in one request. A command that may
/// write reads the counts with its papercut, so the write can change them at
/// the revisions it read.
fn read_with_counts(store: &Store, reads: Vec<Read>, cap: usize) -> Result<(Vec<Rows>, Counts)> {
    let asked = reads.len();
    let mut all = reads;
    all.extend(counts::reads());
    let mut found = store.read_all(&all, cap)?;
    let counted = found.split_off(asked);
    Ok((found, Counts::from_rows(counted)?))
}

/// Before each attempt after the first: a short pause with a random part, so
/// two commands that lost the same race do not meet again at once.
fn pause_before_retry(attempt: usize) {
    if attempt == 0 {
        return;
    }
    let spread = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| u64::from(since.subsec_nanos()) % 40);
    let base = 10 * attempt.min(8) as u64;
    std::thread::sleep(Duration::from_millis(base + spread));
}

fn defect_mutation(fields: &Fields, revision: Option<&str>) -> Result<Mutation> {
    model::check_defect_keys(fields)?;
    let slug = fields.get("slug").map_or("", String::as_str);
    Ok(store::mutation(DEFECT, &Key::hash(slug), fields, revision))
}

struct NewSighting<'a> {
    slug: &'a str,
    seen_at: &'a str,
    reporter: &'a str,
    sighting_type: &'a str,
    after_fix: bool,
    text: &'a str,
    reference: &'a str,
}

fn sighting_mutation(sighting: &NewSighting) -> Result<Mutation> {
    let key = model::sighting_key(sighting.slug, sighting.seen_at, sighting.reporter)?;
    let mut fields = Fields::new();
    let mut put = |field: &str, value: &str| {
        fields.insert(field.to_string(), value.to_string());
    };
    put("slug", sighting.slug);
    put("sighting_id", key.range.as_deref().unwrap_or_default());
    put("seen_at", sighting.seen_at);
    put("reporter", sighting.reporter);
    put("type", sighting.sighting_type);
    put("after_fix", if sighting.after_fix { "true" } else { "" });
    put("text", sighting.text);
    put("ref", sighting.reference);
    Ok(store::mutation(SIGHTING, &key, &fields, None))
}

/// The outcome of one sighting on a known papercut.
struct Sighted {
    result: &'static str,
    slug: String,
    state: String,
    previous_state: String,
    after_fix: bool,
    decision_ref: String,
    seen_count: u64,
    /// The slug the caller named when a duplicate chain led elsewhere.
    via: Option<String>,
    /// The component and title of the papercut that took the sighting.
    component: String,
    title: String,
}

impl Sighted {
    fn line(&self) -> String {
        let mut line = format!("{}: {} state={}", self.result, self.slug, self.state);
        if self.after_fix {
            line.push_str(" after_fix=true");
        }
        if self.state == "wontfix" {
            line.push_str(&format!(" accepted by {}, no action", self.decision_ref));
        }
        if self.state != self.previous_state {
            line.push_str(&format!(" (was {})", self.previous_state));
        }
        line.push_str(&format!(" seen_count={}", self.seen_count));
        if let Some(via) = &self.via {
            line.push_str(&format!(" via={via}"));
        }
        line
    }

    fn json(&self) -> Value {
        json!({
            "result": self.result,
            "slug": self.slug,
            "state": self.state,
            "previous_state": self.previous_state,
            "after_fix": self.after_fix,
            "decision_ref": self.decision_ref,
            "seen_count": self.seen_count,
            "via": self.via,
            "component": self.component,
            "title": self.title,
        })
    }
}

struct SightInput<'a> {
    reporter: &'a str,
    /// The type of an ordinary sighting. A reopen always records `reopen`.
    sighting_type: &'a str,
    text: &'a str,
    reference: &'a str,
}

/// Record one sighting on a known papercut and apply the state rule of the
/// design (section 4.4). One write holds the Sighting, the Defect, and the
/// counts when the state changes. `None` means
/// the write lost a race.
fn sight(
    store: &Store,
    start: Row,
    counts: &Counts,
    input: &SightInput,
) -> Result<Option<Sighted>> {
    let named = start.get("slug").to_string();
    let mut row = start;
    // A sighting of a duplicate belongs to the papercut it repeats.
    for _ in 0..4 {
        if row.get("state") != "duplicate" || row.get("duplicate_of").is_empty() {
            break;
        }
        match defect_by_slug(store, row.get("duplicate_of"))? {
            Some(target) => row = target,
            None => break,
        }
    }
    let previous_state = row.get("state").to_string();
    let effect = model::sighting_effect(&previous_state)?;
    // A read through an alternate key returns the primary key. The write
    // below addresses the record by it.
    let slug = row.key.hash.clone();
    ensure!(
        row.get("slug") == slug,
        "the record at key '{slug}' holds the slug '{}'",
        row.get("slug")
    );
    let seen_at = model::now();
    let seen_count = row.get("seen_count").parse::<u64>().unwrap_or(0) + 1;

    let mut fields = row.fields.clone();
    let mut put = |field: &str, value: &str| {
        fields.insert(field.to_string(), value.to_string());
    };
    put("state", effect.state);
    put("seen_count", &seen_count.to_string());
    put("last_seen_at", &seen_at);
    put("updated_at", &seen_at);
    if effect.after_fix {
        put("after_fix_at", &seen_at);
    } else if effect.sighting_type == "reopen" {
        put("after_fix_at", "");
    }

    let sighting_type = if effect.sighting_type == "reopen" {
        "reopen"
    } else {
        input.sighting_type
    };
    let mut mutations = vec![
        defect_mutation(&fields, Some(row.revision.as_str()))?,
        sighting_mutation(&NewSighting {
            slug: &slug,
            seen_at: &seen_at,
            reporter: input.reporter,
            sighting_type,
            after_fix: effect.after_fix,
            text: input.text,
            reference: input.reference,
        })?,
    ];
    mutations.extend(counts.moved(Some(&previous_state), effect.state)?);
    match store.write(mutations)? {
        WriteOutcome::Conflict(_) => Ok(None),
        WriteOutcome::Done => Ok(Some(Sighted {
            result: effect.result,
            state: effect.state.to_string(),
            previous_state,
            after_fix: effect.after_fix,
            decision_ref: row.get("decision_ref").to_string(),
            seen_count,
            via: (named != slug).then_some(named),
            component: row.get("component").to_string(),
            title: row.get("title").to_string(),
            slug,
        })),
    }
}

fn print_sighted(sighted: &Sighted, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string(&sighted.json())?);
    } else {
        println!("{}", sighted.line());
        // One line each, so a title cannot start a line of its own.
        let title: Vec<&str> = sighted.title.split_whitespace().collect();
        println!(
            "  matched: component={} title={}",
            sighted.component,
            title.join(" ")
        );
        // A line of its own, after the line that callers already read.
        if sighted.after_fix {
            println!(
                "after-fix: {} state={} the recorded fix did not hold",
                sighted.slug, sighted.state
            );
        }
    }
    Ok(())
}

/* ------------------------------------------------------------------ *
 * file
 * ------------------------------------------------------------------ */

struct Candidate {
    score: f64,
    row: Row,
}

/// Papercuts of the same component that share most of their words with the
/// new report. Four keyed reads in one batch; no scan.
fn similar(store: &Store, args: &FileArgs) -> Result<Vec<Candidate>> {
    let reads: Vec<Read> = ["open", "partial", "fixed", "wontfix"]
        .iter()
        .map(|state| {
            Read::by(
                DEFECT,
                VIA_COMPONENT,
                Filter::FirstPart(args.component.clone(), (*state).to_string()),
            )
        })
        .collect();
    let mut candidates: Vec<Candidate> = store
        .read_all(&reads, SIMILAR_CAP)?
        .into_iter()
        .flat_map(|rows| rows.rows)
        .map(|row| Candidate {
            score: model::similarity(
                &args.title,
                &args.symptom,
                row.get("title"),
                row.get("symptom"),
            ),
            row,
        })
        .filter(|candidate| model::is_similar(candidate.score))
        .collect();
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    candidates.truncate(5);
    Ok(candidates)
}

fn file(store: &Store, args: FileArgs) -> Result<u8> {
    let title = args.title.trim();
    let symptom = args.symptom.trim();
    ensure!(!title.is_empty(), "--title is empty");
    ensure!(!symptom.is_empty(), "--symptom is empty");
    model::check_len("--title", title, model::MAX_TITLE_BYTES)?;
    model::check_len("--symptom", symptom, model::MAX_SYMPTOM_BYTES)?;
    model::check_component(&args.component)?;
    model::one_of("--severity", &args.severity, &model::SEVERITIES)?;
    model::one_of("--kind", &args.kind, &model::KINDS)?;
    if let Some(slug) = &args.slug {
        model::check_slug("--slug", slug)?;
    }
    let text = text_arg("--text", &args.text)?;
    let who = reporter(args.reporter.as_deref());
    let hash = model::symptom_hash(symptom);

    for attempt in 0..WRITE_ATTEMPTS {
        pause_before_retry(attempt);
        // Exact dedupe: one read by the symptom key, with the counts.
        let (mut found, counts) = read_with_counts(
            store,
            vec![Read::by(DEFECT, VIA_SYMPTOM, Filter::Hash(hash.clone()))],
            2,
        )?;
        let known = found.remove(0).rows.into_iter().next();
        if let Some(row) = known {
            let input = SightInput {
                reporter: &who,
                sighting_type: "sighting",
                text: &text,
                reference: &args.reference,
            };
            match sight(store, row, &counts, &input)? {
                Some(sighted) => {
                    print_sighted(&sighted, args.json)?;
                    if sighted.component != args.component {
                        eprintln!(
                            "papercut: warning: this symptom matched {} in component '{}', not '{}'. If it is a different problem, file it with a symptom that names it.",
                            sighted.slug, sighted.component, args.component
                        );
                    }
                    return Ok(0);
                }
                None => continue,
            }
        }

        if !args.new {
            let candidates = similar(store, &args)?;
            if !candidates.is_empty() {
                print_similar(&candidates, args.json)?;
                return Ok(EXIT_SIMILAR);
            }
        }

        let slug = match &args.slug {
            Some(slug) => slug.clone(),
            None => model::slug_from_title(title)?,
        };
        let seen_at = model::now();
        let mut fields = Fields::new();
        let mut put = |field: &str, value: &str| {
            fields.insert(field.to_string(), value.to_string());
        };
        put("slug", &slug);
        put("title", title);
        put("symptom", symptom);
        put("component", &args.component);
        put("repo", args.repo.trim());
        put("severity", &args.severity);
        put("kind", &args.kind);
        put("state", "open");
        put("symptom_hash", &hash);
        put("tags", &csv(&args.tags).join(","));
        put("seen_count", "1");
        put("first_seen_at", &seen_at);
        put("last_seen_at", &seen_at);
        put("created_at", &seen_at);
        put("updated_at", &seen_at);
        let mut mutations = vec![
            defect_mutation(&fields, None)?,
            sighting_mutation(&NewSighting {
                slug: &slug,
                seen_at: &seen_at,
                reporter: &who,
                sighting_type: "first",
                after_fix: false,
                text: &text,
                reference: &args.reference,
            })?,
        ];
        if counts.all_missing()
            && store
                .primary_keys_are_empty(&[DEFECT, SIGHTING, STATE_COUNT])
                .with_context(|| {
                    format!(
                        "cannot prove a fresh empty papercuts store; {}",
                        counts::RECOUNT_HINT
                    )
                })?
        {
            // The two records above plus these seven absent-conditioned
            // creates are one atomic first-file write.
            mutations.extend(counts.initial()?);
        } else {
            mutations.extend(counts.moved(None, "open")?);
        }
        match store.write(mutations)? {
            WriteOutcome::Done => {
                if args.json {
                    println!(
                        "{}",
                        json!({"result": "new", "slug": slug, "state": "open",
                               "severity": args.severity, "seen_count": 1})
                    );
                } else {
                    println!("new: {slug} state=open severity={}", args.severity);
                }
                return Ok(0);
            }
            WriteOutcome::Conflict(detail) => {
                // Either another caller filed the same symptom first, or the
                // slug belongs to a different papercut.
                if let Some(existing) = defect_by_slug(store, &slug)? {
                    ensure!(
                        existing.get("symptom_hash") == hash,
                        "the slug '{slug}' belongs to a papercut with another symptom; pass a different --slug"
                    );
                } else {
                    eprintln!("papercut: the write lost a race ({detail}); reading again");
                }
            }
        }
    }
    bail!("the papercut changed during each of {WRITE_ATTEMPTS} attempts; run the command again")
}

fn print_similar(candidates: &[Candidate], as_json: bool) -> Result<()> {
    if as_json {
        let rows: Vec<Value> = candidates
            .iter()
            .map(|candidate| {
                json!({
                    "slug": candidate.row.get("slug"),
                    "state": candidate.row.get("state"),
                    "severity": candidate.row.get("severity"),
                    "title": candidate.row.get("title"),
                    "score": (candidate.score * 100.0).round() / 100.0,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string(&json!({"result": "similar", "candidates": rows}))?
        );
        return Ok(());
    }
    println!(
        "similar: {} papercut(s) in this component look like this report. Nothing was written.",
        candidates.len()
    );
    for candidate in candidates {
        println!(
            "  {} state={} severity={} score={:.2} {}",
            candidate.row.get("slug"),
            candidate.row.get("state"),
            candidate.row.get("severity"),
            candidate.score,
            candidate.row.get("title")
        );
    }
    println!("Same problem:      papercut see <slug> --text \"...\"");
    println!("Different problem: repeat the command with --new");
    Ok(())
}

/* ------------------------------------------------------------------ *
 * see, close, set
 * ------------------------------------------------------------------ */

fn see(store: &Store, args: SeeArgs) -> Result<u8> {
    model::check_slug("slug", &args.slug)?;
    model::one_of(
        "--type",
        &args.sighting_type,
        &["sighting", "evidence", "imported"],
    )?;
    debug_assert!(model::SIGHTING_TYPES.contains(&args.sighting_type.as_str()));
    let text = text_arg("--text", &args.text)?;
    let who = reporter(args.reporter.as_deref());
    let input = SightInput {
        reporter: &who,
        sighting_type: &args.sighting_type,
        text: &text,
        reference: &args.reference,
    };
    for attempt in 0..WRITE_ATTEMPTS {
        pause_before_retry(attempt);
        let (mut found, counts) =
            read_with_counts(store, vec![Read::key(DEFECT, args.slug.clone())], 1)?;
        let row = found
            .remove(0)
            .rows
            .into_iter()
            .next()
            .with_context(|| format!("no papercut '{}'", args.slug))?;
        if let Some(sighted) = sight(store, row, &counts, &input)? {
            print_sighted(&sighted, args.json)?;
            return Ok(0);
        }
    }
    bail!("the papercut changed during each of {WRITE_ATTEMPTS} attempts; run the command again")
}

fn close(store: &Store, args: CloseArgs) -> Result<u8> {
    model::check_slug("slug", &args.slug)?;
    model::one_of("--state", &args.state, &model::CLOSED_STATES)?;
    let evidence = text_arg("--evidence", &args.evidence)?;
    ensure!(
        !evidence.is_empty(),
        "--evidence is empty: say what you checked"
    );
    let given = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    let decision_ref = given(&args.decision_ref);
    let fixed_by = given(&args.fixed_by);
    let verified_by = given(&args.verified_by);
    let duplicate_of = given(&args.duplicate_of);
    match args.state.as_str() {
        "wontfix" => {
            // wontfix records an accepted decision; a new sighting never reopens it.
            let slug = decision_ref.as_deref().context(
                "wontfix needs --decision-ref <slug of the decision record>. For a bookkeeping close use --state retired",
            )?;
            model::check_slug("--decision-ref", slug)?;
        }
        "verified" => ensure!(
            verified_by.is_some(),
            "verified needs --verified-by <the live check you ran>"
        ),
        "duplicate" => {
            let target = duplicate_of
                .as_deref()
                .context("duplicate needs --duplicate-of <slug>")?;
            model::check_slug("--duplicate-of", target)?;
            ensure!(target != args.slug, "a papercut cannot repeat itself");
        }
        _ => {}
    }
    let who = reporter(args.reporter.as_deref());

    for attempt in 0..WRITE_ATTEMPTS {
        pause_before_retry(attempt);
        // The papercut, the duplicate target and the counts share one read.
        let mut reads = vec![Read::key(DEFECT, args.slug.clone())];
        if let Some(target) = &duplicate_of {
            reads.push(Read::key(DEFECT, target.clone()));
        }
        let (mut found, counts) = read_with_counts(store, reads, 1)?;
        if let Some(target) = &duplicate_of {
            let row = found
                .pop()
                .and_then(|rows| rows.rows.into_iter().next())
                .with_context(|| format!("no papercut '{target}' to be a duplicate of"))?;
            ensure!(
                row.get("duplicate_of") != args.slug,
                "'{target}' is already a duplicate of '{}'",
                args.slug
            );
        }
        let row = found
            .remove(0)
            .rows
            .into_iter()
            .next()
            .with_context(|| format!("no papercut '{}'", args.slug))?;
        let previous_state = row.get("state").to_string();
        let seen_at = model::now();

        let mut fields = row.fields.clone();
        let mut put = |field: &str, value: &str| {
            fields.insert(field.to_string(), value.to_string());
        };
        put("state", &args.state);
        put("updated_at", &seen_at);
        put("decision_ref", decision_ref.as_deref().unwrap_or(""));
        put("duplicate_of", duplicate_of.as_deref().unwrap_or(""));
        if let Some(value) = &fixed_by {
            put("fixed_by", value);
        }
        if let Some(value) = &verified_by {
            put("verified_by", value);
        }
        // Each close starts over: a sighting after an earlier fix does not
        // count against this one.
        put("after_fix_at", "");

        let mut mutations = vec![
            defect_mutation(&fields, Some(row.revision.as_str()))?,
            sighting_mutation(&NewSighting {
                slug: &args.slug,
                seen_at: &seen_at,
                reporter: &who,
                sighting_type: "close",
                after_fix: false,
                text: &format!("state {previous_state} -> {}\n{evidence}", args.state),
                reference: &args.reference,
            })?,
        ];
        mutations.extend(counts.moved(Some(&previous_state), &args.state)?);
        if let WriteOutcome::Done = store.write(mutations)? {
            if args.json {
                println!(
                    "{}",
                    json!({"result": "closed", "slug": args.slug, "state": args.state,
                           "previous_state": previous_state})
                );
            } else {
                println!(
                    "closed: {} state={} (was {previous_state})",
                    args.slug, args.state
                );
            }
            return Ok(0);
        }
    }
    bail!("the papercut changed during each of {WRITE_ATTEMPTS} attempts; run the command again")
}

fn set(store: &Store, args: SetArgs) -> Result<u8> {
    model::check_slug("slug", &args.slug)?;
    if let Some(state) = &args.state {
        ensure!(
            matches!(state.as_str(), "open" | "partial"),
            "`set --state` takes open or partial; use `papercut close` for {state}"
        );
    }
    if let Some(severity) = &args.severity {
        model::one_of("--severity", severity, &model::SEVERITIES)?;
    }
    if let Some(kind) = &args.kind {
        model::one_of("--kind", kind, &model::KINDS)?;
    }
    if let Some(component) = &args.component {
        model::check_component(component)?;
    }
    if let Some(goal) = args.goal.as_deref().filter(|goal| !goal.is_empty()) {
        model::check_slug("--goal", goal)?;
    }
    if let Some(title) = &args.title {
        ensure!(!title.trim().is_empty(), "--title is empty");
        model::check_len("--title", title.trim(), model::MAX_TITLE_BYTES)?;
    }
    let note = text_arg("--note", &args.note)?;
    let who = reporter(args.reporter.as_deref());
    let tags = args.tags.as_deref().map(|tags| csv(tags).join(","));
    let wanted: [(&str, Option<String>); 8] = [
        ("state", args.state.clone()),
        ("severity", args.severity.clone()),
        ("component", args.component.clone()),
        ("title", args.title.as_deref().map(|t| t.trim().to_string())),
        ("repo", args.repo.as_deref().map(|r| r.trim().to_string())),
        ("kind", args.kind.clone()),
        ("tags", tags),
        ("goal_slug", args.goal.clone()),
    ];

    for attempt in 0..WRITE_ATTEMPTS {
        pause_before_retry(attempt);
        let (mut found, counts) =
            read_with_counts(store, vec![Read::key(DEFECT, args.slug.clone())], 1)?;
        let row = found
            .remove(0)
            .rows
            .into_iter()
            .next()
            .with_context(|| format!("no papercut '{}'", args.slug))?;
        let previous_state = row.get("state").to_string();
        let mut fields = row.fields.clone();
        let mut changes = Vec::new();
        for (field, value) in &wanted {
            let Some(value) = value else { continue };
            let before = row.get(field);
            if before != value {
                changes.push(format!("{field} '{before}' -> '{value}'"));
                fields.insert((*field).to_string(), value.clone());
            }
        }
        if changes.is_empty() && note.is_empty() {
            if args.json {
                println!("{}", json!({"result": "unchanged", "slug": args.slug}));
            } else {
                println!("unchanged: {}", args.slug);
            }
            return Ok(0);
        }
        let seen_at = model::now();
        fields.insert("updated_at".to_string(), seen_at.clone());
        let state = fields.get("state").cloned().unwrap_or_default();
        let reopened =
            state != previous_state && model::CLOSED_STATES.contains(&previous_state.as_str());
        if reopened {
            // A reopened papercut is no longer accepted, repeated or fixed.
            for field in ["decision_ref", "duplicate_of", "after_fix_at"] {
                fields.insert(field.to_string(), String::new());
            }
        }
        let mut text = changes.join("; ");
        if !note.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&note);
        }
        let mut mutations = vec![
            defect_mutation(&fields, Some(row.revision.as_str()))?,
            sighting_mutation(&NewSighting {
                slug: &args.slug,
                seen_at: &seen_at,
                reporter: &who,
                sighting_type: if reopened { "reopen" } else { "evidence" },
                after_fix: false,
                text: &text,
                reference: &args.reference,
            })?,
        ];
        mutations.extend(counts.moved(Some(&previous_state), &state)?);
        if let WriteOutcome::Done = store.write(mutations)? {
            if args.json {
                println!(
                    "{}",
                    json!({"result": "updated", "slug": args.slug, "state": state,
                           "changes": changes})
                );
            } else {
                println!(
                    "updated: {} state={state} {}",
                    args.slug,
                    changes.join("; ")
                );
            }
            return Ok(0);
        }
    }
    bail!("the papercut changed during each of {WRITE_ATTEMPTS} attempts; run the command again")
}

/* ------------------------------------------------------------------ *
 * list, census, count, sightings, show
 * ------------------------------------------------------------------ */

fn checked_csv(label: &str, value: &str, allowed: &[&str]) -> Result<Vec<String>> {
    let values = csv(value);
    ensure!(!values.is_empty(), "{label} is empty");
    for value in &values {
        model::one_of(label, value, allowed)?;
    }
    Ok(values)
}

fn list(store: &Store, args: ListArgs) -> Result<u8> {
    ensure!(args.limit > 0, "--limit must be at least 1");
    if let Some(state) = &args.state {
        model::one_of("--state", state, &model::STATES)?;
    }
    let severities = match &args.severity {
        Some(value) => checked_csv("--severity", value, &model::SEVERITIES)?,
        None => Vec::new(),
    };
    let wanted_state = if args.after_fix {
        Some("fixed")
    } else {
        args.state.as_deref()
    };
    let reads: Vec<Read> = if let Some(goal) = &args.goal {
        model::check_slug("--goal", goal)?;
        vec![Read::by(DEFECT, VIA_GOAL, Filter::Hash(goal.clone()))]
    } else if let Some(component) = &args.component {
        model::check_component(component)?;
        let state = wanted_state.unwrap_or("open");
        vec![Read::by(
            DEFECT,
            VIA_COMPONENT,
            Filter::FirstPart(component.clone(), state.to_string()),
        )]
    } else {
        let state = wanted_state.unwrap_or("open");
        if severities.is_empty() {
            vec![Read::by(DEFECT, VIA_STATE, Filter::Hash(state.to_string()))]
        } else {
            severities
                .iter()
                .map(|severity| {
                    Read::by(
                        DEFECT,
                        VIA_STATE,
                        Filter::FirstPart(state.to_string(), severity.clone()),
                    )
                })
                .collect()
        }
    };
    // A client-side filter must see the whole key, not its first `--limit`.
    let repo = args.repo.as_deref().map(str::trim);
    let seen_before = args.seen_before.map(|date| date.to_string());
    let whole_key =
        args.after_fix || repo.is_some() || seen_before.is_some() || args.sort.is_some();
    let cap = if whole_key { FULL_READ_CAP } else { args.limit };
    let found = store.read_all(&reads, cap)?;
    let mut truncated = found.iter().any(|rows| rows.truncated);
    let mut rows: Vec<Row> = found
        .into_iter()
        .flat_map(|rows| rows.rows)
        .filter(|row| {
            // The goal and component keys do not order by every filter.
            let state_ok =
                args.goal.is_none() || wanted_state.is_none_or(|state| row.get("state") == state);
            let severity_ok =
                severities.is_empty() || severities.iter().any(|s| s == row.get("severity"));
            let after_fix_ok = !args.after_fix || !row.get("after_fix_at").is_empty();
            let repo_ok = repo.is_none_or(|repo| row.get("repo") == repo);
            // A time starts with its date, so the text order is the time order.
            let age_ok = seen_before
                .as_deref()
                .is_none_or(|date| row.get("last_seen_at") < date);
            state_ok && severity_ok && after_fix_ok && repo_ok && age_ok
        })
        .collect();
    // Stable sorts: ties keep the order of the key.
    match args.sort {
        Some(ListSort::LastSeen) => {
            rows.sort_by(|a, b| b.get("last_seen_at").cmp(a.get("last_seen_at")))
        }
        Some(ListSort::SeenCount) => rows.sort_by_key(|row| {
            std::cmp::Reverse(row.get("seen_count").parse::<u64>().unwrap_or(0))
        }),
        None => {}
    }
    if rows.len() > args.limit {
        rows.truncate(args.limit);
        truncated = true;
    }
    // A list never ships a symptom.
    const COLUMNS: [&str; 11] = [
        "slug",
        "state",
        "severity",
        "component",
        "seen_count",
        "last_seen_at",
        "goal_slug",
        "after_fix_at",
        "title",
        "repo",
        "first_seen_at",
    ];
    if args.json {
        let items: Vec<Value> = rows
            .iter()
            .map(|row| {
                Value::Object(
                    COLUMNS
                        .iter()
                        .map(|column| ((*column).to_string(), json!(row.get(column))))
                        .collect(),
                )
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string(&json!({"papercuts": items, "truncated": truncated}))?
        );
    } else {
        for row in &rows {
            println!(
                "{}\t{}\t{}\t{}\tseen={}\t{}\t{}",
                row.get("slug"),
                row.get("state"),
                row.get("severity"),
                row.get("component"),
                row.get("seen_count"),
                row.get("last_seen_at"),
                row.get("title")
            );
        }
        if truncated {
            eprintln!(
                "papercut: more papercuts exist than --limit {}; raise --limit or narrow the key",
                args.limit
            );
        }
    }
    Ok(0)
}

fn census(store: &Store, as_json: bool) -> Result<u8> {
    // Seven reads by key in one request, one count record per state. A
    // missing record is an error that names `papercut recount`; no zero.
    let counts = Counts::from_rows(store.read_all(&counts::reads(), 1)?)?.all()?;
    let total: u64 = counts.iter().sum();
    if as_json {
        let mut object = serde_json::Map::new();
        for (state, count) in model::STATES.iter().zip(&counts) {
            object.insert((*state).to_string(), json!(count));
        }
        object.insert("total".to_string(), json!(total));
        println!("{}", Value::Object(object));
    } else {
        for (state, count) in model::STATES.iter().zip(&counts) {
            println!("{state}\t{count}");
        }
        println!("total\t{total}");
    }
    Ok(0)
}

/// Write the exact count of each state. The command reads the count records
/// first, then counts the `Defect` keys of each state, then writes all seven
/// counts in one write at the revisions it read. A papercut that changed
/// state in between changed a count record, so the write fails with HTTP 409
/// and the command counts again. Running it again writes the same numbers.
fn recount(store: &Store, as_json: bool) -> Result<u8> {
    let reads: Vec<Read> = model::STATES
        .iter()
        .map(|state| Read::by(DEFECT, VIA_STATE, Filter::Hash((*state).to_string())))
        .collect();
    for attempt in 0..WRITE_ATTEMPTS {
        pause_before_retry(attempt);
        let held = Counts::from_rows(store.read_all(&counts::reads(), 1)?)?;
        let totals = store.count(&reads)?;
        match store.write(held.exact(&totals)?)? {
            WriteOutcome::Done => {
                let previous = held.previous();
                let total: u64 = totals.iter().sum();
                if as_json {
                    let mut now = serde_json::Map::new();
                    let mut before = serde_json::Map::new();
                    for ((state, count), was) in model::STATES.iter().zip(&totals).zip(&previous) {
                        now.insert((*state).to_string(), json!(count));
                        before.insert((*state).to_string(), json!(was));
                    }
                    println!(
                        "{}",
                        json!({"result": "recounted", "counts": now, "previous": before,
                               "total": total})
                    );
                } else {
                    for ((state, count), was) in model::STATES.iter().zip(&totals).zip(&previous) {
                        match was {
                            Some(was) if was == count => println!("{state}\t{count}"),
                            Some(was) => println!("{state}\t{count}\t(was {was})"),
                            None => println!("{state}\t{count}\t(was missing)"),
                        }
                    }
                    println!("total\t{total}");
                }
                return Ok(0);
            }
            WriteOutcome::Conflict(detail) => {
                eprintln!(
                    "papercut: a count changed during the recount ({detail}); counting again"
                );
            }
        }
    }
    bail!(
        "the counts changed during each of {WRITE_ATTEMPTS} attempts; run `papercut recount` again"
    )
}

/// The gate read. Any failed read is an error, so the process exits non-zero
/// and prints no number: a caller that fails closed never sees a false zero.
fn count(store: &Store, args: CountArgs) -> Result<u8> {
    let states = checked_csv("--state", &args.state, &model::STATES)?;
    let severities = match &args.severity {
        Some(value) => checked_csv("--severity", value, &model::SEVERITIES)?,
        None => Vec::new(),
    };
    let mut reads = Vec::new();
    for state in &states {
        if severities.is_empty() {
            reads.push(Read::by(DEFECT, VIA_STATE, Filter::Hash(state.clone())));
        }
        for severity in &severities {
            reads.push(Read::by(
                DEFECT,
                VIA_STATE,
                Filter::FirstPart(state.clone(), severity.clone()),
            ));
        }
    }
    let total: u64 = store.count(&reads)?.iter().sum();
    if args.json {
        println!(
            "{}",
            json!({"count": total, "state": states, "severity": severities})
        );
    } else {
        println!("{total}");
    }
    Ok(0)
}

fn sightings(store: &Store, args: SightingsArgs) -> Result<u8> {
    model::check_slug("slug", &args.slug)?;
    ensure!(args.limit > 0, "--limit must be at least 1");
    let mut found = store.read_all(
        &[
            Read::key(DEFECT, args.slug.clone()),
            Read::under(SIGHTING, args.slug.clone()),
        ],
        args.limit,
    )?;
    let events = found.pop().unwrap_or_default();
    ensure!(
        found.pop().is_some_and(|rows| !rows.rows.is_empty()),
        "no papercut '{}'",
        args.slug
    );
    let mut rows = events.rows;
    let truncated = events.truncated || rows.len() > args.limit;
    rows.truncate(args.limit);
    if args.json {
        let items: Vec<Value> = rows.iter().map(|row| json!(row.fields)).collect();
        println!(
            "{}",
            serde_json::to_string(&json!({"slug": args.slug, "sightings": items,
                                          "truncated": truncated}))?
        );
        return Ok(0);
    }
    for row in &rows {
        let text = row.get("text");
        let shown = if args.full {
            text.to_string()
        } else {
            lastdb::truncate(text.lines().next().unwrap_or(""), 160)
        };
        let flag = if row.get("after_fix") == "true" {
            " after_fix"
        } else {
            ""
        };
        println!(
            "{}\t{}\t{}{flag}\t{}\t{shown}",
            row.get("seen_at"),
            row.get("reporter"),
            row.get("type"),
            row.get("ref")
        );
    }
    if truncated {
        eprintln!("papercut: more sightings exist than --limit {}", args.limit);
    }
    Ok(0)
}

fn show(store: &Store, args: ShowArgs) -> Result<u8> {
    model::check_slug("slug", &args.slug)?;
    let row = require_defect(store, &args.slug)?;
    if args.json {
        println!("{}", serde_json::to_string(&json!(row.fields))?);
    } else {
        // JSON object keys are sorted by serde_json. Keep the established
        // human-readable field order independently of the manifest encoding.
        const DISPLAY_ORDER: &[&str] = &[
            "slug",
            "title",
            "symptom",
            "component",
            "repo",
            "severity",
            "kind",
            "state",
            "decision_ref",
            "symptom_hash",
            "fixed_by",
            "verified_by",
            "duplicate_of",
            "goal_slug",
            "tags",
            "seen_count",
            "after_fix_at",
            "first_seen_at",
            "last_seen_at",
            "created_at",
            "updated_at",
        ];
        let mut fields = schemas::fields(DEFECT);
        fields.sort_by_key(|field| {
            DISPLAY_ORDER
                .iter()
                .position(|name| name == field)
                .unwrap_or(usize::MAX)
        });
        for field in fields {
            let value = row.get(field);
            if !value.is_empty() {
                println!("{field}: {value}");
            }
        }
    }
    Ok(0)
}
