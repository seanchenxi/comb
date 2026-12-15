//! Claude Code adapter: auto memory dir, `CLAUDE.local.md`, and (for the
//! `_global` project) `~/.claude/CLAUDE.md` + `~/.claude/rules/*.md`.

use super::{Adapter, AgentCtx, RenderReport};
use crate::entry::{AgentFilter, Entry, EntryMeta, EntrySet, MemoryType, Scope, validate_slug};
use crate::fsutil::write_atomic;
use crate::git::Git;
use crate::hidden::find_invisible;
use crate::state::ProjectState;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const AGENT: &str = "claude-code";
const LOCAL_SLUG: &str = "_claude-local";
const USER_SLUG: &str = "_claude-user";
const RULE_PREFIX: &str = "_rule-";
const INDEX: &str = "MEMORY.md";
const INDEX_MAX_LINES: usize = 200;
const INDEX_MAX_BYTES: usize = 25_000;

pub struct ClaudeAdapter;

/// Every character outside `[A-Za-z0-9]` becomes `-`.
pub fn encode_project_path(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Auto memory directory of a project (`autoMemoryDirectory` or the default).
pub fn memory_dir(home: &Path, repo_root: &Path) -> Result<PathBuf> {
    if let Some(dir) = configured_memory_dir(home) {
        return Ok(dir);
    }
    let root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    Ok(home
        .join(".claude/projects")
        .join(encode_project_path(&root))
        .join("memory"))
}

pub fn configured_memory_dir(home: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(home.join(".claude/settings.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let raw = json.get("autoMemoryDirectory")?.as_str()?;
    if let Some(rest) = raw.strip_prefix("~/") {
        Some(home.join(rest))
    } else if Path::new(raw).is_absolute() {
        Some(PathBuf::from(raw))
    } else {
        None
    }
}

pub(crate) fn mtime_rfc3339(path: &Path) -> String {
    use time::format_description::well_known::Rfc3339;
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t: SystemTime| {
            time::OffsetDateTime::from(t)
                .replace_nanosecond(0)
                .ok()?
                .format(&Rfc3339)
                .ok()
        })
        .unwrap_or_default()
}

/// Same normalisation as `Entry::parse` applies to bodies.
fn normalize_plain(text: &str) -> String {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let text = text.replace("\r\n", "\n");
    let mut rest = text.as_str();
    while let Some(i) = rest.find('\n') {
        if rest[..i].trim().is_empty() {
            rest = &rest[i + 1..];
        } else {
            break;
        }
    }
    let rest = rest.trim_end_matches('\n');
    if rest.trim().is_empty() {
        String::new()
    } else {
        format!("{rest}\n")
    }
}

/// A plain file (CLAUDE.md, rules, CLAUDE.local.md) kept verbatim as the body,
/// frontmatter included, so rendering restores it unchanged.
fn plain_entry(slug: &str, text: &str, path: &Path, r#type: MemoryType, scope: Scope) -> Entry {
    let body = normalize_plain(text);
    let description = body
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(120).collect())
        .unwrap_or_default();
    Entry {
        slug: slug.to_string(),
        meta: EntryMeta {
            name: slug.to_string(),
            description,
            r#type,
            source: AGENT.to_string(),
            scope,
            agents: AgentFilter::Only(vec![AGENT.to_string()]),
            updated: mtime_rfc3339(path),
            extra: BTreeMap::new(),
        },
        body,
    }
}

fn read_checked(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).context("unreadable")?;
    let text = String::from_utf8(bytes).context("not valid UTF-8")?;
    if let Some((_, c)) = find_invisible(&text) {
        anyhow::bail!("invisible character U+{:04X}", c as u32);
    }
    Ok(text)
}

/// `*.md` files of a directory as `(stem, path)`, sorted; non-files ignored.
fn md_files(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut out = Vec::new();
    for item in rd {
        let path = item?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") || !path.is_file() {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            out.push((stem.to_string(), path));
        }
    }
    out.sort();
    Ok(out)
}

