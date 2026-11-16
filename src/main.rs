//! `papercut`: record friction as a small `Defect` plus an append-only
//! `Sighting` list in LastDB.
//!
//! `papercut file` never asks the caller to decide whether a papercut is new.
//! It answers `new`, `known`, `regression` or `reopened`, and records the
//! sighting in the same call.

mod lastdb;
mod model;
mod schemas;
mod store;

use std::io::Read as _;
use std::process::ExitCode;

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value};

use crate::lastdb::{payload, Client};
use crate::schemas::{BY_COMPONENT, BY_GOAL, BY_STATE, BY_SYMPTOM, DEFECT, SEPARATOR, SIGHTING};
use crate::store::{Fields, Filter, Key, Read, Row, Store, WriteOutcome};

/// The oldest LastDB API with explicit record keys and native alternate
/// addresses in one write.
const REQUIRED_API: u64 = 30;
/// A write that loses a race reads again this many times.
const WRITE_ATTEMPTS: usize = 4;
/// The similarity check reads at most this many papercuts per state.
const SIMILAR_CAP: usize = 200;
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
    /// Count papercuts in each state.
    Census(JsonFlag),
    /// List the sightings of one papercut, oldest first.
    Sightings(SightingsArgs),
    /// Print the count for a state and severities. Exits non-zero when the read fails.
    Count(CountArgs),
    /// Print one papercut.
    Show(ShowArgs),
    /// Declare the app schemas on the node. On the primary this needs Tom's approval.
    Init,
    /// Print the schema declarations as JSON. Reads no node.
    Schemas,
    /// Check that the node answers.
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
            if text.contains("App schema not loaded") || text.contains("Schema not found") {
                eprintln!(
                    "papercut: the app schemas are not on this node. `papercut init` declares them; on the primary that needs Tom's approval."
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
    let store = Store::new(Client::from_env());
    match command {
        Command::File(args) => file(&store, args),
        Command::See(args) => see(&store, args),
        Command::Close(args) => close(&store, args),
        Command::Set(args) => set(&store, args),
        Command::List(args) => list(&store, args),
        Command::Census(args) => census(&store, args.json),
        Command::Sightings(args) => sightings(&store, args),
        Command::Count(args) => count(&store, args),
        Command::Show(args) => show(&store, args),
        Command::Init => init(&store),
        Command::Ping => {
            store.client().get("/health")?;
            println!("ok {}", store.client().socket_path().display());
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
    let mut rows = store.read_all(&[Read::primary(DEFECT, slug)], 2)?;
    Ok(rows.remove(0).rows.into_iter().next())
}

fn require_defect(store: &Store, slug: &str) -> Result<Row> {
    defect_by_slug(store, slug)?.with_context(|| format!("no papercut '{slug}'"))
}

fn defect_mutation(fields: &Fields, expected: Option<&Value>) -> Result<Value> {
    let slug = fields.get("slug").map_or("", String::as_str);
    Ok(store::mutation(
        DEFECT,
        &Key::hash(slug),
        fields,
        model::defect_alternates(fields)?,
        expected,
    ))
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

fn sighting_mutation(sighting: &NewSighting) -> Result<Value> {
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
    Ok(store::mutation(SIGHTING, &key, &fields, json!({}), None))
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
/// design (section 4.4). One native write holds the Sighting and the Defect
/// with its alternate addresses. `None` means the write lost a race.
fn sight(store: &Store, start: Row, input: &SightInput) -> Result<Option<Sighted>> {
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
    let mutations = vec![
        defect_mutation(&fields, Some(&row.revision))?,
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
            slug,
        })),
    }
}

fn print_sighted(sighted: &Sighted, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string(&sighted.json())?);
    } else {
        println!("{}", sighted.line());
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
                BY_COMPONENT,
                Filter::Prefix(args.component.clone(), format!("{state}{SEPARATOR}")),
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

    for _ in 0..WRITE_ATTEMPTS {
        // Exact dedupe: one read by the symptom key.
        let known = store
            .read_all(
                &[Read::by(DEFECT, BY_SYMPTOM, Filter::Hash(hash.clone()))],
                2,
            )?
            .remove(0)
            .rows
            .into_iter()
            .next();
        if let Some(row) = known {
            let input = SightInput {
                reporter: &who,
                sighting_type: "sighting",
                text: &text,
                reference: &args.reference,
            };
            match sight(store, row, &input)? {
                Some(sighted) => {
                    print_sighted(&sighted, args.json)?;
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
        let mutations = vec![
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
    for _ in 0..WRITE_ATTEMPTS {
        let row = require_defect(store, &args.slug)?;
        if let Some(sighted) = sight(store, row, &input)? {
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
            // wontfix means Tom decided. It needs the decision record.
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

    for _ in 0..WRITE_ATTEMPTS {
        // The papercut and the duplicate target share one batch read.
        let mut reads = vec![Read::primary(DEFECT, args.slug.clone())];
        if let Some(target) = &duplicate_of {
            reads.push(Read::primary(DEFECT, target.clone()));
        }
        let mut found = store.read_all(&reads, 2)?;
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
        if args.state != "fixed" {
            put("after_fix_at", "");
        }

        let mutations = vec![
            defect_mutation(&fields, Some(&row.revision))?,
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

    for _ in 0..WRITE_ATTEMPTS {
        let row = require_defect(store, &args.slug)?;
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
        let mutations = vec![
            defect_mutation(&fields, Some(&row.revision))?,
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
    let reads: Vec<Read> = if let Some(goal) = &args.goal {
        model::check_slug("--goal", goal)?;
        vec![Read::by(DEFECT, BY_GOAL, Filter::Hash(goal.clone()))]
    } else if let Some(component) = &args.component {
        model::check_component(component)?;
        let state = args.state.as_deref().unwrap_or("open");
        vec![Read::by(
            DEFECT,
            BY_COMPONENT,
            Filter::Prefix(component.clone(), format!("{state}{SEPARATOR}")),
        )]
    } else {
        let state = args.state.as_deref().unwrap_or("open");
        if severities.is_empty() {
            vec![Read::by(DEFECT, BY_STATE, Filter::Hash(state.to_string()))]
        } else {
            severities
                .iter()
                .map(|severity| {
                    Read::by(
                        DEFECT,
                        BY_STATE,
                        Filter::Prefix(state.to_string(), format!("{severity}{SEPARATOR}")),
                    )
                })
                .collect()
        }
    };
    let found = store.read_all(&reads, args.limit)?;
    let mut truncated = found.iter().any(|rows| rows.truncated);
    let mut rows: Vec<Row> = found
        .into_iter()
        .flat_map(|rows| rows.rows)
        .filter(|row| {
            // The goal and component keys do not order by every filter.
            let state_ok = args.goal.is_none()
                || args
                    .state
                    .as_deref()
                    .is_none_or(|state| row.get("state") == state);
            let severity_ok =
                severities.is_empty() || severities.iter().any(|s| s == row.get("severity"));
            state_ok && severity_ok
        })
        .collect();
    if rows.len() > args.limit {
        rows.truncate(args.limit);
        truncated = true;
    }
    // A list never ships a symptom.
    const COLUMNS: [&str; 9] = [
        "slug",
        "state",
        "severity",
        "component",
        "seen_count",
        "last_seen_at",
        "goal_slug",
        "after_fix_at",
        "title",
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
    // Seven exact keyed counts in one batch request.
    let reads: Vec<Read> = model::STATES
        .iter()
        .map(|state| Read::by(DEFECT, BY_STATE, Filter::Hash((*state).to_string())))
        .collect();
    let counts = store.count(&reads)?;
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
            reads.push(Read::by(DEFECT, BY_STATE, Filter::Hash(state.clone())));
        }
        for severity in &severities {
            reads.push(Read::by(
                DEFECT,
                BY_STATE,
                Filter::Prefix(state.clone(), format!("{severity}{SEPARATOR}")),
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
            Read::primary(DEFECT, args.slug.clone()),
            Read::primary(SIGHTING, args.slug.clone()),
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
        for field in schemas::fields(DEFECT) {
            let value = row.get(field);
            if !value.is_empty() {
                println!("{field}: {value}");
            }
        }
    }
    Ok(0)
}

/* ------------------------------------------------------------------ *
 * init
 * ------------------------------------------------------------------ */

/// Declare the two app schemas. A repeat is a no-op: the node reuses a
/// declaration with the same identity.
fn init(store: &Store) -> Result<u8> {
    let client = store.client();
    let version = client.get("/api/version")?;
    let api = payload(&version)["api_version"].as_u64();
    ensure!(
        api.is_some_and(|api| api >= REQUIRED_API),
        "LastDB API {REQUIRED_API} or later is required; the node reports API {}",
        api.map_or_else(|| "unknown".to_string(), |api| api.to_string())
    );
    let directory = client.get("/api/schemas")?;
    ensure!(
        payload(&directory)["ready"] == true,
        "the schema directory is not ready"
    );
    for declaration in schemas::all() {
        let name = declaration["name"].as_str().unwrap_or_default().to_string();
        let expected = schemas::runtime_name(&name);
        let (status, response) = client.write(
            "/api/apps/declare-schema",
            &json!({"app_id": schemas::APP_ID, "schema": declaration}),
        )?;
        ensure!(
            (200..300).contains(&status),
            "declare {name} -> HTTP {status}: {}",
            lastdb::truncate(&response.to_string(), 400)
        );
        let receipt = payload(&response);
        let canonical = receipt["canonical"].as_str().unwrap_or_default();
        ensure!(
            receipt["app_id"] == schemas::APP_ID && receipt["schema_name"] == expected.as_str(),
            "the node did not confirm the schema {expected}"
        );
        // The commands address the schema by this name. A different runtime
        // name means an older definition holds it; review it by hand.
        ensure!(
            canonical == expected,
            "the node bound {expected} to '{canonical}'; the commands read and write {expected}"
        );
        println!(
            "declared {expected} identity={} resolution={}",
            receipt["identity_hash"].as_str().unwrap_or("?"),
            receipt["resolution"].as_str().unwrap_or("?")
        );
    }
    Ok(0)
}
