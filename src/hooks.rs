//! Installation of the Claude Code hooks in `~/.claude/settings.json`.

use crate::fsutil::write_atomic;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const START: (&str, &str, &str) = ("SessionStart", "pull", "pull --quiet --timeout 3");
const END: (&str, &str, &str) = ("SessionEnd", "push", "push --if-changed --background");

#[derive(Debug, Clone, Serialize)]
pub struct HooksStatus {
    pub settings: PathBuf,
    pub session_start: bool,
    pub session_end: bool,
}

pub fn settings_path(home: &Path) -> PathBuf {
    home.join(".claude/settings.json")
}

fn load(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Ok(Value::Object(Map::new())),
        Ok(t) => {
            let v: Value = serde_json::from_str(&t)
                .with_context(|| format!("{} n'est pas du JSON valide", path.display()))?;
            if !v.is_object() {
                bail!("{} n'est pas un objet JSON", path.display());
            }
            Ok(v)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Writes through a symlinked settings file (dotfiles repo): the atomic
/// rename happens next to the real file, the link stays a link.
fn save(path: &Path, v: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(v)?;
    text.push('\n');
    let target = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => path
            .canonicalize()
            .with_context(|| format!("resolving {}", path.display()))?,
        _ => path.to_path_buf(),
    };
    write_atomic(&target, text.as_bytes())
}

/// First word of a shell command, honouring a leading quote.
fn first_token(cmd: &str) -> &str {
    let cmd = cmd.trim_start();
    match cmd.chars().next() {
        Some(q @ ('"' | '\'')) => cmd[1..].split(q).next().unwrap_or(""),
        _ => cmd.split_whitespace().next().unwrap_or(""),
    }
}

/// A comb hook: the command runs a binary named `comb` with this subcommand.
fn is_comb_command(cmd: &str, sub: &str) -> bool {
    let name = Path::new(first_token(cmd)).file_name();
    name.is_some_and(|n| n == "comb")
        && format!("{} ", cmd.trim_end()).contains(&format!(" {sub} "))
}

fn command_of(bin: &Path, args: &str) -> String {
    let b = bin.to_string_lossy();
    if b.contains(char::is_whitespace) {
        format!("\"{b}\" {args}")
    } else {
        format!("{b} {args}")
    }
}

/// Every hook command object of an event that is a comb hook for `sub`.
fn comb_hooks<'a>(settings: &'a mut Value, event: &str, sub: &str) -> Vec<&'a mut Value> {
    let Some(groups) = settings
        .get_mut("hooks")
        .and_then(|h| h.get_mut(event))
        .and_then(Value::as_array_mut)
    else {
        return Vec::new();
    };
    groups
        .iter_mut()
        .filter_map(|g| g.get_mut("hooks").and_then(Value::as_array_mut))
        .flatten()
        .filter(|h| {
            h.get("command")
                .and_then(Value::as_str)
                .is_some_and(|c| is_comb_command(c, sub))
        })
        .collect()
}

/// Merges the two comb hooks into the settings; `true` when something changed.
pub fn install(home: &Path, comb_bin: &Path, dry_run: bool) -> Result<bool> {
    let path = settings_path(home);
    let mut settings = load(&path)?;
    let mut changed = false;
    for (event, sub, args) in [START, END] {
        let command = command_of(comb_bin, args);
        let existing = comb_hooks(&mut settings, event, sub);
        if existing.is_empty() {
            let hooks = settings
                .as_object_mut()
                .expect("object")
                .entry("hooks")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("`hooks` n'est pas un objet dans settings.json")?;
            hooks
                .entry(event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .with_context(|| format!("`hooks.{event}` n'est pas une liste"))?
                .push(json!({ "hooks": [ { "type": "command", "command": command } ] }));
            changed = true;
        } else {
            for h in existing {
                if h["command"].as_str() != Some(&command) {
                    h["command"] = Value::String(command.clone());
                    changed = true;
                }
            }
        }
    }
    if changed && !dry_run {
        save(&path, &settings)?;
    }
    Ok(changed)
}

/// Removes only comb's hooks (and the groups/keys they leave empty).
pub fn uninstall(home: &Path, dry_run: bool) -> Result<bool> {
    let path = settings_path(home);
    let mut settings = load(&path)?;
    let mut changed = false;
    for (event, sub, _) in [START, END] {
        let Some(groups) = settings
            .get_mut("hooks")
            .and_then(|h| h.get_mut(event))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        let mut event_changed = false;
        for g in groups.iter_mut() {
            if let Some(list) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = list.len();
                list.retain(|h| {
                    !h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| is_comb_command(c, sub))
                });
                event_changed |= list.len() != before;
            }
        }
        if event_changed {
            changed = true;
            groups.retain(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|l| !l.is_empty())
            });
            if groups.is_empty() {
                settings["hooks"].as_object_mut().map(|h| h.remove(event));
            }
        }
    }
    if changed {
        if settings["hooks"].as_object().is_some_and(Map::is_empty) {
            settings.as_object_mut().expect("object").remove("hooks");
        }
        if !dry_run {
            save(&path, &settings)?;
        }
    }
    Ok(changed)
}

pub fn status(home: &Path) -> Result<HooksStatus> {
    let path = settings_path(home);
    let mut settings = load(&path)?;
    Ok(HooksStatus {
        session_start: !comb_hooks(&mut settings, START.0, START.1).is_empty(),
        session_end: !comb_hooks(&mut settings, END.0, END.1).is_empty(),
        settings: path,
    })
}

pub fn print_status(s: &HooksStatus) {
    let word = |b: bool| if b { "installé" } else { "non installé" };
    println!("{} :", s.settings.display());
    println!("  SessionStart : {}", word(s.session_start));
    println!("  SessionEnd   : {}", word(s.session_end));
}
