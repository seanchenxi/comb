//! Copilot adapter: the local memory store `.github/copilot-memories.jsonl`
//! (collected; written only with `copilot_write_store`) and the fallback
//! rendering into `.github/instructions/comb-memory.instructions.md`.

use super::{Adapter, AgentCtx, RenderReport};
use crate::entry::{AgentFilter, Entry, EntryMeta, EntrySet, MemoryType, Scope, validate_slug};
use crate::fsutil::write_atomic;
use crate::git::Git;
use crate::hidden::find_invisible;
use crate::state::ProjectState;
use anyhow::{Context, Result};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const AGENT: &str = "copilot";
const BUDGET: usize = 16 * 1024;
const HEADER: &str = "---\napplyTo: \"**\"\n---\n<!-- Généré par comb depuis la mémoire du projet. Ne pas éditer : vos modifications seraient refusées au prochain rendu. -->\n";

pub struct CopilotAdapter {
    pub write_store: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Store,
    Fallback,
}

/// Keys of a store line, inferred from the file itself (the format is
/// undocumented: see `docs/copilot-memory-format.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreSchema {
    pub text_key: String,
    pub id_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub mode: Mode,
    pub schema: Option<StoreSchema>,
    /// Why the store is not used (`Fallback` only).
    pub reason: Option<String>,
}

const STORE: &str = ".github/copilot-memories.jsonl";
const TEXT_KEYS: [&str; 4] = ["content", "text", "fact", "memory"];
const ID_KEYS: [&str; 2] = ["id", "uuid"];
const COMB_SLUG: &str = "comb_slug";
const COMB_SOURCE: &str = "comb_source";

pub fn store_path(repo_root: &Path) -> PathBuf {
    repo_root.join(STORE)
}

/// One non-blank line of the store: its bytes (without `\n`) and its object.
struct StoreLine {
    /// 1-based line number in the file.
    number: usize,
    raw: String,
    obj: Map<String, Value>,
}

struct Store {
    schema: StoreSchema,
    lines: Vec<StoreLine>,
}

fn load(repo_root: &Path) -> std::result::Result<Store, String> {
    let path = store_path(repo_root);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("{STORE} not found"));
        }
        Err(e) => return Err(format!("{STORE} unreadable: {e}")),
    };
    let text = String::from_utf8(bytes).map_err(|_| format!("{STORE} is not valid UTF-8"))?;
    let mut lines = Vec::new();
    for (i, raw) in text.split_terminator('\n').enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let obj = match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(obj)) => obj,
            Ok(_) => return Err(format!("{STORE} line {}: not a JSON object", i + 1)),
            Err(e) => return Err(format!("{STORE} line {}: invalid JSON ({e})", i + 1)),
        };
        lines.push(StoreLine {
            number: i + 1,
            raw: raw.to_string(),
            obj,
        });
    }
    if lines.is_empty() {
        return Err(format!("{STORE} is empty"));
    }
    let on_every_line = |key: &str, string_only: bool| {
        lines.iter().all(|l| match l.obj.get(key) {
            Some(Value::String(_)) => true,
            Some(Value::Number(_)) => !string_only,
            _ => false,
        })
    };
    let text_key = TEXT_KEYS
        .iter()
        .find(|k| on_every_line(k, true))
        .ok_or_else(|| {
            format!(
                "{STORE}: no text key ({}) present on every line",
                TEXT_KEYS.join(", ")
            )
        })?;
    let id_key = ID_KEYS.iter().find(|k| on_every_line(k, false));
    Ok(Store {
        schema: StoreSchema {
            text_key: text_key.to_string(),
            id_key: id_key.map(|k| k.to_string()),
        },
        lines,
    })
}

/// `Store` when `.github/copilot-memories.jsonl` exists and every non-blank
/// line is a JSON object carrying a text key; otherwise `Fallback` + reason.
pub fn detect(repo_root: &Path) -> Detection {
    match load(repo_root) {
        Ok(store) => Detection {
            mode: Mode::Store,
            schema: Some(store.schema),
            reason: None,
        },
        Err(reason) => Detection {
            mode: Mode::Fallback,
            schema: None,
            reason: Some(reason),
        },
    }
}

pub fn detect_mode(repo_root: &Path) -> Mode {
    detect(repo_root).mode
}

