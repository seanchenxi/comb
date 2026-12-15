//! `comb render`: render `state.base` into the agents' files, no network.

use super::{Opts, Session, collect_all, compose, same};
use crate::agents::Adapter;
use crate::entry::Entry;
use crate::state::ProjectState;
use anyhow::{Result, bail};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize)]
pub struct RenderOut {
    pub project: String,
    pub rendered: Vec<PathBuf>,
    pub refused: Vec<PathBuf>,
    /// Slugs with a local edit not pushed yet, left as they are (no `--force`).
    pub kept: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn run(opts: &Opts, force: bool) -> Result<RenderOut> {
    let s = Session::open(opts, !opts.dry_run)?;
    s.locked(opts.dry_run, super::LOCK_WAIT, || {
        run_locked(&s, opts, force)
    })
}

fn run_locked(s: &Session, opts: &Opts, force: bool) -> Result<RenderOut> {
    let dry = opts.dry_run;
    let mut state = ProjectState::load(&s.dirs, s.id())?;
    let adapters = s.adapters(opts)?;
    if let Some(a) = &opts.agent
        && !adapters.iter().any(|x| x.name() == a)
    {
        bail!("agent inconnu : {a}");
    }
    let ctx = s.ctx(dry);
    let mut out = RenderOut {
        project: s.id().to_string(),
        ..Default::default()
    };
    let conflicts: BTreeSet<String> = state.conflicts.iter().cloned().collect();
    let shown: Vec<&dyn Adapter> = adapters
        .iter()
        .filter(|a| opts.agent.as_ref().is_none_or(|n| n == a.name()))
        .map(|a| a.as_ref())
        .collect();
    let base = state.base.clone();
    // Without --force a local edit not pushed yet is never overwritten: it
    // is what gets rendered for its slug. Deleted files come back.
    let mut wanted = base.clone();
    // Even with --force, a file comb could not read is never replaced (C1).
    let sets = collect_all(&adapters, &ctx, &s.exclude, &mut out.warnings)?;
    if !force {
        for (slug, e) in compose(&state, &adapters, &sets).local {
            if !same(Some(&e), base.get(&slug)) {
                wanted.insert(slug.clone(), e);
                out.kept.push(slug);
            }
        }
    }
    for a in &shown {
        let skipped = adapters
            .iter()
            .zip(&sets)
            .find(|(x, _)| x.name() == a.name())
            .map(|(_, set)| set.skipped.clone())
            .unwrap_or_default();
        let entries: BTreeMap<String, Entry> = wanted
            .iter()
            .filter(|(k, _)| a.name() != "copilot" || !conflicts.contains(*k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let r = a.render_skipping(&ctx, &entries, &skipped, &mut state, force)?;
        out.rendered.extend(r.written);
        out.rendered.extend(r.removed);
        for p in r.refused {
            out.warnings
                .push(format!("{} modifié à la main : non remplacé", p.display()));
            out.refused.push(p);
        }
        for p in r.not_removed {
            out.warnings
                .push(format!("{} modifié à la main : non supprimé", p.display()));
            out.refused.push(p);
        }
    }
    if !dry {
        update_seen(
            &mut state,
            &shown,
            &s.ctx(false),
            &s.exclude,
            &base,
            &conflicts,
        )?;
        state.save(&s.dirs, s.id())?;
    }
    Ok(out)
}

/// An agent now shows what base says for a slug: record it. Anything else
/// (hand edit kept, refused file, conflict) keeps its previous record so the
/// next sync still sees it as a local change.
fn update_seen(
    state: &mut ProjectState,
    adapters: &[&dyn Adapter],
    ctx: &crate::agents::AgentCtx,
    exclude: &BTreeSet<String>,
    base: &BTreeMap<String, Entry>,
    conflicts: &BTreeSet<String>,
) -> Result<()> {
    for a in adapters {
        let set = super::collect_one(*a, ctx, exclude)?;
        let old = state.seen.remove(a.name()).unwrap_or_default();
        let mut seen = BTreeMap::new();
        for slug in set.entries.keys().chain(old.keys()) {
            let shows_base = set.entries.get(slug).is_some_and(|e| {
                !set.skipped.contains(slug)
                    && !conflicts.contains(slug)
                    && same(Some(e), base.get(slug))
            });
            if shows_base {
                seen.insert(slug.clone(), set.entries[slug].fingerprint());
            } else if let Some(fp) = old.get(slug) {
                seen.insert(slug.clone(), fp.clone());
            }
        }
        state.seen.insert(a.name().to_string(), seen);
    }
    Ok(())
}