/// `memory` in any case: on case-insensitive filesystems it is the index file.
fn is_memory_index_slug(slug: &str) -> bool {
    slug.eq_ignore_ascii_case("memory")
}

/// What render would put on disk: path -> bytes, plus the index entries.
struct Plan {
    files: BTreeMap<PathBuf, Vec<u8>>,
    index: Option<(PathBuf, Vec<u8>)>,
}

/// File a slug is rendered to, if any.
fn path_of_slug(ctx: &AgentCtx, mem: &Path, slug: &str) -> Option<PathBuf> {
    if validate_slug(slug).is_err() {
        return None;
    }
    if ctx.global {
        if slug == USER_SLUG {
            Some(ctx.home.join(".claude/CLAUDE.md"))
        } else {
            slug.strip_prefix(RULE_PREFIX)
                .filter(|stem| !stem.is_empty())
                .map(|stem| ctx.home.join(".claude/rules").join(format!("{stem}.md")))
        }
    } else if slug == LOCAL_SLUG {
        Some(ctx.repo_root.join("CLAUDE.local.md"))
    } else if !slug.starts_with('_') && !is_memory_index_slug(slug) {
        Some(mem.join(format!("{slug}.md")))
    } else {
        None
    }
}

/// Slug of an index line comb manages: `- [name](<slug>.md)…` pointing to
/// an entry file of the memory directory. Any other line is not comb's.
fn index_line_slug(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("- [")?;
    let target = &rest[rest.find("](")? + 2..];
    let slug = target[..target.find(')')?].strip_suffix(".md")?;
    (validate_slug(slug).is_ok() && !slug.starts_with('_') && !is_memory_index_slug(slug))
        .then_some(slug)
}

/// The new `MEMORY.md`: lines comb does not manage are kept where they are;
/// the index lines (one per entry, sorted) replace comb's old ones, placed
/// where the first of them was (at the end if there was none). Only index
/// lines are dropped to respect the line and size limits.
fn compose_index(current: &str, lines: &BTreeMap<String, String>) -> String {
    let mut foreign: Vec<&str> = Vec::new();
    let mut at = None;
    for l in current.lines() {
        if index_line_slug(l).is_some() {
            at.get_or_insert(foreign.len());
        } else {
            foreign.push(l);
        }
    }
    let at = at.unwrap_or(foreign.len());
    let mut room_lines = INDEX_MAX_LINES.saturating_sub(foreign.len());
    let mut room_bytes =
        INDEX_MAX_BYTES.saturating_sub(foreign.iter().map(|l| l.len() + 1).sum::<usize>());
    let mut block = Vec::new();
    for l in lines.values() {
        if room_lines == 0 || l.len() + 1 > room_bytes {
            break;
        }
        room_lines -= 1;
        room_bytes -= l.len() + 1;
        block.push(l.as_str());
    }
    let mut out = String::new();
    for l in foreign[..at].iter().chain(&block).chain(&foreign[at..]) {
        out.push_str(l);
        out.push('\n');
    }
    out
}

fn plan(
    ctx: &AgentCtx,
    entries: &BTreeMap<String, Entry>,
    skipped: &BTreeSet<String>,
) -> Result<Plan> {
    let mut files = BTreeMap::new();
    let mut lines = BTreeMap::new();
    let mem = memory_dir(&ctx.home, &ctx.repo_root)?;
    for (slug, entry) in entries {
        if skipped.contains(slug) || !entry.applies_to(AGENT) {
            continue;
        }
        let Some(path) = path_of_slug(ctx, &mem, slug) else {
            continue;
        };
        if path.parent() == Some(mem.as_path()) {
            let mut e = entry.clone();
            e.meta.updated.clear();
            files.insert(path, e.to_text().into_bytes());
            let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            lines.insert(
                slug.clone(),
                format!(
                    "- [{}]({slug}.md) — {}",
                    one(&entry.meta.name),
                    one(&entry.meta.description)
                ),
            );
        } else {
            files.insert(path, entry.body.clone().into_bytes());
        }
    }
    let index = if ctx.global {
        None
    } else {
        let path = mem.join(INDEX);
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        // A skipped entry is still loaded by Claude: keep its index line, or
        // add a minimal one when its file exists. A skipped slug with neither
        // (an `exclude` for a memory this machine lacks) gets no line.
        for slug in skipped {
            let Some(file) =
                path_of_slug(ctx, &mem, slug).filter(|p| p.parent() == Some(mem.as_path()))
            else {
                continue;
            };
            let old = current
                .lines()
                .find(|l| index_line_slug(l) == Some(slug.as_str()))
                .map(str::to_string);
            match old {
                Some(l) => {
                    lines.insert(slug.clone(), l);
                }
                None if file.exists() => {
                    lines.insert(slug.clone(), format!("- [{slug}]({slug}.md)"));
                }
                None => {}
            }
        }
        Some((path, compose_index(&current, &lines).into_bytes()))
    };
    Ok(Plan { files, index })
}

