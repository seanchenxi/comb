mod common;

use comb::agents::claude::memory_dir;
use comb::hooks;
use common::Sandbox;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const BIN: &str = "/opt/bin/comb";

fn settings(home: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap())
        .unwrap()
}

fn write_settings(home: &Path, v: &Value) {
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude/settings.json"),
        serde_json::to_string_pretty(v).unwrap(),
    )
    .unwrap();
}

fn commands(v: &Value, event: &str) -> Vec<String> {
    v["hooks"][event]
        .as_array()
        .map(|a| {
            a.iter()
                .flat_map(|g| g["hooks"].as_array().unwrap().iter())
                .map(|h| h["command"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn existing() -> Value {
    json!({
        "theme": "dark",
        "autoMemoryDirectory": "~/mem",
        "hooks": {
            "SessionStart": [ { "hooks": [ { "type": "command", "command": "echo hello" } ] } ],
            "PostToolUse": [ { "matcher": "Edit", "hooks": [ { "type": "command", "command": "fmt.sh" } ] } ]
        }
    })
}

#[test]
fn install_preserves_existing_settings_and_hooks() {
    let sb = Sandbox::new();
    write_settings(&sb.home, &existing());
    assert!(hooks::install(&sb.home, Path::new(BIN), false).unwrap());
    let v = settings(&sb.home);
    assert_eq!(v["theme"], "dark");
    assert_eq!(v["autoMemoryDirectory"], "~/mem");
    assert_eq!(
        v["hooks"]["PostToolUse"],
        existing()["hooks"]["PostToolUse"]
    );
    assert_eq!(
        commands(&v, "SessionStart"),
        ["echo hello", "/opt/bin/comb pull --quiet --timeout 3"]
    );
    assert_eq!(
        commands(&v, "SessionEnd"),
        ["/opt/bin/comb push --if-changed --background"]
    );
    // key order is kept
    let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["theme", "autoMemoryDirectory", "hooks"]);
}

#[test]
fn install_creates_settings_and_dry_run_writes_nothing() {
    let sb = Sandbox::new();
    assert!(hooks::install(&sb.home, Path::new(BIN), true).unwrap());
    assert!(!sb.home.join(".claude/settings.json").exists());
    assert!(hooks::install(&sb.home, Path::new(BIN), false).unwrap());
    let st = hooks::status(&sb.home).unwrap();
    assert!(st.session_start && st.session_end);
}

#[test]
fn install_is_idempotent() {
    let sb = Sandbox::new();
    write_settings(&sb.home, &existing());
    assert!(hooks::install(&sb.home, Path::new(BIN), false).unwrap());
    let first = std::fs::read(sb.home.join(".claude/settings.json")).unwrap();
    assert!(!hooks::install(&sb.home, Path::new(BIN), false).unwrap());
    assert_eq!(
        std::fs::read(sb.home.join(".claude/settings.json")).unwrap(),
        first
    );
    // a moved binary updates the command instead of adding a second hook
    assert!(hooks::install(&sb.home, Path::new("/new/comb"), false).unwrap());
    let v = settings(&sb.home);
    assert_eq!(
        commands(&v, "SessionEnd"),
        ["/new/comb push --if-changed --background"]
    );
    assert_eq!(commands(&v, "SessionStart").len(), 2);
}

#[test]
fn uninstall_removes_only_comb_hooks() {
    let sb = Sandbox::new();
    let mut v = existing();
    v["hooks"]["SessionEnd"] = json!([
        { "hooks": [ { "type": "command", "command": "/usr/bin/mycomb push --now" } ] }
    ]);
    write_settings(&sb.home, &v);
    hooks::install(&sb.home, Path::new(BIN), false).unwrap();
    assert!(hooks::uninstall(&sb.home, false).unwrap());
    let after = settings(&sb.home);
    assert_eq!(commands(&after, "SessionStart"), ["echo hello"]);
    assert_eq!(
        commands(&after, "SessionEnd"),
        ["/usr/bin/mycomb push --now"]
    );
    assert_eq!(after["hooks"]["PostToolUse"], v["hooks"]["PostToolUse"]);
    assert_eq!(after["theme"], "dark");
    assert!(!hooks::uninstall(&sb.home, false).unwrap());

    // nothing but comb: the empty `hooks` key goes away
    let sb2 = Sandbox::new();
    hooks::install(&sb2.home, Path::new(BIN), false).unwrap();
    hooks::uninstall(&sb2.home, false).unwrap();
    assert!(settings(&sb2.home).get("hooks").is_none());
}

#[test]
fn hooks_cli_install_status_uninstall() {
    let sb = Sandbox::new();
    let out = |a: &str| {
        let o = sb.comb().args(["hooks", a]).assert().success();
        String::from_utf8(o.get_output().stdout.clone()).unwrap()
    };
    assert!(out("status").contains("non installé"));
    out("install");
    let s = out("status");
    assert!(!s.contains("non installé"), "{s}");
    let v = settings(&sb.home);
    let c = &commands(&v, "SessionStart")[0];
    assert!(c.ends_with("comb pull --quiet --timeout 3"), "{c}");
    out("uninstall");
    assert!(out("status").contains("non installé"));
}

fn init(sb: &Sandbox) {
    sb.comb()
        .args(["init", "--vault"])
        .arg(&sb.vault_bare)
        .assert()
        .success();
}

fn mem_file(sb: &Sandbox, slug: &str) -> PathBuf {
    memory_dir(&sb.home, &sb.project)
        .unwrap()
        .join(format!("{slug}.md"))
}

fn write_mem(sb: &Sandbox, slug: &str, body: &str) {
    let p = mem_file(sb, slug);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(
        p,
        format!("---\nname: {slug}\ndescription: about {slug}\ntype: project\n---\n{body}"),
    )
    .unwrap();
}

#[test]
fn quiet_errors_exit_zero() {
    let sb = Sandbox::new();
    // not initialised: an error without --quiet…
    sb.comb().arg("pull").assert().code(1);
    // …is a warning on stderr with --quiet
    let o = sb.comb().args(["pull", "--quiet"]).assert().success();
    let err = String::from_utf8_lossy(&o.get_output().stderr).into_owned();
    assert!(err.starts_with("comb: "), "{err}");
}

#[test]
fn render_works_offline() {
    let sb = Sandbox::new();
    init(&sb);
    write_mem(&sb, "alpha", "alpha body\n");
    write_mem(&sb, "beta", "beta body\n");
    sb.comb().arg("sync").assert().success();
    let alpha = std::fs::read_to_string(mem_file(&sb, "alpha")).unwrap();

    // vault gone, a file deleted, another edited by hand
    std::fs::remove_dir_all(&sb.vault_bare).unwrap();
    std::fs::remove_file(mem_file(&sb, "alpha")).unwrap();
    std::fs::write(
        mem_file(&sb, "beta"),
        "---\nname: beta\ndescription: d\ntype: project\n---\nmine\n",
    )
    .unwrap();

    sb.comb().arg("render").assert().success();
    assert_eq!(
        std::fs::read_to_string(mem_file(&sb, "alpha")).unwrap(),
        alpha
    );
    assert!(
        std::fs::read_to_string(mem_file(&sb, "beta"))
            .unwrap()
            .contains("mine"),
        "hand edit must survive render"
    );
    // the pending hand edit is still seen as a local change afterwards
    let st = sb.comb().args(["status", "--json"]).assert().success();
    let out = String::from_utf8_lossy(&st.get_output().stdout).into_owned();
    assert!(out.contains("beta"), "{out}");

    // --force overwrites it
    sb.comb().args(["render", "--force"]).assert().success();
    assert!(
        !std::fs::read_to_string(mem_file(&sb, "beta"))
            .unwrap()
            .contains("mine")
    );
    // unknown agent is an error
    sb.comb().args(["render", "nope"]).assert().failure();
}

#[cfg(unix)]
fn real_git() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|d| d.join("git"))
        .find(|p| p.is_file())
        .expect("git on PATH")
}

#[cfg(unix)]
#[test]
fn pull_hook_times_out_gracefully() {
    use std::time::{Duration, Instant};
    let sb = Sandbox::new();
    init(&sb);
    write_mem(&sb, "alpha", "alpha body\n");
    sb.comb().arg("sync").assert().success();
    let before = std::fs::read_to_string(mem_file(&sb, "alpha")).unwrap();

    let shim_dir = tempfile::tempdir().unwrap();
    let shim = shim_dir.path().join("git");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in fetch|push|ls-remote|clone) sleep 30; exit 0;; esac; done\nexec {} \"$@\"\n",
            real_git().display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut path = std::ffi::OsString::from(shim_dir.path());
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());

    let start = Instant::now();
    sb.comb()
        .env("PATH", path)
        .args(["pull", "--quiet", "--timeout", "3"])
        .assert()
        .success();
    assert!(
        start.elapsed() <= Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(
        std::fs::read_to_string(mem_file(&sb, "alpha")).unwrap(),
        before
    );
}

#[test]
fn quiet_pull_with_conflicts_exits_zero() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();
    write_mem(&a, "style", "Use spaces.\n");
    a.comb().arg("push").assert().success();
    write_mem(&b, "style", "Use two tabs.\n");
    b.comb().arg("push").assert().code(2);

    b.comb().arg("pull").assert().code(2);
    let o = b.comb().args(["pull", "--quiet"]).assert().success();
    let err = String::from_utf8_lossy(&o.get_output().stderr).into_owned();
    assert!(err.contains("conflit"), "{err}");
}