/// What a store line stands for.
struct Parsed {
    slug: String,
    source: String,
    /// Written by comb (carries `comb_slug`).
    comb: bool,
    text: String,
}

/// The slug `parse_line` would give this line, if it can be computed.
fn line_slug(line: &StoreLine, schema: &StoreSchema) -> Option<String> {
    if let Some(v) = line.obj.get(COMB_SLUG) {
        return v
            .as_str()
            .filter(|s| validate_slug(s).is_ok())
            .map(String::from);
    }
    let id = schema
        .id_key
        .as_ref()
        .and_then(|k| line.obj.get(k))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
    Some(
        id.map(|id| format!("{AGENT}-{id}"))
            .filter(|s| validate_slug(s).is_ok())
            .unwrap_or_else(|| {
                let raw = line.raw.trim_end_matches('\r');
                format!("{AGENT}-{}", &sha(raw.as_bytes())[..8])
            }),
    )
}

fn parse_line(line: &StoreLine, schema: &StoreSchema) -> Result<Parsed> {
    let text = line
        .obj
        .get(&schema.text_key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some((_, c)) = find_invisible(&text) {
        anyhow::bail!("invisible character U+{:04X}", c as u32);
    }
    if let Some(v) = line.obj.get(COMB_SLUG) {
        let slug = v.as_str().context("comb_slug is not a string")?;
        validate_slug(slug)?;
        let source = line
            .obj
            .get(COMB_SOURCE)
            .and_then(Value::as_str)
            .unwrap_or(AGENT);
        return Ok(Parsed {
            slug: slug.to_string(),
            source: source.to_string(),
            comb: true,
            text,
        });
    }
    let id = schema
        .id_key
        .as_ref()
        .and_then(|k| line.obj.get(k))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
    let slug = id
        .map(|id| format!("{AGENT}-{id}"))
        .filter(|s| validate_slug(s).is_ok())
        .unwrap_or_else(|| {
            let raw = line.raw.trim_end_matches('\r');
            format!("{AGENT}-{}", &sha(raw.as_bytes())[..8])
        });
    Ok(Parsed {
        slug,
        source: AGENT.to_string(),
        comb: false,
        text,
    })
}

/// Body form of a store text: LF line ends, exactly one final newline.
fn body_of(text: &str) -> String {
    let t = text.replace("\r\n", "\n");
    let t = t.trim_end_matches('\n');
    if t.is_empty() {
        String::new()
    } else {
        format!("{t}\n")
    }
}

fn store_entry(p: &Parsed, updated: &str) -> Entry {
    let body = body_of(&p.text);
    let description = body
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(120).collect())
        .unwrap_or_default();
    Entry {
        slug: p.slug.clone(),
        meta: EntryMeta {
            name: p.slug.clone(),
            description,
            r#type: MemoryType::Project,
            source: p.source.clone(),
            scope: Scope::Project,
            agents: AgentFilter::All,
            updated: updated.to_string(),
            extra: BTreeMap::new(),
        },
        body,
    }
}

/// The store is Copilot's file in the project repo: never commit it.
fn exclude_store(ctx: &AgentCtx) -> Result<()> {
    let path = store_path(&ctx.repo_root);
    if ctx.dry_run || !path.exists() {
        return Ok(());
    }
    Git::open(&ctx.repo_root)
        .exclude_locally(&path)
        .with_context(|| format!("excluding {} from git", path.display()))
}

