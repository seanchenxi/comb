//! Orchestration of `pull` / `push` / `sync` (and the read-only commands in
//! `info`): collect, three-way merge with the vault, commit, push, render.

pub mod info;
mod lock;
mod remote;
pub mod render;
pub mod report;

use crate::agents::{Adapter, AgentCtx, adapters};
use crate::config::{ProjectConfig, UserConfig};
use crate::dirs::Dirs;
use crate::entry::{Entry, EntrySet};
use crate::git::{Git, GitError};
use crate::merge::{AgentView, Composed, compose_local, merge_sets};
use crate::project::{LinkedProject, Links, ProjectId, find_repo_root, normalize_remote};
use crate::state::ProjectState;
use crate::vault::{ProjectMeta, Vault};
use anyhow::{Context, Result, anyhow, bail};
use remote::{Net, PushStep};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(30);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PUSH_ATTEMPTS: usize = 3;

/// Global options, built by `cli.rs`.
#[derive(Debug, Clone, Default)]
pub struct Opts {
    pub dry_run: bool,
    pub json: bool,
    pub project: Option<String>,
    pub quiet: bool,
    pub timeout: Option<Duration>,
    /// Restrict rendering to one agent (`pull --agent`); every active agent
    /// is still collected.
    pub agent: Option<String>,
    /// Run by a Claude Code hook (`pull --quiet`, `push --if-changed`): acts
    /// only on an already linked project, and only when `auto` allows it.
    pub hook: bool,
}

/// The current directory is not a linked project and the command may not
/// link it (hook mode).
#[derive(Debug)]
pub struct NotLinked;

impl std::fmt::Display for NotLinked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("projet non lié")
    }
}

impl std::error::Error for NotLinked {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOp {
    Pull,
    Push {
        if_changed: bool,
        message: Option<String>,
    },
    Sync,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncReport {
    pub project: String,
    pub committed: Option<String>,
    /// Entries added, changed or deleted in the vault by this run.
    pub changed: usize,
    pub pushed: bool,
    /// A commit waits in the local clone for the next online push (S11).
    pub pending: bool,
    pub rendered: Vec<PathBuf>,
    pub conflicts: Vec<String>,
    pub offline: bool,
    pub nothing_to_do: bool,
    /// Hook run that did nothing on purpose (project not linked, or turned
    /// off by `auto`): no output at all.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hook_skipped: bool,
    pub warnings: Vec<String>,
}

/// Everything a command needs about the current project.
pub struct Session {
    pub dirs: Dirs,
    pub cfg: UserConfig,
    pub project: ProjectMeta,
    pub root: PathBuf,
    pub home: PathBuf,
    pub timeout: Duration,
    /// `.comb.yaml` `exclude`: slugs never collected, pushed, rendered nor removed.
    pub exclude: BTreeSet<String>,
}

impl Session {
    /// `save_link`: persist the automatic link from `origin` (not in dry-run).
    pub fn open(opts: &Opts, save_link: bool) -> Result<Session> {
        let dirs = Dirs::resolve()?;
        if save_link {
            dirs.ensure()?;
        }
        let cfg = load_config(&dirs)?;
        let (project, root) = resolve_project(&dirs, opts, save_link)?;
        let home = ::dirs::home_dir().ok_or_else(|| anyhow!("no home directory"))?;
        let exclude = ProjectConfig::load(&root)?.exclude.into_iter().collect();
        Ok(Session {
            dirs,
            cfg,
            project,
            root,
            home,
            timeout: network_timeout(opts),
            exclude,
        })
    }

    pub fn id(&self) -> &ProjectId {
        &self.project.id
    }

    pub fn ctx(&self, dry_run: bool) -> AgentCtx {
        AgentCtx {
            home: self.home.clone(),
            repo_root: self.root.clone(),
            project: self.project.id.clone(),
            dry_run,
            global: self.project.id == ProjectId::global(),
        }
    }