#[test]
fn background_push_failure_exits_zero() {
    let sb = Sandbox::new();
    init(&sb);
    // a directory where the log file should be: opening it fails
    std::fs::create_dir_all(sb.comb_home.join("state/last-push.log")).unwrap();
    let o = sb
        .comb()
        .args(["push", "--if-changed", "--background"])
        .assert()
        .success();
    let err = String::from_utf8_lossy(&o.get_output().stderr).into_owned();
    assert!(err.starts_with("comb: "), "{err}");
}

#[cfg(unix)]
#[test]
fn install_and_uninstall_keep_a_symlinked_settings_file() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let dotfiles = tmp.path().join("dotfiles");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(&dotfiles).unwrap();
    let real = dotfiles.join("settings.json");
    std::fs::write(&real, serde_json::to_string_pretty(&existing()).unwrap()).unwrap();
    let link = home.join(".claude/settings.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    assert!(hooks::install(&home, Path::new(BIN), false).unwrap());
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
    let has_comb = |v: &Value| {
        commands(v, "SessionStart")
            .iter()
            .any(|c| c.starts_with(BIN))
    };
    assert!(has_comb(&v), "{v}");
    assert_eq!(v["theme"], "dark");

    assert!(hooks::uninstall(&home, false).unwrap());
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
    assert!(!has_comb(&v), "{v}");
}
