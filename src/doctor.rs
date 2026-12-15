//! `comb doctor`: diagnostics. A failing check is a result, not an error.

use crate::agents::claude::{configured_memory_dir, memory_dir};
use crate::agents::copilot::{Mode, detect};
use crate::config::UserConfig;
use crate::dirs::Dirs;
use crate::git::Git;
use crate::project::find_repo_root;
use crate::state::ProjectState;
use crate::sync::{Opts, Session, network_timeout};
use crate::{codec, hooks};
use anyhow::Result;
use serde::Serialize;
use std::path::{Path, PathBuf};

const NOT_IN_REPO: &str = "pas dans un dépôt git";
const VSCODE_KEY: &str = "chat.copilot.memory.local.enabled";

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

fn check(name: &str, ok: bool, detail: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        ok,
        detail: detail.into(),
    }
}

pub fn print(checks: &[Check]) {
    for c in checks {
        println!("{} {} — {}", if c.ok { "✓" } else { "✗" }, c.name, c.detail);
    }
}

pub fn run(opts: &Opts) -> Result<Vec<Check>> {
    let mut out = Vec::new();
    out.push(git_present());

    let dirs = Dirs::resolve()?;
    let cfg = match UserConfig::load(&dirs) {
        Ok(Some(c)) => {
            out.push(check(
                "config utilisateur",
                true,
                dirs.config.join("config.yaml").display().to_string(),
            ));
            Some(c)
        }
        Ok(None) => {
            out.push(check(
                "config utilisateur",
                false,
                "absente : lancez `comb init --vault <url>`",
            ));
            None
        }
        Err(e) => {
            out.push(check("config utilisateur", false, format!("{e:#}")));
            None
        }
    };
    match &cfg {
        Some(c) => {
            out.push(vault_reachable(c, opts));
            out.push(encryption(&dirs));
        }
        None => {
            for n in ["coffre joignable", "chiffrement du coffre"] {
                out.push(check(n, false, "config absente"));
            }
        }
    }

    let session = Session::open(opts, false);
    let home = match &session {
        Ok(s) => Some(s.home.clone()),
        Err(_) => ::dirs::home_dir(),
    };
    let root = match &session {
        Ok(s) => Ok(s.root.clone()),
        Err(_) => std::env::current_dir()
            .map_err(anyhow::Error::from)
            .and_then(|c| find_repo_root(&c)),
    };
    match (&root, &home) {
        (Ok(root), Some(home)) => {
            project_checks(&mut out, root, home, session.as_ref().ok(), &dirs)
        }
        _ => {
            for n in [
                "mémoire Claude",
                "mode Copilot",
                "fichiers rendus non suivis par git",
                "conflits en attente",
            ] {
                out.push(check(n, false, NOT_IN_REPO));
            }
            if let Some(home) = &home {
                out.push(vscode_check(home));
            }
        }
    }
    if let Some(home) = &home {
        out.push(hooks_check(home));
    }
    Ok(out)
}

fn git_present() -> Check {
    match std::process::Command::new("git").arg("--version").output() {
        Ok(o) if o.status.success() => check(
            "git",
            true,
            String::from_utf8_lossy(&o.stdout).trim().to_string(),
        ),
        Ok(o) => check("git", false, format!("code {:?}", o.status.code())),
        Err(e) => check("git", false, format!("introuvable dans le PATH : {e}")),
    }
}

fn vault_reachable(cfg: &UserConfig, opts: &Opts) -> Check {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let git = Git::open(cwd).with_timeout(Some(network_timeout(opts)));
    match git.run(&["ls-remote", "--", &cfg.vault]) {
        Ok(_) => check("coffre joignable", true, cfg.vault.clone()),
        Err(e) => check("coffre joignable", false, format!("{}: {e}", cfg.vault)),
    }
}

fn encryption(dirs: &Dirs) -> Check {
    let name = "chiffrement du coffre";
    let file = dirs.data.join("vault/comb.vault.yaml");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return check(name, false, "coffre non cloné");
    };
    let enc = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text)
        .ok()
        .and_then(|v| v.get("encryption")?.as_str().map(String::from));
    match enc {
        Some(e) => match codec::codec_for(&e) {
            Ok(_) => check(name, true, e),
            Err(err) => check(name, false, format!("{err:#}")),
        },
        None => check(name, false, "comb.vault.yaml illisible"),
    }
}

