//! `init`, `link`, `ls`, `status`, `diff`.

use super::{
    Opts, Session, collect_all, compose, load_config, marker_slugs, name_from_remote, same,
};
use crate::config::{ProjectConfig, UserConfig};
use crate::dirs::Dirs;
use crate::entry::Entry;
use crate::git::GitError;
use crate::project::{LinkedProject, Links, ProjectId, find_repo_root, normalize_remote};
use crate::state::ProjectState;
use crate::vault::Vault;
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize)]
pub struct InitReport {
    pub vault: String,
    pub config: PathBuf,
    pub clone: PathBuf,
    pub warnings: Vec<String>,
}

/// Same vault under another spelling (ssh vs https…)?
fn same_vault(a: &str, b: &str) -> bool {
    a == b || matches!((normalize_remote(a), normalize_remote(b)), (Some(x), Some(y)) if x == y)
}

pub fn init(opts: &Opts, url: Option<&str>) -> Result<InitReport> {
    let dirs = Dirs::resolve()?;
    let previous = UserConfig::load(&dirs)?;
    let prev_vault = previous.as_ref().map(|c| c.vault.clone());
    let cfg = match (previous, url) {
        (Some(mut c), Some(u)) => {
            c.vault = u.to_string();
            c
        }
        (Some(c), None) => c,
        (None, Some(u)) => UserConfig::new(u),
        (None, None) => bail!("première initialisation : `comb init --vault <url>`"),
    };
    let mut report = InitReport {
        vault: cfg.vault.clone(),
        config: dirs.config.join("config.yaml"),
        clone: dirs.data.join("vault"),
        warnings: Vec::new(),
    };
    if opts.dry_run {
        return Ok(report);
    }
    dirs.ensure()?;
    let timeout = Some(super::network_timeout(opts));
    let clone_dir = report.clone.clone();
    let warnings = &mut report.warnings;
    super::lock::with_lock(&dirs.data.join("vault.lock"), super::LOCK_WAIT, || {
        let clone = crate::git::Git::open(&clone_dir);
        let origin = if clone_dir.join(".git").exists() {
            clone.origin_url()?
        } else {
            None
        };
        // The vault changes when the clone's origin or the configured vault
        // (an earlier init may have been interrupted after removing the
        // clone) names another vault.
        let old = origin
            .iter()
            .chain(prev_vault.iter())
            .find(|v| !same_vault(v, &cfg.vault))
            .cloned();
        if let Some(old) = old {
            // The old clone and every project's base describe the old vault.
            // A stale base would read the new vault's missing entries as
            // deletions: reset the state first, then drop the clone, then
            // save the config, so an interrupted run is detected again.
            let pending = if origin.is_some() {
                clone.ahead_count().unwrap_or(0)
            } else {
                0
            };
            let n = crate::state::reset_all_for_new_vault(&dirs)?;
            if clone_dir.exists() {
                std::fs::remove_dir_all(&clone_dir)
                    .with_context(|| format!("removing {}", clone_dir.display()))?;
            }
            let mut w = format!(
                "coffre changé ({old} → {}) : état de synchro de {n} projet(s) réinitialisé, \
                 la mémoire locale sera fusionnée comme nouvelle au prochain push",
                cfg.vault
            );
            if pending > 0 {
                w.push_str(&format!(
                    " ; {pending} commit(s) non poussé(s) vers l'ancien coffre abandonné(s)"
                ));
            }
            warnings.push(w);
        } else if let Some(o) = origin.as_deref()
            && o != cfg.vault
        {
            // Same vault under another spelling (ssh vs https…).
            clone.run(&["remote", "set-url", "origin", &cfg.vault])?;
        }
        cfg.save(&dirs)?;
        Vault::open_or_clone(&dirs, &cfg.vault, timeout).map(|_| ())
    })?;
    Ok(report)
}

#[derive(Debug, Clone, Serialize)]
pub struct LinkReport {
    pub path: PathBuf,
    pub id: String,
    pub name: String,
}

pub fn link(opts: &Opts, name: Option<&str>, global: bool) -> Result<LinkReport> {
    let dirs = Dirs::resolve()?;
    let cwd = std::env::current_dir()?;
    let (root, lp) = if global {
        let id = ProjectId::global();
        let root = cwd.canonicalize().unwrap_or(cwd);
        let name = id.as_str().to_string();
        (root, LinkedProject { id, name })
    } else {
        let root = match find_repo_root(&cwd) {
            Ok(root) => root,
            // Not a git repository: the project is the current directory.
            Err(e) if matches!(e.downcast_ref::<GitError>(), Some(GitError::Failed { .. })) => {
                let root = cwd.canonicalize().unwrap_or(cwd);
                let name = match name {
                    Some(n) => n.to_string(),
                    None => match ProjectConfig::load(&root)?.name {
                        Some(n) => n,
                        None => root
                            .file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .ok_or_else(|| anyhow!("précisez un nom : `comb link <nom>`"))?,
                    },
                };
                let lp = LinkedProject {
                    id: ProjectId::from_name(&name),
                    name,
                };
                return finish_link(opts, &dirs, root, lp);
            }
            Err(e) => return Err(e),
        };
        let lp = match name {
            Some(n) => LinkedProject {
                id: ProjectId::from_name(n),
                name: n.to_string(),
            },
            None => {
                let origin = crate::git::Git::open(&root).origin_url()?;
                let (Some(url), Some(norm)) = (
                    origin.as_deref(),
                    origin.as_deref().and_then(normalize_remote),
                ) else {
                    bail!("pas de remote `origin` reconnu : précisez un nom, `comb link <nom>`");
                };
                LinkedProject {
                    id: ProjectId::from_remote(url).ok_or_else(|| anyhow!("bad origin"))?,
                    name: name_from_remote(&norm),
                }
            }
        };
        (root, lp)
    };
    finish_link(opts, &dirs, root, lp)
}