/// New store content: Copilot's lines kept (byte for byte unless their text
/// was edited elsewhere) while their entry exists, then one comb line per
/// other copilot-applicable entry. A line whose slug is `skipped` (unreadable
/// or excluded) is never comb's to change or remove: it is kept verbatim,
/// whoever wrote it.
fn build_store(
    store: &Store,
    entries: &BTreeMap<String, Entry>,
    skipped: &BTreeSet<String>,
) -> String {
    let schema = &store.schema;
    let mut out = String::new();
    let mut present = BTreeSet::new();
    for line in &store.lines {
        let Ok(p) = parse_line(line, schema) else {
            out.push_str(&line.raw); // not ours to judge: keep it
            out.push('\n');
            continue;
        };
        if skipped.contains(&p.slug) {
            present.insert(p.slug.clone());
            out.push_str(&line.raw);
            out.push('\n');
            continue;
        }
        if p.comb {
            continue; // regenerated below
        }
        let Some(e) = entries.get(&p.slug).filter(|e| e.applies_to(AGENT)) else {
            continue; // deleted from the memory
        };
        present.insert(p.slug.clone());
        if body_of(&p.text) == e.body {
            out.push_str(&line.raw);
        } else {
            let mut obj = line.obj.clone();
            obj.insert(schema.text_key.clone(), Value::String(store_text(e)));
            out.push_str(&Value::Object(obj).to_string());
        }
        out.push('\n');
    }
    for (slug, e) in entries {
        if present.contains(slug)
            || !e.applies_to(AGENT)
            || validate_slug(slug).is_err()
            || find_invisible(&e.body).is_some()
        {
            continue;
        }
        let mut obj = Map::new();
        obj.insert(schema.text_key.clone(), Value::String(store_text(e)));
        if let Some(k) = &schema.id_key {
            obj.insert(k.clone(), Value::String(slug.clone()));
        }
        obj.insert(COMB_SLUG.into(), Value::String(slug.clone()));
        obj.insert(COMB_SOURCE.into(), Value::String(e.meta.source.clone()));
        out.push_str(&Value::Object(obj).to_string());
        out.push('\n');
    }
    out
}

fn store_text(e: &Entry) -> String {
    e.body.trim_end_matches('\n').to_string()
}

fn output_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".github/instructions/comb-memory.instructions.md")
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn type_rank(t: &MemoryType) -> u8 {
    match t {
        MemoryType::Feedback => 0,
        MemoryType::Project => 1,
        MemoryType::User => 2,
        MemoryType::Reference => 3,
        MemoryType::Other(_) => 4,
    }
}

/// Newest first; an empty date sorts last.
fn date_key(updated: &str) -> (bool, std::cmp::Reverse<&str>) {
    (updated.is_empty(), std::cmp::Reverse(updated))
}

fn section(name: &str, text: &str) -> String {
    format!("\n## {name}\n\n{}\n", text.trim_end_matches('\n'))
}