fn project_checks(
    out: &mut Vec<Check>,
    root: &Path,
    home: &Path,
    s: Option<&Session>,
    dirs: &Dirs,
) {
    // Claude memory directory
    match memory_dir(home, root) {
        Ok(dir) => {
            let shared = configured_memory_dir(home).is_some();
            let mut detail = dir.display().to_string();
            if shared {
                detail.push_str(" (autoMemoryDirectory : partagé par tous les projets)");
            }
            if !dir.is_dir() {
                detail.push_str(" — introuvable");
            }
            out.push(check("mémoire Claude", dir.is_dir(), detail));
        }
        Err(e) => out.push(check("mémoire Claude", false, format!("{e:#}"))),
    }
    // Copilot
    let d = detect(root);
    let (mode, reason) = match d.mode {
        Mode::Store => ("Store", None),
        Mode::Fallback => ("Fallback", d.reason),
    };
    out.push(check(
        "mode Copilot",
        true,
        match reason {
            Some(r) => format!("{mode} ({r})"),
            None => mode.to_string(),
        },
    ));
    out.push(vscode_check(home));
    // state-based checks
    let state = s.map(|s| ProjectState::load(dirs, s.id()));
    match state {
        Some(Ok(st)) => {
            let git = Git::open(root);
            let tracked: Vec<String> = st
                .outputs
                .keys()
                .filter(|p| p.starts_with(root))
                .filter(|p| git.is_tracked(p).unwrap_or(false))
                .map(|p| p.display().to_string())
                .collect();
            out.push(if tracked.is_empty() {
                check(
                    "fichiers rendus non suivis par git",
                    true,
                    "aucun fichier rendu n'est suivi",
                )
            } else {
                check(
                    "fichiers rendus non suivis par git",
                    false,
                    format!("suivis par git : {}", tracked.join(", ")),
                )
            });
            out.push(if st.conflicts.is_empty() {
                check("conflits en attente", true, "aucun")
            } else {
                check("conflits en attente", false, st.conflicts.join(", "))
            });
        }
        Some(Err(e)) => {
            for n in ["fichiers rendus non suivis par git", "conflits en attente"] {
                out.push(check(n, false, format!("état illisible : {e:#}")));
            }
        }
        None => {
            for n in ["fichiers rendus non suivis par git", "conflits en attente"] {
                out.push(check(n, false, "projet non lié : lancez `comb link`"));
            }
        }
    }
}

fn vscode_settings_path(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Code/User/settings.json")
    } else {
        home.join(".config/Code/User/settings.json")
    }
}

fn vscode_check(home: &Path) -> Check {
    let name = "réglage VS Code Copilot";
    let path = vscode_settings_path(home);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return check(name, true, "non défini / introuvable");
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(&text)) else {
        return check(name, false, format!("{} illisible", path.display()));
    };
    match v.get(VSCODE_KEY).and_then(|v| v.as_bool()) {
        Some(true) => check(name, true, format!("{VSCODE_KEY} = true")),
        Some(false) => check(name, false, format!("{VSCODE_KEY} = false")),
        None => check(name, true, "non défini / introuvable"),
    }
}

/// JSONC → JSON: drops `//` and `/* */` comments and trailing commas.
fn strip_jsonc(text: &str) -> String {
    drop_trailing_commas(&drop_comments(text))
}

fn drop_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut in_str) = (0, false);
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

fn drop_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut in_str) = (0, false);
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
            if !matches!(next, Some('}' | ']')) {
                out.push(c);
            }
        } else {
            in_str = c == '"';
            out.push(c);
        }
        i += 1;
    }
    out
}

fn hooks_check(home: &Path) -> Check {
    match hooks::status(home) {
        Ok(s) if s.session_start && s.session_end => {
            check("hooks installés", true, "SessionStart et SessionEnd")
        }
        Ok(s) => check(
            "hooks installés",
            false,
            format!(
                "SessionStart : {}, SessionEnd : {} — `comb hooks install`",
                if s.session_start { "oui" } else { "non" },
                if s.session_end { "oui" } else { "non" }
            ),
        ),
        Err(e) => check("hooks installés", false, format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::strip_jsonc;

    #[test]
    fn strips_comments_and_trailing_commas() {
        let t = "{ // c\n \"a\": \"x//y,}\", /* b */ \"b\": [1, 2,], }";
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc(t)).unwrap();
        assert_eq!(v["a"], "x//y,}");
        assert_eq!(v["b"][1], 2);
    }
}
