use crate::dirs::Dirs;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoConfig {
    pub pull_on_start: bool,
    pub push_on_change: bool,
}

impl Default for AutoConfig {
    fn default() -> Self {
        AutoConfig {
            pull_on_start: true,
            push_on_change: true,
        }
    }
}

fn default_agents() -> Vec<String> {
    vec!["claude-code".into(), "copilot".into()]
}

fn default_machine() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    pub vault: String,
    #[serde(default = "default_agents")]
    pub agents: Vec<String>,
    #[serde(default)]
    pub auto: AutoConfig,
    #[serde(default = "default_machine")]
    pub machine: String,
    /// Write comb entries as lines of Copilot's local store (ruling R2: off
    /// until Copilot is known to tolerate the extra `comb_*` keys).
    #[serde(default)]
    pub copilot_write_store: bool,
}

impl UserConfig {
    pub fn new(vault: impl Into<String>) -> Self {
        UserConfig {
            vault: vault.into(),
            agents: default_agents(),
            auto: AutoConfig::default(),
            machine: default_machine(),
            copilot_write_store: false,
        }
    }

    fn path(dirs: &Dirs) -> std::path::PathBuf {
        dirs.config.join("config.yaml")
    }

    pub fn load(dirs: &Dirs) -> Result<Option<UserConfig>> {
        let path = Self::path(dirs);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(
                serde_yaml_ng::from_str(&text)
                    .with_context(|| format!("parsing {}", path.display()))?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Écriture atomique : fichier temporaire dans le même répertoire puis `rename`.
    pub fn save(&self, dirs: &Dirs) -> Result<()> {
        let path = Self::path(dirs);
        crate::fsutil::write_atomic(&path, serde_yaml_ng::to_string(self)?.as_bytes())
    }
}

/// Configuration `.comb.yaml` du projet : données seulement, aucune commande.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub agents: Option<Vec<String>>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl ProjectConfig {
    pub fn load(repo_root: &Path) -> Result<ProjectConfig> {
        let path = repo_root.join(".comb.yaml");
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_yaml_ng::from_str(&text)
                .with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProjectConfig::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dirs_in(root: &Path) -> Dirs {
        Dirs::from_root(Some(root.to_path_buf())).unwrap()
    }

    #[test]
    fn comb_home_overrides_all_roots() {
        let d = Dirs::from_root(Some(PathBuf::from("/x"))).unwrap();
        assert_eq!(d.config, PathBuf::from("/x/config"));
        assert_eq!(d.state, PathBuf::from("/x/state"));
        assert_eq!(d.data, PathBuf::from("/x/data"));
        let r = Dirs::resolve_with(|k| (k == "COMB_HOME").then(|| "/y".into())).unwrap();
        assert_eq!(r.config, PathBuf::from("/y/config"));
    }

    #[test]
    fn config_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs_in(tmp.path());
        let mut c = UserConfig::new("git@example.com:me/vault.git");
        c.machine = "box".into();
        c.auto.push_on_change = false;
        c.save(&d).unwrap();
        assert_eq!(UserConfig::load(&d).unwrap(), Some(c));
        let minimal = "vault: v\n";
        std::fs::write(d.config.join("config.yaml"), minimal).unwrap();
        let l = UserConfig::load(&d).unwrap().unwrap();
        assert_eq!(l.agents, vec!["claude-code", "copilot"]);
        assert!(l.auto.pull_on_start && l.auto.push_on_change);
        assert!(!l.machine.is_empty());
        assert!(!l.copilot_write_store);
        std::fs::write(
            d.config.join("config.yaml"),
            "vault: v\ncopilot_write_store: true\n",
        )
        .unwrap();
        assert!(UserConfig::load(&d).unwrap().unwrap().copilot_write_store);
    }

    #[test]
    fn missing_config_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(UserConfig::load(&dirs_in(tmp.path())).unwrap(), None);
    }

    #[test]
    fn project_config_rejects_unknown_keys() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            ProjectConfig::load(tmp.path()).unwrap(),
            ProjectConfig::default()
        );
        std::fs::write(tmp.path().join(".comb.yaml"), "name: p\nexclude: [a]\n").unwrap();
        let p = ProjectConfig::load(tmp.path()).unwrap();
        assert_eq!(p.name.as_deref(), Some("p"));
        assert_eq!(p.exclude, vec!["a"]);
        std::fs::write(tmp.path().join(".comb.yaml"), "name: p\ncommand: rm -rf\n").unwrap();
        assert!(ProjectConfig::load(tmp.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn state_dir_is_0700() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs_in(&tmp.path().join("h"));
        d.ensure().unwrap();
        for p in [&d.config, &d.state, &d.data] {
            assert_eq!(
                std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }
}
