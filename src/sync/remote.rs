//! Network side of a sync: pending pushes, fetch, reconciliation of the local
//! clone with the remote, push. A network failure switches to offline mode
//! (S11) instead of failing the run.

use super::SyncReport;
use crate::agents::adapters;
use crate::config::{ProjectConfig, UserConfig};
use crate::dirs::Dirs;
use crate::git::{Git, GitError, PushOutcome};
use crate::project::{Links, ProjectId};
use crate::state::ProjectState;
use crate::vault::Vault;
use anyhow::Result;

pub(super) enum PushStep {
    Done,
    /// Rejected: fetch, reconcile and merge again.
    Retry,
}

fn active_agent_names(
    links: &Links,
    pid: &ProjectId,
    cfg: &UserConfig,
) -> Result<Option<Vec<&'static str>>> {
    let Some((root, _)) = links.find_by_id(pid) else {
        return Ok(None);
    };
    let names = ProjectConfig::load(root)
        .ok()
        .and_then(|c| c.agents)
        .unwrap_or_else(|| cfg.agents.clone());
    // A broken project list must not block the run: use the user's agents.
    let list = adapters(&names, cfg).or_else(|_| adapters(&cfg.agents, cfg))?;
    Ok(Some(list.iter().map(|a| a.name()).collect()))
}

pub(super) struct Net<'a> {
    vault: &'a Vault,
    dirs: &'a Dirs,
    cfg: &'a UserConfig,
    /// False in dry-run: no network, no change to the clone.
    enabled: bool,
}

impl<'a> Net<'a> {
    pub fn new(vault: &'a Vault, dirs: &'a Dirs, cfg: &'a UserConfig, enabled: bool) -> Net<'a> {
        Net {
            vault,
            dirs,
            cfg,
            enabled,
        }
    }

    /// Local operations (never killed by the network timeout).
    fn git(&self) -> &Git {
        self.vault.git()
    }

    /// Network operations (bounded by the timeout).
    fn net(&self) -> &Git {
        self.vault.net()
    }

    fn go_offline(report: &mut SyncReport, e: GitError) {
        if !report.offline {
            report.offline = true;
            report.warnings.push(format!(
                "hors ligne : on continue sur le clone local du coffre ({e})"
            ));
        }
    }

    /// Pushes commits left by an earlier run (offline, crash) before anything else.
    pub fn push_pending(&self, report: &mut SyncReport) -> Result<()> {
        if !self.enabled || self.git().ahead_count()? == 0 {
            return Ok(());
        }
        match self.net().push() {
            Ok(PushOutcome::Pushed) => report.pushed = true,
            // Rejected: handled by `refresh` (entry-level re-merge).
            Ok(PushOutcome::Rejected | PushOutcome::NothingToPush) => {}
            Err(e) => Self::go_offline(report, e),
        }
        Ok(())
    }

    /// Fetches and brings the clone up to date. Returns true when local
    /// pending commits had to be dropped: the states of the projects they
    /// touched were rewound (see `reconcile`) and must be reloaded.
    pub fn refresh(&self, report: &mut SyncReport) -> Result<bool> {
        if !self.enabled || report.offline {
            return Ok(false);
        }
        if let Err(e) = self.net().fetch() {
            Self::go_offline(report, e);
            return Ok(false);
        }
        self.reconcile(report)
    }

    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.git()
            .run(&["merge-base", "--is-ancestor", a, b])
            .is_ok()
    }

    /// Pending local commits are never rebased (R13): they only ever reach
    /// the remote by fast-forward, so the merge base with the remote is always
    /// their original parent (the fork point). Local ahead and remote
    /// unchanged: nothing to do here, `push` fast-forwards. Both moved: every
    /// project whose entries the pending commits touched gets its base and
    /// seen fingerprints rewound to the fork point for those slugs, then the
    /// clone is reset to the remote; each project's next run re-detects the
    /// dropped content (still in its agents' files) as local changes and
    /// re-merges it entry by entry.
    fn reconcile(&self, report: &mut SyncReport) -> Result<bool> {
        let git = self.git();
        let Some(remote) = git.remote_head()? else {
            return Ok(false);
        };
        let Some(head) = git.head()? else {
            git.fast_forward()?;
            return Ok(false);
        };
        if head == remote || self.is_ancestor(&remote, &head) {
            return Ok(false);
        }
        if self.is_ancestor(&head, &remote) {
            git.fast_forward()?;
            return Ok(false);
        }
        let fork = git.run(&["merge-base", &head, &remote])?.trim().to_string();
        self.rewind_states(&fork, &head)?;
        git.run(&["reset", "--quiet", "--hard", &remote])?;
        report.warnings.push(
            "le commit local en attente divergeait du coffre : fusion refaite entrée par entrée"
                .into(),
        );
        Ok(true)
    }