fn finish_link(opts: &Opts, dirs: &Dirs, root: PathBuf, lp: LinkedProject) -> Result<LinkReport> {
    if !opts.dry_run {
        dirs.ensure()?;
        let mut links = Links::load(dirs)?;
        links.link(&root, lp.clone());
        links.save(dirs)?;
    }
    Ok(LinkReport {
        path: root,
        id: lp.id.to_string(),
        name: lp.name,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectLine {
    pub id: String,
    pub name: String,
    pub remote: Option<String>,
}

/// Projects of the local vault clone (no network).
pub fn ls(_opts: &Opts) -> Result<Vec<ProjectLine>> {
    let dirs = Dirs::resolve()?;
    let cfg = load_config(&dirs)?;
    if !dirs.data.join("vault/.git").exists() {
        bail!("coffre absent : lancez `comb init --vault <url>`");
    }
    let vault = Vault::open_or_clone(&dirs, &cfg.vault, None)?;
    Ok(vault
        .list_projects()?
        .into_iter()
        .map(|p| ProjectLine {
            id: p.id.to_string(),
            name: p.name,
            remote: p.remote,
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub slug: String,
    pub change: ChangeKind,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub project: String,
    pub name: String,
    pub local: Vec<Change>,
    pub remote: Vec<Change>,
    pub conflicts: Vec<String>,
    /// Vault commits waiting for a push.
    pub pending_commits: usize,
    pub offline: bool,
    pub warnings: Vec<String>,
}

/// Differences between `base` and `other`; excluded slugs are never compared
/// (they are this machine's own business, not pending changes).
fn changes(
    base: &BTreeMap<String, Entry>,
    other: &BTreeMap<String, Entry>,
    exclude: &BTreeSet<String>,
) -> Vec<Change> {
    base.keys()
        .chain(other.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|slug| !exclude.contains(*slug))
        .filter_map(|slug| {
            let change = match (base.get(slug), other.get(slug)) {
                (None, Some(_)) => ChangeKind::Added,
                (Some(_), None) => ChangeKind::Deleted,
                (b, o) if !same(b, o) => ChangeKind::Modified,
                _ => return None,
            };
            Some(Change {
                slug: slug.clone(),
                change,
            })
        })
        .collect()
}

pub fn status(opts: &Opts) -> Result<StatusReport> {
    let s = Session::open(opts, false)?;
    s.locked(opts.dry_run, super::LOCK_WAIT, || {
        let vault = s.open_vault(true)?;
        let git = vault.git();
        let state = ProjectState::load(&s.dirs, s.id())?;
        let adapters = s.adapters(opts)?;
        let mut warnings = Vec::new();
        let sets = collect_all(&adapters, &s.ctx(true), &s.exclude, &mut warnings)?;
        let composed = compose(&state, &adapters, &sets);
        warnings.extend(composed.warnings);
        let mut offline = false;
        if !opts.dry_run
            && let Err(e) = vault.net().fetch()
        {
            offline = true;
            warnings.push(format!("hors ligne : état distant non rafraîchi ({e})"));
        }
        let remote = match git.remote_head()? {
            Some(rev) => vault.read_entries_at(s.id(), &rev)?,
            None => vault.read_entries(s.id())?,
        };
        warnings.extend(remote.warnings);
        let conflicts: BTreeSet<String> = state
            .conflicts
            .iter()
            .cloned()
            .chain(marker_slugs(&sets))
            .collect();
        Ok(StatusReport {
            project: s.id().to_string(),
            name: s.project.name.clone(),
            local: changes(&state.base, &composed.local, &s.exclude),
            remote: changes(&state.base, &remote.entries, &s.exclude),
            conflicts: conflicts.into_iter().collect(),
            pending_commits: git.ahead_count()?,
            offline,
            warnings,
        })
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct EntryDiff {
    pub slug: String,
    pub patch: String,
}

fn diff_text(e: Option<&Entry>) -> String {
    e.map(|e| {
        let mut c = e.clone();
        c.meta.updated.clear();
        c.to_text()
    })
    .unwrap_or_default()
}

/// Unified diff of the local memory against the local vault clone (no network).
pub fn diff(opts: &Opts) -> Result<Vec<EntryDiff>> {
    let s = Session::open(opts, false)?;
    s.locked(opts.dry_run, super::LOCK_WAIT, || {
        let vault = s.open_vault(true)?;
        let state = ProjectState::load(&s.dirs, s.id())?;
        let adapters = s.adapters(opts)?;
        let sets = collect_all(&adapters, &s.ctx(true), &s.exclude, &mut Vec::new())?;
        let local = compose(&state, &adapters, &sets).local;
        let stored = vault.read_entries(s.id())?.entries;
        let mut out = Vec::new();
        for slug in local.keys().chain(stored.keys()).collect::<BTreeSet<_>>() {
            let (v, l) = (stored.get(slug), local.get(slug));
            if s.exclude.contains(slug) || same(v, l) {
                continue;
            }
            let (vt, lt) = (diff_text(v), diff_text(l));
            let patch = diffy::DiffOptions::new()
                .set_original_filename(format!("coffre/{slug}.md"))
                .set_modified_filename(format!("local/{slug}.md"))
                .create_patch(&vt, &lt)
                .to_string();
            out.push(EntryDiff {
                slug: slug.clone(),
                patch,
            });
        }
        Ok(out)
    })
}
