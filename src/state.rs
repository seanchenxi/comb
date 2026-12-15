//! Per-project local state (`<state>/projects/<id>.json`).

use crate::dirs::Dirs;
use crate::entry::Entry;
use crate::fsutil::write_atomic;
use crate::project::ProjectId;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectState {
    pub vault_commit: Option<String>,
    /// Entries as of the last sync (3-way merge base).
    pub base: BTreeMap<String, Entry>,
    /// Rendered output file -> fingerprint of what comb wrote.
    pub outputs: BTreeMap<PathBuf, String>,
    pub conflicts: Vec<String>,
    /// Agent -> slug -> fingerprint of what that agent showed right after the
    /// last sync (R9).
    pub seen: BTreeMap<String, BTreeMap<String, String>>,
}

/// On-disk form: base entries are stored as canonical text.
#[derive(Serialize, Deserialize, Default)]
struct Stored {
    #[serde(default)]
    vault_commit: Option<String>,
    #[serde(default)]
    base: BTreeMap<String, String>,
    #[serde(default)]
    outputs: BTreeMap<PathBuf, String>,
    #[serde(default)]
    conflicts: Vec<String>,
    #[serde(default)]
    seen: BTreeMap<String, BTreeMap<String, String>>,
}

impl ProjectState {
    fn path(dirs: &Dirs, id: &ProjectId) -> PathBuf {
        dirs.state.join("projects").join(format!("{id}.json"))
    }

    pub fn load(dirs: &Dirs, id: &ProjectId) -> Result<ProjectState> {
        let path = Self::path(dirs, id);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProjectState::default());
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let st: Stored =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let base = st
            .base
            .into_iter()
            .map(|(slug, text)| Entry::parse(&slug, &text, "unknown").map(|e| (slug, e)))
            .collect::<Result<_>>()?;
        Ok(ProjectState {
            vault_commit: st.vault_commit,
            base,
            outputs: st.outputs,
            conflicts: st.conflicts,
            seen: st.seen,
        })
    }

    pub fn save(&self, dirs: &Dirs, id: &ProjectId) -> Result<()> {
        let dir = dirs.state.join("projects");
        if !dir.exists() {
            create_private(&dir)?;
        }
        let st = Stored {
            vault_commit: self.vault_commit.clone(),
            base: self
                .base
                .iter()
                .map(|(k, e)| (k.clone(), e.to_text()))
                .collect(),
            outputs: self.outputs.clone(),
            conflicts: self.conflicts.clone(),
            seen: self.seen.clone(),
        };
        write_atomic(
            &Self::path(dirs, id),
            serde_json::to_string_pretty(&st)?.as_bytes(),
        )
    }
}

/// The vault was replaced by another one: every project forgets what it
/// knew of the old vault (base, seen, conflicts, vault commit) so that the
/// new vault's content is merged as new, never read as deletions. What comb
/// wrote on disk (`outputs`) is kept. Returns the number of projects reset.
pub fn reset_all_for_new_vault(dirs: &Dirs) -> Result<usize> {
    let dir = dirs.state.join("projects");
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut n = 0;
    for item in rd {
        let path = item?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let outputs = serde_json::from_str::<Stored>(&text)
            .map(|st| st.outputs)
            .unwrap_or_default();
        let st = Stored {
            outputs,
            ..Default::default()
        };
        write_atomic(&path, serde_json::to_string_pretty(&st)?.as_bytes())?;
        n += 1;
    }
    Ok(n)
}

fn create_private(dir: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Entry;

    #[test]
    fn state_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::from_root(Some(tmp.path().join("h"))).unwrap();
        let id = ProjectId::from_name("app");
        assert_eq!(
            ProjectState::load(&dirs, &id).unwrap(),
            ProjectState::default()
        );
        let mut st = ProjectState {
            vault_commit: Some("abc".into()),
            conflicts: vec!["x".into()],
            ..Default::default()
        };
        st.seen
            .entry("copilot".into())
            .or_default()
            .insert("a".into(), "fp-a".into());
        let e = Entry::parse(
            "a",
            "---\nname: A\nupdated: 2026-01-01T00:00:00Z\n---\nbody\n",
            "m",
        )
        .unwrap();
        st.base.insert("a".into(), e);
        st.outputs
            .insert(PathBuf::from("/p/CLAUDE.local.md"), "fp".into());
        st.save(&dirs, &id).unwrap();
        assert_eq!(ProjectState::load(&dirs, &id).unwrap(), st);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(dirs.state.join("projects")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn state_without_seen_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::from_root(Some(tmp.path().join("h"))).unwrap();
        let id = ProjectId::from_name("app");
        let dir = dirs.state.join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.json")), r#"{"vault_commit":"c"}"#).unwrap();
        let st = ProjectState::load(&dirs, &id).unwrap();
        assert_eq!(st.vault_commit.as_deref(), Some("c"));
        assert!(st.seen.is_empty());
    }
}