/// The slug a managed file stands for (inverse of `path_of_slug`, before
/// slug validation).
fn slug_of_path(ctx: &AgentCtx, mem: &Path, path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    if ctx.global {
        if path == ctx.home.join(".claude/CLAUDE.md") {
            Some(USER_SLUG.to_string())
        } else if path.parent() == Some(ctx.home.join(".claude/rules").as_path()) {
            Some(format!("{RULE_PREFIX}{stem}"))
        } else {
            None
        }
    } else if path == ctx.repo_root.join("CLAUDE.local.md") {
        Some(LOCAL_SLUG.to_string())
    } else if path.parent() == Some(mem) && format!("{stem}.md") != INDEX {
        Some(stem.to_string())
    } else {
        None
    }
}

/// The entry `collect` reads from `text`, the content of `path`.
fn entry_of(ctx: &AgentCtx, mem: &Path, slug: &str, path: &Path, text: &str) -> Result<Entry> {
    let plain = |t, scope| Ok(plain_entry(slug, text, path, t, scope));
    if ctx.global {
        if slug == USER_SLUG {
            plain(MemoryType::User, Scope::Global)
        } else {
            plain(MemoryType::Reference, Scope::Global)
        }
    } else if path.parent() != Some(mem) {
        plain(MemoryType::Project, Scope::Project)
    } else {
        if is_memory_index_slug(slug) || slug.starts_with('_') {
            anyhow::bail!("slug '{slug}' is reserved for comb");
        }
        let mut e = Entry::parse(slug, text, AGENT)?;
        e.meta.updated = mtime_rfc3339(path);
        Ok(e)
    }
}

