use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};

/// Racines config / state / data de comb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    pub config: PathBuf,
    pub state: PathBuf,
    pub data: PathBuf,
}

impl Dirs {
    /// Lit `COMB_HOME` puis délègue à `from_root`.
    pub fn resolve() -> Result<Dirs> {
        Self::resolve_with(|k| std::env::var_os(k))
    }

    /// Comme `resolve`, avec une source d'environnement injectable (tests sans `set_var`).
    pub fn resolve_with(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Result<Dirs> {
        Self::from_root(get("COMB_HOME").map(PathBuf::from))
    }

    /// `Some(root)` : `root/{config,state,data}` ; `None` : dossiers XDG de l'utilisateur.
    pub fn from_root(root: Option<PathBuf>) -> Result<Dirs> {
        if let Some(root) = root {
            return Ok(Dirs {
                config: root.join("config"),
                state: root.join("state"),
                data: root.join("data"),
            });
        }
        let config = dirs::config_dir().ok_or_else(|| anyhow!("no config directory"))?;
        let data = dirs::data_dir().ok_or_else(|| anyhow!("no data directory"))?;
        let state = dirs::state_dir().unwrap_or_else(|| data.clone());
        Ok(Dirs {
            config: config.join("comb"),
            state: state.join("comb"),
            data: data.join("comb"),
        })
    }

    /// Crée les trois répertoires en 0700.
    pub fn ensure(&self) -> Result<()> {
        for d in [&self.config, &self.state, &self.data] {
            create_private(d)?;
        }
        Ok(())
    }
}

fn create_private(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod {}", dir.display()))?;
    }
    Ok(())
}
