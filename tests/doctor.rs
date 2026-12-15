mod common;

use comb::agents::claude::memory_dir;
use common::Sandbox;
use serde_json::Value;

fn init(sb: &Sandbox) {
    sb.comb()
        .args(["init", "--vault"])
        .arg(&sb.vault_bare)
        .assert()
        .success();
}

fn doctor(cmd: &mut assert_cmd::Command) -> Vec<Value> {
    let o = cmd.args(["doctor", "--json"]).assert().success();
    serde_json::from_slice(&o.get_output().stdout).unwrap()
}

fn find<'a>(checks: &'a [Value], name: &str) -> &'a Value {
    checks
        .iter()
        .find(|c| c["name"].as_str().unwrap().contains(name))
        .unwrap_or_else(|| panic!("no check {name} in {checks:?}"))
}

#[test]
fn doctor_reports_tracked_render_file() {
    let sb = Sandbox::new();
    init(&sb);
    let dir = memory_dir(&sb.home, &sb.project).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("alpha.md"),
        "---\nname: alpha\ndescription: d\ntype: feedback\n---\nbody\n",
    )
    .unwrap();
    sb.comb().arg("sync").assert().success();
    let rendered = sb
        .project
        .join(".github/instructions/comb-memory.instructions.md");
    assert!(rendered.exists(), "copilot fallback file not rendered");

    let checks = doctor(&mut sb.comb());
    for name in [
        "git",
        "config",
        "coffre joignable",
        "chiffrement",
        "Claude",
        "Copilot",
        "hooks",
        "conflits",
    ] {
        find(&checks, name);
    }
    assert_eq!(find(&checks, "chiffrement")["ok"], true);
    assert_eq!(find(&checks, "coffre joignable")["ok"], true);
    assert_eq!(find(&checks, "suivis")["ok"], true);
    assert_eq!(find(&checks, "hooks")["ok"], false);

    let git = |args: &[&str]| {
        let o = std::process::Command::new("git")
            .args(args)
            .current_dir(&sb.project)
            .env("GIT_CONFIG_GLOBAL", &sb.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(o.status.success());
    };
    git(&[
        "add",
        "-f",
        ".github/instructions/comb-memory.instructions.md",
    ]);
    let checks = doctor(&mut sb.comb());
    let c = find(&checks, "suivis");
    assert_eq!(c["ok"], false);
    assert!(
        c["detail"]
            .as_str()
            .unwrap()
            .contains("comb-memory.instructions.md")
    );

    // human output: marks and exit 0 even with failing checks
    let o = sb.comb().arg("doctor").assert().success();
    let out = String::from_utf8_lossy(&o.get_output().stdout).into_owned();
    assert!(out.contains("✗ ") && out.contains("✓ "), "{out}");
}

#[test]
fn doctor_outside_git_repo_and_unreachable_vault() {
    let sb = Sandbox::new();
    init(&sb);
    let elsewhere = tempfile::tempdir().unwrap();
    let mut cmd = sb.comb();
    cmd.current_dir(elsewhere.path());
    let checks = doctor(&mut cmd);
    assert!(
        find(&checks, "Claude")["detail"]
            .as_str()
            .unwrap()
            .contains("pas dans un dépôt git")
    );
    assert!(
        find(&checks, "conflits")["detail"]
            .as_str()
            .unwrap()
            .contains("pas dans un dépôt git")
    );

    std::fs::remove_dir_all(&sb.vault_bare).unwrap();
    let checks = doctor(&mut sb.comb());
    assert_eq!(find(&checks, "coffre joignable")["ok"], false);
}

#[test]
fn doctor_reads_vscode_setting_and_auto_memory_dir() {
    let sb = Sandbox::new();
    init(&sb);
    let vs = sb.home.join(".config/Code/User");
    std::fs::create_dir_all(&vs).unwrap();
    std::fs::write(
        vs.join("settings.json"),
        "{\n // comment\n \"chat.copilot.memory.local.enabled\": true, // x\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(sb.home.join(".claude")).unwrap();
    std::fs::write(
        sb.home.join(".claude/settings.json"),
        r#"{"autoMemoryDirectory": "~/shared-mem"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(sb.home.join("shared-mem")).unwrap();
    let checks = doctor(&mut sb.comb());
    let vsc = find(&checks, "VS Code");
    if cfg!(target_os = "linux") {
        assert_eq!(vsc["ok"], true, "{vsc}");
    }
    let c = find(&checks, "Claude");
    assert!(
        c["detail"].as_str().unwrap().contains("tous les projets"),
        "{c}"
    );

    std::fs::write(vs.join("settings.json"), "{ nope").unwrap();
    let checks = doctor(&mut sb.comb());
    if cfg!(target_os = "linux") {
        assert!(
            find(&checks, "VS Code")["detail"]
                .as_str()
                .unwrap()
                .contains("illisible")
        );
    }
}

#[test]
fn doctor_vscode_missing_or_unset_is_not_a_failure() {
    let sb = Sandbox::new();
    init(&sb);
    let checks = doctor(&mut sb.comb());
    assert_eq!(find(&checks, "VS Code")["ok"], true);
    let vs = sb.home.join(".config/Code/User");
    std::fs::create_dir_all(&vs).unwrap();
    std::fs::write(vs.join("settings.json"), "{}").unwrap();
    let checks = doctor(&mut sb.comb());
    if cfg!(target_os = "linux") {
        assert_eq!(find(&checks, "VS Code")["ok"], true);
    }
    std::fs::write(
        vs.join("settings.json"),
        r#"{"chat.copilot.memory.local.enabled": false}"#,
    )
    .unwrap();
    let checks = doctor(&mut sb.comb());
    if cfg!(target_os = "linux") {
        assert_eq!(find(&checks, "VS Code")["ok"], false);
    }
}