    /// Active adapters, plus the `--agent` one if it is not active.
    pub fn adapters(&self, opts: &Opts) -> Result<Vec<Box<dyn Adapter>>> {
        let mut names = ProjectConfig::load(&self.root)?
            .agents
            .unwrap_or_else(|| self.cfg.agents.clone());
        if let Some(a) = &opts.agent
            && !names.contains(a)
        {
            names.push(a.clone());
        }
        adapters(&names, &self.cfg)
    }

    pub fn open_vault(&self, dry_run: bool) -> Result<Vault> {
        if dry_run && !self.dirs.data.join("vault/.git").exists() {
            bail!("coffre absent : lancez `comb init --vault <url>`");
        }
        Vault::open_or_clone(&self.dirs, &self.cfg.vault, Some(self.timeout))
    }

    /// Runs `f` under the vault lock, waiting at most `wait` (no lock in
    /// dry-run: nothing is written).
    pub fn locked<T>(
        &self,
        dry_run: bool,
        wait: Duration,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if dry_run {
            return f();
        }
        lock::with_lock(&self.dirs.data.join("vault.lock"), wait, f)
    }
}

pub(crate) fn load_config(dirs: &Dirs) -> Result<UserConfig> {
    UserConfig::load(dirs)?
        .ok_or_else(|| anyhow!("comb n'est pas initialisé : lancez `comb init --vault <url>`"))
}

pub(crate) fn network_timeout(opts: &Opts) -> Duration {
    opts.timeout
        .or_else(|| {
            std::env::var("COMB_GIT_TIMEOUT")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .map(Duration::from_secs)
        })
        .unwrap_or(DEFAULT_TIMEOUT)
}

/// Readable project name from a normalised remote (`host/owner/repo` → `repo`).
pub(crate) fn name_from_remote(normalized: &str) -> String {
    normalized
        .rsplit('/')
        .next()
        .unwrap_or(normalized)
        .to_string()
}

fn resolve_project(dirs: &Dirs, opts: &Opts, save: bool) -> Result<(ProjectMeta, PathBuf)> {
    let mut links = Links::load(dirs)?;
    let meta = |lp: &LinkedProject, root: &std::path::Path| {
        let remote = Git::open(root)
            .origin_url()
            .ok()
            .flatten()
            .and_then(|u| normalize_remote(&u));
        ProjectMeta {
            id: lp.id.clone(),
            name: lp.name.clone(),
            remote,
        }
    };
    if let Some(wanted) = &opts.project {
        let (path, lp) = links
            .iter()
            .find(|(_, lp)| lp.id.as_str() == wanted || lp.name == *wanted)
            .ok_or_else(|| anyhow!("projet '{wanted}' non lié sur cette machine"))?;
        return Ok((meta(lp, path), path.clone()));
    }
    let cwd = std::env::current_dir()?;
    if let Some(lp) = links.resolve(&cwd) {
        let root = cwd.canonicalize().unwrap_or(cwd);
        return Ok((meta(&lp, &root), root));
    }
    let root = match find_repo_root(&cwd) {
        Ok(root) => root,
        // A hook started outside any git repository: nothing to do there.
        Err(e)
            if opts.hook
                && matches!(e.downcast_ref::<GitError>(), Some(GitError::Failed { .. })) =>
        {
            return Err(NotLinked.into());
        }
        Err(e) => return Err(e),
    };
    if let Some(lp) = links.resolve(&root) {
        return Ok((meta(&lp, &root), root));
    }
    if opts.hook {
        return Err(NotLinked.into());
    }
    let origin = Git::open(&root).origin_url()?;
    let Some(normalized) = origin.as_deref().and_then(normalize_remote) else {
        bail!(
            "projet non lié et sans remote `origin` reconnu : lancez `comb link <nom>` dans {}",
            root.display()
        );
    };
    let id = ProjectId::from_remote(origin.as_deref().unwrap_or_default())
        .context("unrecognized origin")?;
    let lp = LinkedProject {
        id,
        name: ProjectConfig::load(&root)?
            .name
            .unwrap_or_else(|| name_from_remote(&normalized)),
    };
    if save {
        links.link(&root, lp.clone());
        links.save(dirs)?;
    }
    Ok((meta(&lp, &root), root))
}

/// What one agent shows, excluded slugs (`.comb.yaml`) set aside as
/// skipped: unknown to the merge, never rendered nor removed.
pub(crate) fn collect_one(
    a: &dyn Adapter,
    ctx: &AgentCtx,
    exclude: &BTreeSet<String>,
) -> Result<EntrySet> {
    let mut set = a.collect(ctx)?;
    for slug in exclude {
        set.entries.remove(slug);
        set.skipped.insert(slug.clone());
    }
    Ok(set)
}

pub(crate) fn collect_all(
    adapters: &[Box<dyn Adapter>],
    ctx: &AgentCtx,
    exclude: &BTreeSet<String>,
    warnings: &mut Vec<String>,
) -> Result<Vec<EntrySet>> {
    adapters
        .iter()
        .map(|a| {
            let set = collect_one(a.as_ref(), ctx, exclude)?;
            warnings.extend(set.warnings.iter().cloned());
            Ok(set)
        })
        .collect()
}

pub(crate) fn compose(
    state: &ProjectState,
    adapters: &[Box<dyn Adapter>],
    sets: &[EntrySet],
) -> Composed {
    let views: Vec<AgentView> = adapters
        .iter()
        .zip(sets)
        .map(|(a, set)| AgentView {
            agent: a.name(),
            set,
            carries_meta: a.carries_meta(),
        })
        .collect();
    compose_local(&state.base, &views, &state.seen)
}

fn has_markers(e: &Entry) -> bool {
    e.body
        .lines()
        .any(|l| l.starts_with("<<<<<<<") || l.starts_with(">>>>>>>"))
}

/// Slugs some agent still shows with conflict markers: push stays blocked.
pub(crate) fn marker_slugs(sets: &[EntrySet]) -> BTreeSet<String> {
    sets.iter()
        .flat_map(|s| s.entries.values())
        .filter(|e| has_markers(e))
        .map(|e| e.slug.clone())
        .collect()
}

pub(crate) fn same(a: Option<&Entry>, b: Option<&Entry>) -> bool {
    a.map(Entry::fingerprint) == b.map(Entry::fingerprint)
}

fn fingerprints(m: &BTreeMap<String, Entry>) -> BTreeMap<&str, String> {
    m.iter()
        .map(|(k, e)| (k.as_str(), e.fingerprint()))
        .collect()
}

fn count_changed(
    a: &BTreeMap<String, Entry>,
    b: &BTreeMap<String, Entry>,
    ignore: &BTreeSet<String>,
) -> usize {
    a.keys()
        .chain(b.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|s| !ignore.contains(*s) && !same(a.get(*s), b.get(*s)))
        .count()
}

/// Sets `map[slug]` to `from[slug]`, or removes it when `from` lacks it.
fn copy_slug(map: &mut BTreeMap<String, Entry>, from: &BTreeMap<String, Entry>, slug: &str) {
    match from.get(slug) {
        Some(e) => {
            map.insert(slug.to_string(), e.clone());
        }
        None => {
            map.remove(slug);
        }
    }
}

/// One merge of local with the vault, unreadable vault entries set aside (I-1).
struct Round {
    merged: BTreeMap<String, Entry>,
    /// Remote entries, unreadable ones replaced by their merge-base version.
    remote: BTreeMap<String, Entry>,
    conflicts: BTreeSet<String>,
    /// Vault entries that could not be read: their files are left untouched.
    unreadable: BTreeSet<String>,
}

fn merge_round(
    vault: &Vault,
    id: &ProjectId,
    merge_base: &BTreeMap<String, Entry>,
    local: &BTreeMap<String, Entry>,
    markers: &BTreeSet<String>,
    warnings: &mut Vec<String>,
) -> Result<Round> {
    let set = vault.read_entries(id)?;
    warnings.extend(set.warnings);
    let mut remote = set.entries;
    let mut base = merge_base.clone();
    let mut mine = local.clone();
    // Unreadable remote entry: unknown, never a deletion. With a base version,
    // the remote is taken as unchanged; without one, the slug stays out of
    // the merge and the local version (if any) is carried through.
    let mut outside = BTreeSet::new();
    for slug in &set.skipped {
        match merge_base.get(slug) {
            Some(b) => {
                remote.insert(slug.clone(), b.clone());
            }
            None => {
                outside.insert(slug.clone());
                base.remove(slug);
                mine.remove(slug);
            }
        }
    }
    let out = merge_sets(&base, &mine, &remote);
    let mut merged = out.merged;
    for slug in &outside {
        if let Some(e) = local.get(slug) {
            merged.insert(slug.clone(), e.clone());
        }
    }
    let conflicts = out
        .conflicts
        .iter()
        .cloned()
        .chain(markers.iter().cloned())
        .collect();
    Ok(Round {
        merged,
        remote,
        conflicts,
        unreadable: set.skipped,
    })
}

fn commit_message(s: &Session, n: usize, extra: Option<&str>) -> String {
    let mut msg = format!(
        "memory({}): update {n} entries from {}",
        s.id().short(),
        s.cfg.machine
    );
    if let Some(m) = extra.filter(|m| !m.trim().is_empty()) {
        msg.push_str("\n\n");
        msg.push_str(m.trim());
    }
    msg
}

/// Entry point of `pull`, `push` and `sync`.
pub fn run(op: SyncOp, opts: &Opts) -> Result<SyncReport> {
    let skipped = || {
        Ok(SyncReport {
            nothing_to_do: true,
            hook_skipped: true,
            ..Default::default()
        })
    };
    if opts.hook {
        let cfg = load_config(&Dirs::resolve()?)?;
        let on = match op {
            SyncOp::Pull => cfg.auto.pull_on_start,
            _ => cfg.auto.push_on_change,
        };
        if !on {
            return skipped();
        }
    }
    let s = match Session::open(opts, !opts.dry_run) {
        Err(e) if opts.hook && e.is::<NotLinked>() => return skipped(),
        r => r?,
    };
    // `--timeout` (SessionStart hook) also bounds the wait for the lock.
    let wait = opts.timeout.map_or(LOCK_WAIT, |t| t.min(LOCK_WAIT));
    match s.locked(opts.dry_run, wait, || run_locked(&s, &op, opts)) {
        Err(e) if op == SyncOp::Pull && e.downcast_ref::<lock::LockBusy>().is_some() => {
            // Like offline: agents keep their files, nothing is rendered.
            Ok(SyncReport {
                project: s.id().to_string(),
                offline: true,
                warnings: vec![format!("{e:#} : pull abandonné, mémoire locale inchangée")],
                ..Default::default()
            })
        }
        r => r,
    }
}

fn run_locked(s: &Session, op: &SyncOp, opts: &Opts) -> Result<SyncReport> {
    let dry = opts.dry_run;
    let vault = s.open_vault(dry)?;
    let git = vault.git();
    if !dry {
        // A run interrupted between write_entries and commit (I-4).
        vault.discard_uncommitted()?;
    }
    let id = s.id();
    let mut state = ProjectState::load(&s.dirs, id)?;
    let adapters = s.adapters(opts)?;
    let ctx = s.ctx(dry);
    let mut report = SyncReport {
        project: id.to_string(),
        ..Default::default()
    };

    let sets = collect_all(&adapters, &ctx, &s.exclude, &mut report.warnings)?;
    let composed = compose(&state, &adapters, &sets);
    report.warnings.extend(composed.warnings);
    let mut local = composed.local;
    let markers = marker_slugs(&sets);
    let pushing = !matches!(op, SyncOp::Pull);

    if let SyncOp::Push {
        if_changed: true, ..
    } = op
        && markers.is_empty()
        && fingerprints(&local) == fingerprints(&state.base)
        && git.ahead_count()? == 0
    {
        report.nothing_to_do = true;
        return Ok(report);
    }

    let net = Net::new(&vault, &s.dirs, &s.cfg, !dry);
    if pushing {
        net.push_pending(&mut report)?;
    }
    if net.refresh(&mut report)? {
        // Pending commits dropped: our state was rewound with them (C-1).
        reload(s, &mut state, &adapters, &sets, &mut local, &mut report)?;
    }
    let mut merge_base = state.base.clone();

    let message = match op {
        SyncOp::Push { message, .. } => message.as_deref(),
        _ => None,
    };
    let mut attempt = 0;
    let (merged, mut new_base, conflicts, unreadable) = loop {
        attempt += 1;
        let r = merge_round(
            &vault,
            id,
            &merge_base,
            &local,
            &markers,
            &mut report.warnings,
        )?;
        if !pushing || !r.conflicts.is_empty() {
            // Nothing goes to the vault: the base is what the vault holds.
            break (r.merged, r.remote, r.conflicts, r.unreadable);
        }
        report.changed = count_changed(&r.merged, &r.remote, &r.unreadable);
        if report.changed > 0 && !dry {
            vault.write_entries(id, &s.project, &r.merged, &r.unreadable)?;
            let msg = commit_message(s, report.changed, message);
            if let Some(c) = git.commit_all(&msg)? {
                report.committed = Some(c);
            }
        }
        match net.push(&mut report)? {
            PushStep::Done => break (r.merged.clone(), r.merged, r.conflicts, r.unreadable),
            PushStep::Retry if attempt < MAX_PUSH_ATTEMPTS => {
                // Same rule as before the merge (R13): no rebase; the remote
                // moved, so our commit (and any older pending one) is dropped
                // and every touched project rewound to the fork point.
                if net.refresh(&mut report)? {
                    // The commit made above was dropped with the clone reset.
                    report.committed = None;
                    reload(s, &mut state, &adapters, &sets, &mut local, &mut report)?;
                    merge_base = state.base.clone();
                }
            }
            PushStep::Retry => bail!("push du coffre refusé {MAX_PUSH_ATTEMPTS} fois de suite"),
        }
    };
    // The vault holds no readable version of these: the base stays the one
    // the local side was compared against, so a later fix of the vault file
    // is merged, not taken blindly.
    for slug in &unreadable {
        copy_slug(&mut new_base, &merge_base, slug);
    }
    // `pull --agent`: agents not rendered still show their own pending edits,
    // made against the old base; keep that base for every slug not settled
    // in the vault so those edits are merged later, not replayed over it (I-5).
    let rendered_agent = |a: &dyn Adapter| opts.agent.as_ref().is_none_or(|n| n == a.name());
    if opts.agent.is_some() {
        let unsettled: Vec<String> = merged
            .keys()
            .chain(new_base.keys())
            .filter(|k| !same(merged.get(*k), new_base.get(*k)) || conflicts.contains(*k))
            .cloned()
            .collect();
        for slug in &unsettled {
            copy_slug(&mut new_base, &merge_base, slug);
        }
    }

    // A slug some rendered agent could not read is not rendered there: keep
    // the base its file was last compared against, so the fixed file is
    // merged with what changed meanwhile instead of overwriting it (C1).
    for (a, set) in adapters.iter().zip(&sets) {
        if rendered_agent(a.as_ref()) {
            for slug in &set.skipped {
                copy_slug(&mut new_base, &merge_base, slug);
            }
        }
    }

    for (a, set) in adapters
        .iter()
        .zip(&sets)
        .filter(|(a, _)| rendered_agent(a.as_ref()))
    {
        let rendered: BTreeMap<String, Entry>;
        let entries = if a.name() == "copilot" && !conflicts.is_empty() {
            rendered = merged
                .iter()
                .filter(|(k, _)| !conflicts.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            &rendered
        } else {
            &merged
        };
        let r = a.render_skipping(&ctx, entries, &set.skipped, &mut state, false)?;
        report.rendered.extend(r.written);
        report.rendered.extend(r.removed);
        for p in r.refused {
            report
                .warnings
                .push(format!("{} modifié à la main : non remplacé", p.display()));
        }
        for p in r.not_removed {
            report
                .warnings
                .push(format!("{} modifié à la main : non supprimé", p.display()));
        }
    }

    report.conflicts = conflicts.into_iter().collect();
    if !dry {
        let shown: Vec<&dyn Adapter> = adapters
            .iter()
            .filter(|a| rendered_agent(a.as_ref()))
            .map(|a| a.as_ref())
            .collect();
        update_seen(&mut state, &shown, &ctx, &s.exclude, &merged, &new_base)?;
        state.base = new_base;
        state.conflicts = report.conflicts.clone();
        state.vault_commit = git.head()?;
        state.save(&s.dirs, id)?;
    }
    if report.committed.is_none() && !report.pushed && report.rendered.is_empty() {
        report.nothing_to_do = report.conflicts.is_empty() && !report.pending;
    }
    Ok(report)
}

/// What each agent shows right after the sync (R9/R12). A slug whose merged
/// version is not in the new base (local edit not pushed yet, conflict) keeps
/// its previous fingerprint so the next run still sees it as a local change.
fn update_seen(
    state: &mut ProjectState,
    adapters: &[&dyn Adapter],
    ctx: &AgentCtx,
    exclude: &BTreeSet<String>,
    merged: &BTreeMap<String, Entry>,
    new_base: &BTreeMap<String, Entry>,
) -> Result<()> {
    for a in adapters {
        let set = collect_one(*a, ctx, exclude)?;
        let old = state.seen.remove(a.name()).unwrap_or_default();
        let slugs: BTreeSet<&String> = set.entries.keys().chain(old.keys()).collect();
        let mut seen = BTreeMap::new();
        for slug in slugs {
            if !same(merged.get(slug), new_base.get(slug)) {
                if let Some(fp) = old.get(slug) {
                    seen.insert(slug.clone(), fp.clone());
                }
            } else if let Some(e) = set.entries.get(slug)
                && !set.skipped.contains(slug)
            {
                seen.insert(slug.clone(), e.fingerprint());
            }
        }
        state.seen.insert(a.name().to_string(), seen);
    }
    Ok(())
}

/// Reloads the state rewound by `Net::refresh` and composes local again.
fn reload(
    s: &Session,
    state: &mut ProjectState,
    adapters: &[Box<dyn Adapter>],
    sets: &[EntrySet],
    local: &mut BTreeMap<String, Entry>,
    report: &mut SyncReport,
) -> Result<()> {
    *state = ProjectState::load(&s.dirs, s.id())?;
    let composed = compose(state, adapters, sets);
    report.warnings.extend(composed.warnings);
    *local = composed.local;
    Ok(())
}

/// `push --background`: re-runs this binary detached, output appended to
/// `<state>/last-push.log`.
pub fn spawn_background() -> Result<()> {
    let dirs = Dirs::resolve()?;
    dirs.ensure()?;
    let log_path = dirs.state.join("last-push.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("opening {}", log_path.display()))?;
    let args: Vec<_> = std::env::args_os()
        .skip(1)
        .filter(|a| a != "--background")
        .collect();
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW: survive the hook, no console.
        cmd.creation_flags(0x0000_0200 | 0x0800_0000);
    }
    cmd.spawn().context("starting background push")?;
    Ok(())
}
