#![allow(dead_code)]

use assert_cmd::Command;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

pub const ORIGIN_URL: &str = "https://github.com/Xi/App.git";

/// Isolated machine: HOME, COMB_HOME, a project repo, and a shared bare vault.
pub struct Sandbox {
    pub home: PathBuf,
    pub comb_home: PathBuf,
    pub vault_bare: PathBuf,
    pub project: PathBuf,
    pub git_config: PathBuf,
    _machine: TempDir,
    _vault: Arc<TempDir>,
}

fn run_git(dir: &Path, git_config: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", git_config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

impl Sandbox {
    pub fn new() -> Sandbox {
        let vault = Arc::new(TempDir::new().unwrap());
        let vault_bare = vault.path().join("vault.git");
        std::fs::create_dir(&vault_bare).unwrap();
        let sb = Self::machine(vault_bare, vault);
        run_git(
            &sb.vault_bare,
            &sb.git_config,
            &["init", "--bare", "-b", "main"],
        );
        sb
    }

    pub fn second_machine(&self) -> Sandbox {
        Self::machine(self.vault_bare.clone(), self._vault.clone())
    }

    fn machine(vault_bare: PathBuf, vault: Arc<TempDir>) -> Sandbox {
        let machine = TempDir::new().unwrap();
        let root = machine.path();
        let home = root.join("home");
        let comb_home = root.join("comb_home");
        let project = root.join("project");
        for d in [&home, &comb_home, &project] {
            std::fs::create_dir(d).unwrap();
        }
        let git_config = root.join("gitconfig");
        std::fs::write(
            &git_config,
            "[user]\n\tname = Comb Test\n\temail = comb@example.invalid\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        run_git(&project, &git_config, &["init"]);
        run_git(
            &project,
            &git_config,
            &["remote", "add", "origin", ORIGIN_URL],
        );
        Sandbox {
            home,
            comb_home,
            vault_bare,
            project,
            git_config,
            _machine: machine,
            _vault: vault,
        }
    }

    /// `comb` binary command with isolated environment, run from the project dir.
    pub fn comb(&self) -> Command {
        let mut cmd = Command::cargo_bin("comb").unwrap();
        cmd.current_dir(&self.project)
            .env("HOME", &self.home)
            .env("COMB_HOME", &self.comb_home)
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        cmd
    }

    /// Environment pairs to give to `comb::git::Git::with_env`.
    pub fn git_env(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("GIT_CONFIG_GLOBAL", self.git_config.clone()),
            ("GIT_CONFIG_NOSYSTEM", PathBuf::from("1")),
        ]
    }
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}