fn build(entries: &BTreeMap<String, Entry>) -> String {
    let mut list: Vec<&Entry> = entries.values().filter(|e| e.applies_to(AGENT)).collect();
    list.sort_by(|a, b| {
        type_rank(&a.meta.r#type)
            .cmp(&type_rank(&b.meta.r#type))
            .then_with(|| date_key(&a.meta.updated).cmp(&date_key(&b.meta.updated)))
            .then_with(|| a.slug.cmp(&b.slug))
    });
    let mut out = String::from(HEADER);
    let mut full = true;
    for e in list {
        if full {
            let s = section(&e.meta.name, &e.body);
            if out.len() + s.len() <= BUDGET {
                out.push_str(&s);
                continue;
            }
            full = false;
        }
        let s = section(&e.meta.name, &e.meta.description);
        if out.len() + s.len() > BUDGET {
            break;
        }
        out.push_str(&s);
    }
    out
}

/// Task 8 renderer: `.github/instructions/comb-memory.instructions.md` from
/// the copilot-applicable `entries`; removes its own file when none remain.
fn render_fallback(
    ctx: &AgentCtx,
    entries: &BTreeMap<String, Entry>,
    state: &mut ProjectState,
    force: bool,
) -> Result<RenderReport> {
    let mut report = RenderReport::default();
    let path = output_path(&ctx.repo_root);
    let current = std::fs::read(&path).ok();
    let recorded = state.outputs.get(&path).cloned();
    let modified = match (&current, &recorded) {
        (Some(c), Some(r)) => sha(c) != *r,
        (Some(_), None) => true, // not ours
        _ => false,
    };
    let wanted = entries.values().any(|e| e.applies_to(AGENT));

    if !wanted {
        match current {
            Some(_) if recorded.is_some() && (!modified || force) => {
                if !ctx.dry_run {
                    std::fs::remove_file(&path)
                        .with_context(|| format!("removing {}", path.display()))?;
                    state.outputs.remove(&path);
                }
                report.removed.push(path);
            }
            Some(_) if recorded.is_some() => report.not_removed.push(path),
            None if recorded.is_some() && !ctx.dry_run => {
                state.outputs.remove(&path);
            }
            _ => {}
        }
        return Ok(report);
    }

    let bytes = build(entries).into_bytes();
    let identical = current.as_deref() == Some(bytes.as_slice());
    if modified && !identical && !force {
        report.refused.push(path);
        return Ok(report);
    }
    if !ctx.dry_run {
        Git::open(&ctx.repo_root)
            .exclude_locally(&path)
            .with_context(|| format!("excluding {} from git", path.display()))?;
        if !identical {
            write_atomic(&path, &bytes)?;
        }
        state.outputs.insert(path.clone(), sha(&bytes));
    }
    if !identical {
        report.written.push(path);
    }
    Ok(report)
}

impl CopilotAdapter {
    /// `write_store`: rewrite the JSONL; the fallback file is no longer needed.
    fn render_store(
        &self,
        ctx: &AgentCtx,
        store: &Store,
        entries: &BTreeMap<String, Entry>,
        skipped: &BTreeSet<String>,
        state: &mut ProjectState,
        force: bool,
    ) -> Result<RenderReport> {
        let path = store_path(&ctx.repo_root);
        let bytes = build_store(store, entries, skipped).into_bytes();
        let current = std::fs::read(&path).ok();
        let changed = current.as_deref() != Some(bytes.as_slice());
        if !ctx.dry_run {
            if changed {
                write_atomic(&path, &bytes)?;
            }
            state.outputs.insert(path.clone(), sha(&bytes));
        }
        let mut report = render_fallback(ctx, &BTreeMap::new(), state, force)?;
        if changed {
            report.written.insert(0, path);
        }
        Ok(report)
    }
}

impl Adapter for CopilotAdapter {
    fn name(&self) -> &'static str {
        AGENT
    }

    fn carries_meta(&self) -> bool {
        false
    }

    fn collect(&self, ctx: &AgentCtx) -> Result<EntrySet> {
        let mut set = EntrySet::default();
        let path = store_path(&ctx.repo_root);
        if ctx.global || !path.exists() {
            return Ok(set);
        }
        exclude_store(ctx)?;
        let store = match load(&ctx.repo_root) {
            Ok(s) => s,
            Err(reason) => {
                set.warnings
                    .push(format!("copilot store not used: {reason}"));
                set.reliable = false;
                return Ok(set);
            }
        };
        let updated = super::claude::mtime_rfc3339(&path);
        for line in &store.lines {
            match parse_line(line, &store.schema) {
                Ok(p) if set.entries.contains_key(&p.slug) => set.warnings.push(format!(
                    "skipped {} line {}: duplicate slug '{}'",
                    path.display(),
                    line.number,
                    p.slug
                )),
                Ok(p) => {
                    set.entries
                        .insert(p.slug.clone(), store_entry(&p, &updated));
                }
                Err(e) => {
                    match line_slug(line, &store.schema) {
                        Some(slug) => {
                            set.skipped.insert(slug);
                        }
                        // Unknown identity: it might be a seen entry (R10).
                        None => set.reliable = false,
                    }
                    set.warnings.push(format!(
                        "skipped {} line {}: {e:#}",
                        path.display(),
                        line.number
                    ));
                }
            }
        }
        Ok(set)
    }

    fn render_skipping(
        &self,
        ctx: &AgentCtx,
        entries: &BTreeMap<String, Entry>,
        skipped: &BTreeSet<String>,
        state: &mut ProjectState,
        force: bool,
    ) -> Result<RenderReport> {
        if ctx.global {
            return Ok(RenderReport::default());
        }
        // A skipped store line (unreadable or excluded) is kept as it is by
        // build_store; its slug is neither re-added nor shown in the fallback.
        let kept: BTreeMap<String, Entry>;
        let entries = if skipped.is_empty() {
            entries
        } else {
            kept = entries
                .iter()
                .filter(|(k, _)| !skipped.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            &kept
        };
        exclude_store(ctx)?;
        let Ok(store) = load(&ctx.repo_root) else {
            return render_fallback(ctx, entries, state, force);
        };
        if self.write_store {
            return self.render_store(ctx, &store, entries, skipped, state, force);
        }
        // The JSONL is never modified: what it lacks goes to the fallback file.
        let present: BTreeSet<String> = store
            .lines
            .iter()
            .filter_map(|l| parse_line(l, &store.schema).ok())
            .map(|p| p.slug)
            .collect();
        let missing: BTreeMap<String, Entry> = entries
            .iter()
            .filter(|(slug, _)| !present.contains(*slug))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        render_fallback(ctx, &missing, state, force)
    }
}