/// `path` reads as the entry the agent showed at the last sync.
fn shows_seen(ctx: &AgentCtx, mem: &Path, path: &Path, state: &ProjectState) -> bool {
    let Some(slug) = slug_of_path(ctx, mem, path) else {
        return false;
    };
    let Some(seen) = state.seen.get(AGENT).and_then(|m| m.get(&slug)) else {
        return false;
    };
    validate_slug(&slug)
        .and_then(|()| read_checked(path))
        .and_then(|t| entry_of(ctx, mem, &slug, path, &t))
        .is_ok_and(|e| e.fingerprint() == *seen)
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl Adapter for ClaudeAdapter {
    fn name(&self) -> &'static str {
        AGENT
    }

    fn collect(&self, ctx: &AgentCtx) -> Result<EntrySet> {
        // A missing store says nothing about deletions (moved clone, changed
        // autoMemoryDirectory): infer none (R11b).
        let reliable = if ctx.global {
            ctx.home.join(".claude/CLAUDE.md").exists() || ctx.home.join(".claude/rules").exists()
        } else {
            memory_dir(&ctx.home, &ctx.repo_root)?.is_dir()
        };
        let mut set = EntrySet {
            reliable,
            ..Default::default()
        };
        let mut add = |slug: String, path: &Path, make: &dyn Fn(&str) -> Result<Entry>| {
            let res = validate_slug(&slug)
                .and_then(|()| read_checked(path))
                .and_then(|text| make(&text));
            match res {
                Ok(e) => {
                    set.entries.insert(slug, e);
                }
                Err(e) => {
                    if validate_slug(&slug).is_ok() {
                        set.skipped.insert(slug);
                    }
                    set.warnings
                        .push(format!("skipped {}: {e:#}", path.display()));
                }
            }
        };
        let mem = memory_dir(&ctx.home, &ctx.repo_root)?;
        let mut files = Vec::new();
        if ctx.global {
            let user = ctx.home.join(".claude/CLAUDE.md");
            if user.is_file() {
                files.push(user);
            }
            files.extend(
                md_files(&ctx.home.join(".claude/rules"))?
                    .into_iter()
                    .map(|(_, p)| p),
            );
        } else {
            files.extend(
                md_files(&mem)?
                    .into_iter()
                    .filter(|(stem, _)| format!("{stem}.md") != INDEX)
                    .map(|(_, p)| p),
            );
            let local = ctx.repo_root.join("CLAUDE.local.md");
            if local.is_file() {
                files.push(local);
            }
        }
        for path in files {
            if let Some(slug) = slug_of_path(ctx, &mem, &path) {
                add(slug.clone(), &path, &|t| {
                    entry_of(ctx, &mem, &slug, &path, t)
                });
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
        let mut report = RenderReport::default();
        let mem = memory_dir(&ctx.home, &ctx.repo_root)?;
        let rules = ctx.home.join(".claude/rules");
        let user_md = ctx.home.join(".claude/CLAUDE.md");
        let local_md = ctx.repo_root.join("CLAUDE.local.md");
        let managed = |p: &Path| {
            if ctx.global {
                p == user_md || p.parent() == Some(rules.as_path())
            } else {
                p == local_md
                    || (p.parent() == Some(mem.as_path())
                        && !p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case(INDEX)))
            }
        };
        // Files of skipped slugs: content unknown, never written nor removed.
        let protected: BTreeSet<PathBuf> = skipped
            .iter()
            .filter_map(|s| path_of_slug(ctx, &mem, s))
            .collect();

        let Plan { files, index } = plan(ctx, entries, skipped)?;
        let mut all: Vec<(PathBuf, Vec<u8>, bool)> = files
            .into_iter()
            .map(|(p, b)| {
                let in_repo = p == local_md;
                (p, b, in_repo)
            })
            .collect();
        if let Some((p, b)) = index {
            let wanted = !b.is_empty() || p.exists() || state.outputs.contains_key(&p);
            if wanted {
                all.push((p, b, false));
            }
        }

        let desired: Vec<&Path> = all.iter().map(|(p, _, _)| p.as_path()).collect();
        let stale: Vec<PathBuf> = state
            .outputs
            .keys()
            .filter(|p| managed(p) && !desired.contains(&p.as_path()) && !protected.contains(*p))
            .cloned()
            .collect();

        for (path, bytes, in_repo) in &all {
            let hash = sha(bytes);
            if *in_repo && !ctx.dry_run {
                // Never commit this file to the project repo; do it before writing.
                Git::open(&ctx.repo_root)
                    .exclude_locally(path)
                    .with_context(|| format!("excluding {} from git", path.display()))?;
            }
            if std::fs::read(path).ok().as_deref() != Some(bytes.as_slice()) {
                if !ctx.dry_run {
                    write_atomic(path, bytes)?;
                }
                report.written.push(path.clone());
            }
            if !ctx.dry_run {
                state.outputs.insert(path.clone(), hash);
            }
        }
        for path in stale {
            match std::fs::read(&path) {
                Ok(current) => {
                    // Changed since comb wrote it: not comb's to delete,
                    // unless it still means what the agent showed at the
                    // last sync (a reformat, not an edit).
                    if !force
                        && state.outputs.get(&path) != Some(&sha(&current))
                        && !shows_seen(ctx, &mem, &path, state)
                    {
                        report.not_removed.push(path);
                        continue;
                    }
                    if !ctx.dry_run {
                        std::fs::remove_file(&path)
                            .with_context(|| format!("removing {}", path.display()))?;
                    }
                    report.removed.push(path.clone());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
            }
            if !ctx.dry_run {
                state.outputs.remove(&path);
            }
        }
        Ok(report)
    }
}
