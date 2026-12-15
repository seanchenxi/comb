//! Agent table and the adapter trait (`collect` / `render`).

pub mod claude;
pub mod copilot;

use crate::config::UserConfig;
use crate::entry::{Entry, EntrySet};
use crate::project::ProjectId;
use crate::state::ProjectState;
use anyhow::{Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub struct AgentCtx {
    pub home: PathBuf,
    pub repo_root: PathBuf,
    pub project: ProjectId,
    pub dry_run: bool,
    /// True when `project` is the `_global` project.
    pub global: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RenderReport {
    pub written: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    /// Files comb would have overwritten but that changed since it wrote them.
    pub refused: Vec<PathBuf>,
    /// Files comb would have removed but that changed since it wrote them.
    pub not_removed: Vec<PathBuf>,
}

pub trait Adapter {
    fn name(&self) -> &'static str;
    /// False when the agent stores only the body: frontmatter then comes from base (R9).
    fn carries_meta(&self) -> bool {
        true
    }
    fn collect(&self, ctx: &AgentCtx) -> Result<EntrySet>;
    /// Renders `entries`; the files of `skipped` slugs (what `collect` saw
    /// but could not read, or excluded ones) are never written nor removed
    /// (R10/R11: unknown is not deleted).
    fn render_skipping(
        &self,
        ctx: &AgentCtx,
        entries: &BTreeMap<String, Entry>,
        skipped: &BTreeSet<String>,
        state: &mut ProjectState,
        force: bool,
    ) -> Result<RenderReport>;
    /// `render_skipping` with nothing skipped.
    fn render(
        &self,
        ctx: &AgentCtx,
        entries: &BTreeMap<String, Entry>,
        state: &mut ProjectState,
        force: bool,
    ) -> Result<RenderReport> {
        self.render_skipping(ctx, entries, &BTreeSet::new(), state, force)
    }
}

/// Looks up the adapters for the given agent names; an unknown name is an error.
pub fn adapters(names: &[String], cfg: &UserConfig) -> Result<Vec<Box<dyn Adapter>>> {
    names
        .iter()
        .map(|n| -> Result<Box<dyn Adapter>> {
            match n.as_str() {
                "claude-code" => Ok(Box::new(claude::ClaudeAdapter)),
                "copilot" => Ok(Box::new(copilot::CopilotAdapter {
                    write_store: cfg.copilot_write_store,
                })),
                other => bail!("unknown agent '{other}' (known: claude-code, copilot)"),
            }
        })
        .collect()
}