    /// Agent names active for project `pid` on this machine (its `.comb.yaml`
    /// list, else the user's), or None when the project is not linked here.
    fn active_agents(&self, links: &Links, pid: &ProjectId) -> Result<Option<Vec<&'static str>>> {
        active_agent_names(links, pid, self.cfg)
    }

    /// For every entry touched between the fork point and `head`:
    /// state.base[slug] goes back to the fork-point version (removed if absent
    /// there). Seen fingerprints (hybrid rule, R13):
    /// - present at the fork point, absent at `head` (a pending deletion):
    ///   seen[agent][slug] = fp(fork) for EVERY active agent, so the agents'
    ///   silence is a deletion vote again;
    /// - otherwise: rewritten only for agents that had one (adding one could
    ///   turn an agent's silence into a deletion), removed if absent at fork.
    fn rewind_states(&self, fork: &str, head: &str) -> Result<()> {
        let links = Links::load(self.dirs)?;
        for (pid, slugs) in self.vault.entries_touched_between(fork, head)? {
            let at = self.vault.read_entries_at(&pid, fork)?;
            let now = self.vault.read_entries_at(&pid, head)?;
            let active = match self.active_agents(&links, &pid)? {
                Some(a) => a.into_iter().map(String::from).collect(),
                None => Vec::new(),
            };
            let mut st = ProjectState::load(self.dirs, &pid)?;
            for agent in &active {
                st.seen.entry(agent.clone()).or_default();
            }
            for slug in &slugs {
                // An unreadable fork-point version counts as absent.
                match at.entries.get(slug) {
                    Some(e) => {
                        st.base.insert(slug.clone(), e.clone());
                        let fp = e.fingerprint();
                        let deleted =
                            !now.entries.contains_key(slug) && !now.skipped.contains(slug);
                        for (agent, seen) in st.seen.iter_mut() {
                            if deleted && active.contains(agent) {
                                seen.insert(slug.clone(), fp.clone());
                            } else if let Some(v) = seen.get_mut(slug) {
                                *v = fp.clone();
                            }
                        }
                    }
                    None => {
                        st.base.remove(slug);
                        for seen in st.seen.values_mut() {
                            seen.remove(slug);
                        }
                    }
                }
            }
            st.save(self.dirs, &pid)?;
        }
        Ok(())
    }

    pub fn push(&self, report: &mut SyncReport) -> Result<PushStep> {
        if !self.enabled {
            return Ok(PushStep::Done);
        }
        if report.offline {
            report.pending = self.git().ahead_count()? > 0;
            return Ok(PushStep::Done);
        }
        match self.net().push() {
            Ok(PushOutcome::Pushed) => {
                report.pushed = true;
                Ok(PushStep::Done)
            }
            Ok(PushOutcome::NothingToPush) => Ok(PushStep::Done),
            Ok(PushOutcome::Rejected) => Ok(PushStep::Retry),
            Err(e) => {
                Self::go_offline(report, e);
                report.pending = self.git().ahead_count()? > 0;
                Ok(PushStep::Done)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::LinkedProject;

    #[test]
    fn unknown_agent_in_project_config_falls_back_to_user_agents() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".comb.yaml"), "agents: [nope]\n").unwrap();
        let pid = ProjectId::from_name("p");
        let mut links = Links::default();
        links.link(
            tmp.path(),
            LinkedProject {
                id: pid.clone(),
                name: "p".into(),
            },
        );
        let mut cfg = UserConfig::new("unused");
        cfg.agents = vec!["claude-code".into()];
        let got = active_agent_names(&links, &pid, &cfg).unwrap();
        assert_eq!(got, Some(vec!["claude-code"]));
        let other = ProjectId::from_name("other");
        assert_eq!(active_agent_names(&links, &other, &cfg).unwrap(), None);
    }
}
