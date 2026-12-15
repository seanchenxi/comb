mod common;

use comb::agents::claude::memory_dir;
use comb::project::ProjectId;
use common::{ORIGIN_URL, Sandbox};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn id() -> ProjectId {
    ProjectId::from_remote(ORIGIN_URL).unwrap()
}

fn mem(sb: &Sandbox) -> PathBuf {
    memory_dir(&sb.home, &sb.project).unwrap()
}

fn write_mem(sb: &Sandbox, slug: &str, body: &str) {
    let dir = mem(sb);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{slug}.md")),
        format!("---\nname: {slug}\ndescription: about {slug}\ntype: project\n---\n{body}"),
    )
    .unwrap();
}

fn read_mem(sb: &Sandbox, slug: &str) -> Option<String> {
    std::fs::read_to_string(mem(sb).join(format!("{slug}.md"))).ok()
}

fn init(sb: &Sandbox) {
    sb.comb()
        .args(["init", "--vault"])
        .arg(&sb.vault_bare)
        .assert()
        .success();
}

fn bare_git(sb: &Sandbox, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&sb.vault_bare)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", &sb.git_config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn memory_commits(sb: &Sandbox) -> Vec<String> {
    bare_git(sb, &["log", "--format=%s", "main"])
        .lines()
        .filter(|l| l.starts_with("memory("))
        .map(String::from)
        .collect()
}

fn vault_file(sb: &Sandbox, slug: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&sb.vault_bare)
        .args(["show", &format!("main:p/{}/entries/{slug}.md", id())])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap())
}

fn out_of(o: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Takes the shared bare vault offline (and back) by renaming it.
fn set_offline(sb: &Sandbox, offline: bool) {
    let off = sb.vault_bare.with_extension("off");
    if offline {
        std::fs::rename(&sb.vault_bare, &off).unwrap();
    } else {
        std::fs::rename(&off, &sb.vault_bare).unwrap();
    }
}

#[test]
fn s1_first_push_creates_project_in_vault() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    let files = bare_git(&a, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(
        files.contains(&format!("p/{}/entries/style.md", id())),
        "{files}"
    );
    assert!(
        files.contains(&format!("p/{}/project.yaml", id())),
        "{files}"
    );
    assert!(vault_file(&a, "style").unwrap().contains("Use tabs."));
    assert_eq!(memory_commits(&a).len(), 1);
}

#[test]
fn s2_second_machine_pull_installs_claude_memory() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();

    let b = a.second_machine();
    init(&b);
    assert_ne!(mem(&a), mem(&b));
    b.comb().arg("pull").assert().success();
    let got = read_mem(&b, "style").expect("installed on machine B");
    assert!(got.contains("Use tabs."), "{got}");
    let index = std::fs::read_to_string(mem(&b).join("MEMORY.md")).unwrap();
    assert!(index.contains("(style.md)"), "{index}");
}

#[test]
fn s4_push_if_changed_is_noop_without_change() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    let before = bare_git(&a, &["rev-parse", "main"]);
    let o = a.comb().args(["push", "--if-changed"]).output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(out_of(&o).contains("rien à faire"), "{}", out_of(&o));
    assert_eq!(bare_git(&a, &["rev-parse", "main"]), before);
    // A real change is still pushed.
    write_mem(&a, "style", "Use spaces.\n");
    a.comb().args(["push", "--if-changed"]).assert().success();
    assert!(vault_file(&a, "style").unwrap().contains("Use spaces."));
}

#[test]
fn s5_concurrent_edits_different_files_merge() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();

    write_mem(&a, "two", "from A\n");
    write_mem(&b, "three", "from B\n");
    a.comb().arg("push").assert().success();
    b.comb().arg("push").assert().success();
    for s in ["one", "two", "three"] {
        assert!(vault_file(&a, s).is_some(), "{s} missing from vault");
    }
    assert!(read_mem(&b, "two").unwrap().contains("from A"));
    a.comb().arg("pull").assert().success();
    assert!(read_mem(&a, "three").unwrap().contains("from B"));
}

#[test]
fn s5_same_line_conflict_blocks_push() {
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
    let o = b.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));
    let local = read_mem(&b, "style").unwrap();
    assert!(
        local.contains("<<<<<<<") && local.contains(">>>>>>>"),
        "{local}"
    );
    assert!(local.contains("Use spaces.") && local.contains("Use two tabs."));
    assert_eq!(local.matches("---\nname:").count(), 1, "{local}");
    assert!(vault_file(&a, "style").unwrap().contains("Use spaces."));
    assert!(!vault_file(&a, "style").unwrap().contains("<<<<<<<"));

    // Still blocked while the markers remain.
    let o = b.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));
    let st = b.comb().arg("status").output().unwrap();
    assert!(out_of(&st).contains("style"), "{}", out_of(&st));

    // Resolved by hand: pushed.
    write_mem(&b, "style", "Use two spaces.\n");
    b.comb().arg("push").assert().success();
    assert!(vault_file(&a, "style").unwrap().contains("Use two spaces."));
}

#[test]
fn conflict_file_has_single_frontmatter() {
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
    let o = b.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));

    let local = read_mem(&b, "style").unwrap();
    assert_eq!(local.matches("---\nname:").count(), 1, "{local}");
    assert!(local.contains("<<<<<<<"), "{local}");

    // Resolve the markers inside the rendered file, keeping its frontmatter.
    std::fs::write(
        mem(&b).join("style.md"),
        resolve_markers(&local, "Use two spaces."),
    )
    .unwrap();
    b.comb().arg("push").assert().success();
    let v = vault_file(&a, "style").unwrap();
    assert!(v.contains("Use two spaces."), "{v}");
    assert_eq!(v.matches("name:").count(), 1, "{v}");
}

#[test]
fn s6_pull_never_overwrites_unpushed_local_edit() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();

    write_mem(&b, "one", "edited on B\n");
    write_mem(&a, "two", "from A\n");
    a.comb().arg("push").assert().success();
    b.comb().arg("pull").assert().success();
    assert!(read_mem(&b, "one").unwrap().contains("edited on B"));
    assert!(read_mem(&b, "two").unwrap().contains("from A"));
    // The local edit is still pending and goes out with the next push.
    b.comb().arg("pull").assert().success();
    b.comb().arg("push").assert().success();
    assert!(vault_file(&a, "one").unwrap().contains("edited on B"));
}

#[test]
fn s8_deletion_propagates() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "keep", "k\n");
    write_mem(&a, "gone", "g\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();
    assert!(read_mem(&b, "gone").is_some());

    std::fs::remove_file(mem(&a).join("gone.md")).unwrap();
    a.comb().arg("push").assert().success();
    assert!(vault_file(&a, "gone").is_none());
    assert!(vault_file(&a, "keep").is_some());
    b.comb().arg("pull").assert().success();
    assert!(read_mem(&b, "gone").is_none());
    assert!(read_mem(&b, "keep").is_some());
}

#[test]
fn s11_offline_push_commits_locally_then_pushes() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();

    set_offline(&a, true);
    write_mem(&a, "two", "offline\n");
    let o = a.comb().arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(out_of(&o).contains("hors ligne"), "{}", out_of(&o));
    set_offline(&a, false);
    assert!(vault_file(&a, "two").is_none());
    assert_eq!(memory_commits(&a).len(), 1);

    a.comb().arg("push").assert().success();
    assert!(vault_file(&a, "two").is_some());
    assert_eq!(memory_commits(&a).len(), 2);
}

#[test]
fn s13_claude_memory_appears_for_copilot() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();
    for sb in [&a, &b] {
        let f = sb
            .project
            .join(".github/instructions/comb-memory.instructions.md");
        let text = std::fs::read_to_string(&f).expect("copilot fallback rendered");
        assert!(text.contains("Use tabs."), "{text}");
        let exclude = std::fs::read_to_string(sb.project.join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("comb-memory.instructions.md"), "{exclude}");
    }
}

#[test]
fn concurrent_push_is_serialized() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    write_mem(&a, "two", "second\n");
    let spawn = || {
        let cmd = a.comb();
        let mut std_cmd = std::process::Command::new(cmd.get_program());
        std_cmd
            .arg("push")
            .current_dir(&a.project)
            .env("HOME", &a.home)
            .env("COMB_HOME", &a.comb_home)
            .env("GIT_CONFIG_GLOBAL", &a.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (p1, p2) = (spawn(), spawn());
    let (o1, o2) = (
        p1.wait_with_output().unwrap(),
        p2.wait_with_output().unwrap(),
    );
    assert!(o1.status.success(), "{}", out_of(&o1));
    assert!(o2.status.success(), "{}", out_of(&o2));
    let both = format!("{}{}", out_of(&o1), out_of(&o2));
    assert!(both.contains("rien à faire"), "{both}");
    assert_eq!(memory_commits(&a).len(), 2);
    let clone = a.comb_home.join("data/vault");
    let st = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&clone)
        .output()
        .unwrap();
    assert!(st.status.success());
    assert!(String::from_utf8_lossy(&st.stdout).trim().is_empty());
    assert!(!clone.join(".git/index.lock").exists());
    let fsck = std::process::Command::new("git")
        .args(["fsck", "--no-progress"])
        .current_dir(&clone)
        .output()
        .unwrap();
    assert!(fsck.status.success(), "{}", out_of(&fsck));
}

#[test]
fn pending_commit_is_pushed_next_run() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();

    // Crash between commit and push: the commit stays in the clone and the
    // state of that run is never saved.
    set_offline(&a, true);
    write_mem(&a, "two", "pending\n");
    a.comb().arg("push").assert().success();
    set_offline(&a, false);
    std::fs::remove_file(a.comb_home.join(format!("state/projects/{}.json", id()))).unwrap();

    a.comb().arg("push").assert().success();
    assert!(vault_file(&a, "two").unwrap().contains("pending"));
    assert_eq!(memory_commits(&a).len(), 2, "{:?}", memory_commits(&a));
    a.comb().arg("push").assert().success();
    assert_eq!(memory_commits(&a).len(), 2);
}

#[test]
fn diverged_pending_commit_conflict_keeps_both_versions() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();

    // A commits offline; meanwhile B pushes a conflicting edit.
    set_offline(&a, true);
    write_mem(&a, "style", "Use spaces.\n");
    a.comb().arg("push").assert().success();
    set_offline(&a, false);
    write_mem(&b, "style", "Use two tabs.\n");
    b.comb().arg("push").assert().success();

    let o = a.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));
    assert!(out_of(&o).contains("divergeait"), "{}", out_of(&o));
    let local = read_mem(&a, "style").unwrap();
    assert!(
        local.contains("Use spaces.") && local.contains("Use two tabs."),
        "{local}"
    );
    assert!(vault_file(&a, "style").unwrap().contains("Use two tabs."));
}

#[test]
fn vault_commit_message_has_no_project_name() {
    let a = Sandbox::new();
    init(&a);
    a.comb()
        .args(["link", "secret-project-name"])
        .assert()
        .success();
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    let log = bare_git(&a, &["log", "--format=%B", "main"]);
    assert!(!log.contains("secret"), "{log}");
    let pid = ProjectId::from_name("secret-project-name");
    let subject = bare_git(&a, &["log", "-1", "--format=%s", "main"]);
    let re_prefix = format!("memory({}): update 1 entries from ", pid.short());
    assert!(subject.starts_with(&re_prefix), "{subject}");
    let ls = a.comb().arg("ls").output().unwrap();
    assert!(
        out_of(&ls).contains("secret-project-name"),
        "{}",
        out_of(&ls)
    );
}

fn snapshot(dirs: &[&Path]) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(p: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in std::fs::read_dir(p).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    for d in dirs {
        walk(d, &mut out);
    }
    out
}

#[test]
fn dry_run_writes_nothing() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    write_mem(&a, "two", "second\n");
    a.comb().arg("push").assert().success();
    write_mem(&b, "three", "third\n");

    let before = snapshot(&[&b.home, &b.comb_home, &b.project]);
    for op in ["pull", "push", "sync"] {
        let o = b.comb().args(["--dry-run", op]).output().unwrap();
        assert!(o.status.success(), "{op}: {}", out_of(&o));
    }
    let o = b
        .comb()
        .args(["--dry-run", "--json", "push"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["pushed"], false);
    assert_eq!(snapshot(&[&b.home, &b.comb_home, &b.project]), before);
    assert_eq!(memory_commits(&a).len(), 2);
}

#[test]
fn status_and_diff_show_local_changes() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    write_mem(&a, "one", "changed\n");
    write_mem(&a, "two", "new\n");
    let st = a.comb().arg("status").output().unwrap();
    assert!(st.status.success(), "{}", out_of(&st));
    let s = out_of(&st);
    assert!(s.contains("one") && s.contains("modifié"), "{s}");
    assert!(s.contains("two") && s.contains("ajouté"), "{s}");
    let d = a.comb().arg("diff").output().unwrap();
    let s = out_of(&d);
    assert!(s.contains("-first") && s.contains("+changed"), "{s}");
    let j = a.comb().args(["--json", "status"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&j.stdout).unwrap();
    assert!(v["local"].as_array().unwrap().len() == 2, "{v}");
}

#[test]
fn json_report_and_conflict_exit_code() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    let o = a.comb().args(["--json", "push"]).output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["pushed"], true);
    assert!(v["committed"].is_string());
    assert_eq!(v["offline"], false);
}

#[test]
fn unlinked_project_without_origin_suggests_link() {
    let a = Sandbox::new();
    init(&a);
    std::process::Command::new("git")
        .args(["remote", "remove", "origin"])
        .current_dir(&a.project)
        .output()
        .unwrap();
    let o = a.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(out_of(&o).contains("comb link"), "{}", out_of(&o));
}

#[test]
fn push_background_returns_and_pushes() {
    let a = Sandbox::new();
    init(&a);
    // Hooks act only on linked projects (I1).
    a.comb().arg("link").assert().success();
    write_mem(&a, "one", "first\n");
    a.comb()
        .args(["push", "--if-changed", "--background"])
        .assert()
        .success();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while vault_file(&a, "one").is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        vault_file(&a, "one").is_some(),
        "background push never landed"
    );
    let state = a.comb_home.join(format!("state/projects/{}.json", id()));
    while !state.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(a.comb_home.join("state/last-push.log").exists());
}

// ---- Fix round 1 -----------------------------------------------------------

const OTHER_URL: &str = "https://github.com/Xi/Other.git";

fn git_in(sb: &Sandbox, dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", &sb.git_config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A second project repo on the same machine, with its own origin.
fn add_project(sb: &Sandbox, name: &str, url: &str) -> PathBuf {
    let dir = sb.project.parent().unwrap().join(name);
    std::fs::create_dir(&dir).unwrap();
    git_in(sb, &dir, &["init", "--quiet"]);
    git_in(sb, &dir, &["remote", "add", "origin", url]);
    dir
}

fn write_mem_at(sb: &Sandbox, project: &Path, slug: &str, body: &str) {
    let dir = memory_dir(&sb.home, project).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{slug}.md")),
        format!("---\nname: {slug}\ndescription: about {slug}\ntype: project\n---\n{body}"),
    )
    .unwrap();
}

fn comb_at(sb: &Sandbox, project: &Path) -> assert_cmd::Command {
    let mut c = sb.comb();
    c.current_dir(project);
    c
}

fn vault_file_of(sb: &Sandbox, pid: &ProjectId, slug: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&sb.vault_bare)
        .args(["show", &format!("main:p/{pid}/entries/{slug}.md")])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap())
}

#[test]
fn c1_dropped_pending_commits_of_other_projects_are_not_lost() {
    let a = Sandbox::new();
    init(&a);
    let q = add_project(&a, "other", OTHER_URL);
    let qid = ProjectId::from_remote(OTHER_URL).unwrap();
    write_mem(&a, "style", "Use tabs.\n");
    write_mem(&a, "clean", "clean v1\n");
    write_mem(&a, "doomed", "to delete\n");
    a.comb().arg("push").assert().success();
    write_mem_at(&a, &q, "qnote", "q v1\n");
    comb_at(&a, &q).arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();

    // Machine A, offline: one pending commit for P, then one for Q.
    set_offline(&a, true);
    write_mem(&a, "style", "Use spaces.\n");
    write_mem(&a, "clean", "clean v2\n");
    write_mem(&a, "added", "new on A\n");
    std::fs::remove_file(mem(&a).join("doomed.md")).unwrap();
    a.comb().arg("push").assert().success();
    write_mem_at(&a, &q, "qnote", "q v2\n");
    comb_at(&a, &q).arg("push").assert().success();
    set_offline(&a, false);
    // Meanwhile B changes the same line of P's `style`.
    write_mem(&b, "style", "Use two tabs.\n");
    b.comb().arg("push").assert().success();

    // A run for Q drops both pending commits (diverged from the remote).
    let o = comb_at(&a, &q).arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file_of(&a, &qid, "qnote").unwrap().contains("q v2"));

    // P's next run must not silently take the remote side.
    let o = a.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));
    let style = read_mem(&a, "style").unwrap();
    assert!(
        style.contains("Use spaces.") && style.contains("Use two tabs."),
        "{style}"
    );
    assert!(read_mem(&a, "clean").unwrap().contains("clean v2"));
    assert!(read_mem(&a, "added").unwrap().contains("new on A"));
    assert!(
        read_mem(&a, "doomed").is_none(),
        "pending deletion resurrected"
    );

    write_mem(&a, "style", "Use three tabs.\n");
    let o = a.comb().arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file(&a, "clean").unwrap().contains("clean v2"));
    assert!(vault_file(&a, "added").unwrap().contains("new on A"));
    assert!(vault_file(&a, "style").unwrap().contains("Use three tabs."));
    assert!(vault_file(&a, "doomed").is_none(), "pending deletion lost");
    assert!(read_mem(&a, "doomed").is_none());
}

#[test]
fn c1_current_project_clean_edit_survives_conflict_then_pull() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    write_mem(&a, "clean", "clean v1\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();

    set_offline(&a, true);
    write_mem(&a, "style", "Use spaces.\n");
    write_mem(&a, "clean", "clean v2\n");
    a.comb().arg("push").assert().success();
    set_offline(&a, false);
    write_mem(&b, "style", "Use two tabs.\n");
    b.comb().arg("push").assert().success();

    let o = a.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));
    a.comb().arg("pull").output().unwrap();
    assert!(read_mem(&a, "clean").unwrap().contains("clean v2"));
    write_mem(&a, "style", "Use three tabs.\n");
    let o = a.comb().arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file(&a, "clean").unwrap().contains("clean v2"));
}

#[test]
fn i1_unreadable_vault_entry_is_never_deleted() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    write_mem(&a, "other", "o1\n");
    a.comb().arg("push").assert().success();

    // Another machine pushes an unreadable `style` and a new unreadable `weird`.
    let b = a.second_machine();
    init(&b);
    let clone = b.comb_home.join("data/vault");
    let edir = clone.join(format!("p/{}/entries", id()));
    let bad = "---\nname: x\ndescription: x\ntype: project\n---\nhidden\u{200B}text\n";
    std::fs::write(edir.join("style.md"), bad.replace("x", "style")).unwrap();
    std::fs::write(edir.join("weird.md"), bad.replace("x", "weird")).unwrap();
    git_in(&b, &clone, &["add", "-A"]);
    git_in(&b, &clone, &["commit", "--quiet", "-m", "corrupt"]);
    git_in(&b, &clone, &["push", "--quiet", "origin", "HEAD:main"]);

    a.comb().arg("pull").assert().success();
    assert!(read_mem(&a, "style").unwrap().contains("Use tabs."));
    write_mem(&a, "other", "o2\n");
    let o = a.comb().arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file(&a, "other").unwrap().contains("o2"));
    assert!(vault_file(&a, "style").unwrap().contains('\u{200B}'));
    assert!(vault_file(&a, "weird").unwrap().contains('\u{200B}'));
    assert!(read_mem(&a, "style").unwrap().contains("Use tabs."));
}

#[test]
fn i2_pull_with_timeout_does_not_wait_for_a_busy_lock() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    write_mem(&a, "style", "local edit\n");

    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(a.comb_home.join("data/vault.lock"))
        .unwrap();
    let mut lock = fd_lock::RwLock::new(file);
    let _held = lock.write().unwrap();
    let start = std::time::Instant::now();
    let o = a
        .comb()
        .args(["pull", "--quiet", "--timeout", "1"])
        .output()
        .unwrap();
    let took = start.elapsed();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(took < std::time::Duration::from_secs(3), "{took:?}");
    assert!(read_mem(&a, "style").unwrap().contains("local edit"));
}

#[cfg(unix)]
#[test]
fn i3_network_timeout_does_not_kill_local_git_operations() {
    use std::os::unix::fs::PermissionsExt;
    let a = Sandbox::new();
    init(&a);
    // A `git` that is slow on `commit` only (a local operation).
    let bin = a.project.parent().unwrap().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let real = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let shim = bin.join("git");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = commit ] && sleep 2; done\nexec {} \"$@\"\n",
            real.trim()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    write_mem(&a, "style", "Use tabs.\n");
    let o = a
        .comb()
        .env("PATH", path)
        .env("COMB_GIT_TIMEOUT", "1")
        .arg("push")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file(&a, "style").unwrap().contains("Use tabs."));
}

#[test]
fn i4_dirty_vault_clone_is_cleaned_before_sync() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();

    // Crash between write_entries and commit: dirty clone.
    let clone = a.comb_home.join("data/vault");
    let f = clone.join(format!("p/{}/entries/one.md", id()));
    let text = std::fs::read_to_string(&f).unwrap();
    std::fs::write(&f, text.replace("first", "half-written")).unwrap();
    std::fs::write(clone.join("stray.txt"), "junk").unwrap();

    write_mem(&a, "two", "second\n");
    let o = a.comb().arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file(&a, "one").unwrap().contains("first"));
    assert!(vault_file(&a, "two").unwrap().contains("second"));
    let files = bare_git(&a, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(!files.contains("stray.txt"), "{files}");
    assert!(!clone.join("stray.txt").exists());
    assert!(read_mem(&a, "one").unwrap().contains("first"));
}

#[test]
fn i5_pull_for_one_agent_keeps_other_agents_pending_edits_mergeable() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "line1\nline2\nline3\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();

    write_mem(&a, "one", "line1 from A\nline2\nline3\n");
    a.comb().arg("push").assert().success();
    write_mem(&b, "one", "line1\nline2\nline3 from B\n");
    b.comb()
        .args(["pull", "--agent", "copilot"])
        .assert()
        .success();
    b.comb().arg("push").assert().success();
    let v = vault_file(&a, "one").unwrap();
    assert!(
        v.contains("line1 from A") && v.contains("line3 from B"),
        "{v}"
    );
}

// ---- Fix round 2 (R13: no rebase of pending vault commits) -----------------

fn write_mem_raw(sb: &Sandbox, project: &Path, slug: &str, text: &str) {
    let dir = memory_dir(&sb.home, project).unwrap();
    std::fs::write(dir.join(format!("{slug}.md")), text).unwrap();
}

fn read_mem_at(sb: &Sandbox, project: &Path, slug: &str) -> Option<String> {
    let dir = memory_dir(&sb.home, project).unwrap();
    std::fs::read_to_string(dir.join(format!("{slug}.md"))).ok()
}

/// Replaces every conflict hunk (`<<<<<<<` .. `>>>>>>>`) with `with`.
fn resolve_markers(text: &str, with: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with("<<<<<<<") {
            inside = true;
            out.push_str(with);
            out.push('\n');
        } else if line.starts_with(">>>>>>>") {
            inside = false;
        } else if !inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn clone_ahead(sb: &Sandbox) -> String {
    let clone = sb.comb_home.join("data/vault");
    git_in(sb, &clone, &["rev-list", "--count", "origin/main..HEAD"])
        .trim()
        .to_string()
}

#[test]
fn rebased_then_dropped_other_project_keeps_remote_edits() {
    let a = Sandbox::new();
    init(&a);
    let q = add_project(&a, "other", OTHER_URL);
    let qid = ProjectId::from_remote(OTHER_URL).unwrap();
    write_mem(&a, "pnote", "p v1\n");
    a.comb().arg("push").assert().success();
    write_mem_at(&a, &q, "notes", "l1\nl2\nl3\nl4\nl5\n");
    comb_at(&a, &q).arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    let qb = add_project(&b, "other", OTHER_URL);
    comb_at(&b, &qb).arg("pull").assert().success();

    // A: offline edit of Q's l1, left pending.
    set_offline(&a, true);
    write_mem_at(&a, &q, "notes", "l1 A\nl2\nl3\nl4\nl5\n");
    comb_at(&a, &q).arg("push").assert().success();
    set_offline(&a, false);
    // B edits l5.
    write_mem_at(&b, &qb, "notes", "l1\nl2\nl3\nl4\nl5 B\n");
    comb_at(&b, &qb).arg("push").assert().success();

    // A pull for P: Q's pending commit must not be rebased onto B's commit.
    a.comb().arg("pull").assert().success();
    assert_eq!(clone_ahead(&a), "0", "pending commit was rebased");
    assert!(!vault_file_of(&a, &qid, "notes").unwrap().contains("l1 A"));

    // B now edits l1 too (conflicts with A's pending l1).
    write_mem_at(&b, &qb, "notes", "l1 B\nl2\nl3\nl4\nl5 B\n");
    comb_at(&b, &qb).arg("push").assert().success();
    a.comb().arg("pull").assert().success();

    // Q's next run: conflict on l1, never a silent loss of B's l5.
    let o = comb_at(&a, &q).arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));
    let local = read_mem_at(&a, &q, "notes").unwrap();
    assert!(
        local.contains("l1 A") && local.contains("l1 B") && local.contains("l5 B"),
        "{local}"
    );
    write_mem_raw(&a, &q, "notes", &resolve_markers(&local, "l1 AB"));
    let o = comb_at(&a, &q).arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    let v = vault_file_of(&a, &qid, "notes").unwrap();
    assert!(v.contains("l1 AB") && v.contains("l5 B"), "{v}");
    assert!(!v.contains("<<<<<<<"), "{v}");
}

#[test]
fn dropped_pending_deletion_stays_deleted() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    write_mem(&a, "keep", "keep v1\n");
    write_mem(&a, "gone", "to delete\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();

    // A, offline: deletes `gone` and edits `style`; the commit stays pending.
    set_offline(&a, true);
    std::fs::remove_file(mem(&a).join("gone.md")).unwrap();
    write_mem(&a, "style", "Use spaces.\n");
    a.comb().arg("push").assert().success();
    set_offline(&a, false);
    // B changes the same line of `style`: A's pending commit gets dropped.
    write_mem(&b, "style", "Use two tabs.\n");
    b.comb().arg("push").assert().success();

    let o = a.comb().arg("push").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", out_of(&o));
    assert!(read_mem(&a, "gone").is_none(), "deletion was resurrected");
    let style = read_mem(&a, "style").unwrap();
    write_mem_raw(
        &a,
        &a.project,
        "style",
        &resolve_markers(&style, "Use three tabs."),
    );
    let o = a.comb().arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file(&a, "gone").is_none(), "deletion lost");
    assert!(read_mem(&a, "gone").is_none());
    assert!(vault_file(&a, "keep").unwrap().contains("keep v1"));
    assert!(vault_file(&a, "style").unwrap().contains("Use three tabs."));
}

#[test]
fn stale_index_lock_in_vault_clone_is_removed() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    let clone = a.comb_home.join("data/vault");
    std::fs::write(clone.join(".git/index.lock"), "").unwrap();

    write_mem(&a, "two", "second\n");
    let o = a.comb().arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(vault_file(&a, "two").unwrap().contains("second"));
    assert!(!clone.join(".git/index.lock").exists());
}

#[cfg(unix)]
#[test]
fn rejected_push_is_remerged_not_rebased() {
    use std::os::unix::fs::PermissionsExt;
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "first\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();
    // B has a commit ready in its clone (offline push, left pending).
    set_offline(&b, true);
    write_mem(&b, "fromb", "by B\n");
    b.comb().arg("push").assert().success();
    set_offline(&b, false);

    // A `git` that lets B's pending commit land just before A's push: the
    // push is rejected and A goes through the Retry path.
    let bin = a.project.parent().unwrap().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let real = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let mark = bin.join("raced");
    let shim = bin.join("git");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = push ] && [ ! -e {mark} ]; then touch {mark}; {real} -C {bclone} push --quiet origin HEAD:main; fi; done\nexec {real} \"$@\"\n",
            mark = mark.display(),
            real = real.trim(),
            bclone = b.comb_home.join("data/vault").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    write_mem(&a, "froma", "by A\n");
    let o = a.comb().env("PATH", path).arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(mark.exists(), "the race did not happen");
    assert!(out_of(&o).contains("divergeait"), "{}", out_of(&o));
    assert_eq!(clone_ahead(&a), "0");
    assert!(vault_file(&a, "froma").unwrap().contains("by A"));
    assert!(vault_file(&a, "fromb").unwrap().contains("by B"));
    assert!(vault_file(&a, "one").unwrap().contains("first"));
}

const ZWSP: &str = "\u{200B}";

/// A Claude memory file comb cannot read (invisible character): skipped.
fn break_mem(sb: &Sandbox, slug: &str) -> String {
    let text = format!(
        "---\nname: {slug}\ndescription: about {slug}\ntype: project\n---\nlocal edit{ZWSP}\nnew line\n"
    );
    std::fs::write(mem(sb).join(format!("{slug}.md")), &text).unwrap();
    text
}

#[test]
fn c1_agent_text_that_is_not_strict_yaml_survives_pull() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "a", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    std::fs::write(
        mem(&a).join("a.md"),
        "---\nname: a\ndescription: Tests: run make test first\ntype: decision\n---\nUse tabs.\nnew line\n",
    )
    .unwrap();
    a.comb()
        .args(["pull", "--quiet", "--timeout", "3"])
        .assert()
        .success();
    let got = read_mem(&a, "a").unwrap();
    assert!(got.contains("new line"), "{got}");
    assert!(got.contains("Tests: run make test first"), "{got}");
    a.comb().arg("push").assert().success();
    assert!(vault_file(&a, "a").unwrap().contains("new line"));
}

#[test]
fn c1_unreadable_file_is_never_overwritten_or_deleted() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "a", "Use tabs.\n");
    write_mem(&a, "gone", "Old.\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();
    write_mem(&b, "a", "Use spaces.\n");
    std::fs::remove_file(mem(&b).join("gone.md")).unwrap();
    b.comb().arg("push").assert().success();
    assert!(vault_file(&a, "gone").is_none());

    let broken_a = break_mem(&a, "a");
    let broken_gone = break_mem(&a, "gone");
    for args in [
        &["pull", "--quiet", "--timeout", "3"][..],
        &["pull"][..],
        &["push"][..],
        &["sync"][..],
        &["render"][..],
        &["render", "--force"][..],
    ] {
        let o = a.comb().args(args).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", out_of(&o));
        assert_eq!(
            read_mem(&a, "a").as_deref(),
            Some(broken_a.as_str()),
            "{args:?}"
        );
        assert_eq!(
            read_mem(&a, "gone").as_deref(),
            Some(broken_gone.as_str()),
            "{args:?}"
        );
        let index = std::fs::read_to_string(mem(&a).join("MEMORY.md")).unwrap();
        assert!(index.contains("(a.md)"), "{args:?}: {index}");
        assert!(index.contains("(gone.md)"), "{args:?}: {index}");
    }
    // The vault keeps B's versions: nothing unreadable was pushed.
    assert!(vault_file(&a, "a").unwrap().contains("Use spaces."));
    assert!(vault_file(&a, "gone").is_none());

    // Once fixed, A's edit is merged against the version it started from
    // (no silent loss of B's edit): a conflict, not an overwrite.
    write_mem(&a, "a", "Use tabs.\nnew line\n");
    let o = a.comb().arg("sync").output().unwrap();
    let got = read_mem(&a, "a").unwrap();
    assert_eq!(o.status.code(), Some(2), "{}\n{got}", out_of(&o));
    assert!(
        got.contains("Use spaces.") && got.contains("new line"),
        "{got}"
    );
}

fn links_file(sb: &Sandbox) -> PathBuf {
    sb.comb_home.join("state/links.yaml")
}

#[test]
fn i1_hooks_do_nothing_in_an_unlinked_project() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();

    let b = a.second_machine();
    init(&b);
    write_mem(&b, "mine", "Local only.\n");
    let o = b
        .comb()
        .args(["pull", "--quiet", "--timeout", "3"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert_eq!(out_of(&o), "");
    let o = b.comb().args(["push", "--if-changed"]).output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert_eq!(out_of(&o), "");
    assert!(read_mem(&b, "style").is_none());
    assert!(vault_file(&a, "mine").is_none());
    assert!(
        !std::fs::read_to_string(links_file(&b))
            .unwrap_or_default()
            .contains("App"),
        "hook must not link"
    );
    // An explicit command still links from origin.
    b.comb().arg("pull").assert().success();
    assert!(read_mem(&b, "style").is_some());
    b.comb()
        .args(["pull", "--quiet", "--timeout", "3"])
        .assert()
        .success();
}

fn set_auto(sb: &Sandbox, pull_on_start: bool, push_on_change: bool) {
    let path = sb.comb_home.join("config/config.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| {
            !l.starts_with("auto:")
                && !l.starts_with("  pull_on_start")
                && !l.starts_with("  push_on_change")
        })
        .collect();
    std::fs::write(
        &path,
        format!(
            "{}\nauto:\n  pull_on_start: {pull_on_start}\n  push_on_change: {push_on_change}\n",
            kept.join("\n")
        ),
    )
    .unwrap();
}

#[test]
fn i3_auto_flags_turn_hook_commands_off() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("link").assert().success();
    set_auto(&b, false, false);
    b.comb()
        .args(["pull", "--quiet", "--timeout", "3"])
        .assert()
        .success();
    assert!(read_mem(&b, "style").is_none(), "pull_on_start: false");
    write_mem(&b, "mine", "Local only.\n");
    b.comb().args(["push", "--if-changed"]).assert().success();
    assert!(vault_file(&a, "mine").is_none(), "push_on_change: false");
    // Explicit commands are not affected.
    b.comb().arg("sync").assert().success();
    assert!(read_mem(&b, "style").is_some());
    assert!(vault_file(&a, "mine").is_some());
    set_auto(&b, true, true);
    write_mem(&b, "more", "x\n");
    b.comb().args(["push", "--if-changed"]).assert().success();
    assert!(vault_file(&a, "more").is_some());
}

#[test]
fn i3_excluded_slugs_are_never_pushed_rendered_or_removed() {
    let a = Sandbox::new();
    init(&a);
    std::fs::write(a.project.join(".comb.yaml"), "exclude: [secret]\n").unwrap();
    write_mem(&a, "style", "Use tabs.\n");
    write_mem(&a, "secret", "A's secret.\n");
    a.comb().arg("push").assert().success();
    assert!(vault_file(&a, "style").is_some());
    assert!(vault_file(&a, "secret").is_none(), "excluded: never pushed");

    // Another machine (no exclude) publishes its own 'secret' and 'other'.
    let b = a.second_machine();
    init(&b);
    write_mem(&b, "secret", "B's secret.\n");
    b.comb().arg("sync").assert().success();
    assert!(vault_file(&a, "secret").unwrap().contains("B's secret."));

    let a_secret = read_mem(&a, "secret").unwrap();
    a.comb().arg("sync").assert().success();
    a.comb().args(["render", "--force"]).assert().success();
    assert_eq!(read_mem(&a, "secret").unwrap(), a_secret, "never rendered");

    // A machine that does not have it locally does not get it either.
    std::fs::remove_file(mem(&a).join("secret.md")).unwrap();
    a.comb().arg("pull").assert().success();
    assert!(read_mem(&a, "secret").is_none());
    assert!(
        vault_file(&a, "secret").is_some(),
        "never deleted from the vault"
    );
}

#[test]
fn init_with_another_vault_resets_state_and_never_deletes_local_memory() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();

    let other = a.comb_home.parent().unwrap().join("other.git");
    std::fs::create_dir(&other).unwrap();
    git_in(&a, &other, &["init", "--bare", "-b", "main"]);
    let o = a
        .comb()
        .args(["init", "--vault"])
        .arg(&other)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(out_of(&o).contains("coffre"), "{}", out_of(&o));
    assert!(out_of(&o).contains("avertissement"), "{}", out_of(&o));

    a.comb().arg("pull").assert().success();
    assert!(
        read_mem(&a, "style").is_some(),
        "pull from the new vault deleted local memory"
    );
    a.comb().arg("push").assert().success();
    let shown = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&other)
        .args(["show", &format!("main:p/{}/entries/style.md", id())])
        .output()
        .unwrap();
    assert!(shown.status.success(), "entry not pushed to the new vault");
    assert!(String::from_utf8_lossy(&shown.stdout).contains("Use tabs."));
}

// ---- Re-review fix round 2 ---------------------------------------------------

fn set_write_store(sb: &Sandbox) {
    let path = sb.comb_home.join("config/config.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with("copilot_write_store"))
        .collect();
    std::fs::write(
        &path,
        format!("{}\ncopilot_write_store: true\n", kept.join("\n")),
    )
    .unwrap();
}

#[test]
fn r2_i1_exclude_keeps_copilot_store_lines_in_write_store_mode() {
    let a = Sandbox::new();
    init(&a);
    set_write_store(&a);
    std::fs::write(a.project.join(".comb.yaml"), "exclude: [copilot-k]\n").unwrap();
    std::fs::create_dir_all(a.project.join(".github")).unwrap();
    let store = a.project.join(".github/copilot-memories.jsonl");
    let k = r#"{"id":"k","content":"Keep me local."}"#;
    let comb_line =
        r#"{"content":"Excluded comb line.","comb_slug":"copilot-k2","comb_source":"copilot"}"#;
    std::fs::write(
        &store,
        format!("{k}\n{}\n", r#"{"id":"o","content":"Other."}"#),
    )
    .unwrap();
    write_mem(&a, "style", "Use tabs.\n");
    let o = a.comb().arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    let text = std::fs::read_to_string(&store).unwrap();
    assert!(
        text.lines().any(|l| l == k),
        "excluded line dropped:\n{text}"
    );
    assert!(
        vault_file(&a, "copilot-k").is_none(),
        "excluded: never pushed"
    );
    assert!(vault_file(&a, "copilot-o").is_some());

    // A comb-written line for an excluded slug is kept verbatim too.
    std::fs::write(
        a.project.join(".comb.yaml"),
        "exclude: [copilot-k, copilot-k2]\n",
    )
    .unwrap();
    std::fs::write(&store, format!("{text}{comb_line}\n")).unwrap();
    let o = a.comb().arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    let text = std::fs::read_to_string(&store).unwrap();
    assert!(text.lines().any(|l| l == k), "{text}");
    assert!(text.lines().any(|l| l == comb_line), "{text}");
}

#[test]
fn r2_i2_exclude_writes_no_dangling_index_line() {
    let a = Sandbox::new();
    init(&a);
    std::fs::write(a.project.join(".comb.yaml"), "exclude: [secret]\n").unwrap();
    write_mem(&a, "style", "Use tabs.\n");
    write_mem(&a, "kept", "Kept.\n");
    a.comb().arg("sync").assert().success();
    let index = std::fs::read_to_string(mem(&a).join("MEMORY.md")).unwrap();
    assert!(!index.contains("(secret.md)"), "dangling line:\n{index}");
    assert!(index.contains("(style.md)"), "{index}");

    // An excluded slug whose file exists keeps (or gets) its index line.
    std::fs::write(a.project.join(".comb.yaml"), "exclude: [secret, kept]\n").unwrap();
    write_mem(&a, "secret", "Mine.\n");
    a.comb().arg("sync").assert().success();
    let index = std::fs::read_to_string(mem(&a).join("MEMORY.md")).unwrap();
    assert!(index.contains("(secret.md)"), "{index}");
    assert!(
        index.contains("[kept](kept.md) — about kept"),
        "existing line kept verbatim:\n{index}"
    );
}

#[test]
fn r2_i2_status_ignores_excluded_slugs() {
    let a = Sandbox::new();
    init(&a);
    std::fs::write(a.project.join(".comb.yaml"), "exclude: [secret]\n").unwrap();
    write_mem(&a, "style", "Use tabs.\n");
    write_mem(&a, "secret", "A's secret.\n");
    a.comb().arg("sync").assert().success();

    let b = a.second_machine();
    init(&b);
    write_mem(&b, "secret", "B's secret.\n");
    b.comb().arg("sync").assert().success();

    a.comb().arg("sync").assert().success();
    for args in [&["status"][..], &["diff"][..]] {
        let o = a.comb().args(args).output().unwrap();
        assert!(o.status.success(), "{}", out_of(&o));
        assert!(!out_of(&o).contains("secret"), "{args:?}: {}", out_of(&o));
    }
    let o = a.comb().arg("status").output().unwrap();
    assert!(out_of(&o).contains("à jour"), "{}", out_of(&o));
}

#[test]
fn r2_i3_file_unreadable_during_pull_is_merged_against_its_old_base() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "one", "line1\nline2\nline3\n");
    a.comb().arg("push").assert().success();
    let b = a.second_machine();
    init(&b);
    b.comb().arg("pull").assert().success();
    write_mem(&b, "one", "line1 from B\nline2\nline3\n");
    b.comb().arg("push").assert().success();

    break_mem(&a, "one");
    a.comb()
        .args(["pull", "--quiet", "--timeout", "3"])
        .assert()
        .success();
    write_mem(&a, "one", "line1 from A\nline2\nline3\n");
    let o = a.comb().arg("sync").output().unwrap();
    let got = read_mem(&a, "one").unwrap();
    assert_eq!(o.status.code(), Some(2), "{}\n{got}", out_of(&o));
    assert!(
        got.contains("line1 from B") && got.contains("line1 from A"),
        "{got}"
    );
    assert!(
        vault_file(&a, "one").unwrap().contains("line1 from B"),
        "B's edit overwritten"
    );
}

#[test]
fn r2_i4_vault_change_is_detected_from_the_config_even_without_a_clone() {
    // An earlier `init --vault <other>` was interrupted after the old clone
    // was removed: the config still names the old vault, the state is stale.
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("push").assert().success();
    std::fs::remove_dir_all(a.comb_home.join("data/vault")).unwrap();

    let other = a.comb_home.parent().unwrap().join("other.git");
    std::fs::create_dir(&other).unwrap();
    git_in(&a, &other, &["init", "--bare", "-b", "main"]);
    let o = a
        .comb()
        .args(["init", "--vault"])
        .arg(&other)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(out_of(&o).contains("coffre changé"), "{}", out_of(&o));
    a.comb().arg("pull").assert().success();
    assert!(
        read_mem(&a, "style").is_some(),
        "pull from the new vault deleted local memory"
    );
}

#[test]
fn r2_m1_refused_deletion_says_non_supprime() {
    let a = Sandbox::new();
    init(&a);
    write_mem(&a, "style", "Use tabs.\n");
    a.comb().arg("sync").assert().success();
    let f = a
        .project
        .join(".github/instructions/comb-memory.instructions.md");
    let mut text = std::fs::read_to_string(&f).unwrap();
    text.push_str("hand edit\n");
    std::fs::write(&f, &text).unwrap();
    std::fs::remove_file(mem(&a).join("style.md")).unwrap();
    let o = a.comb().arg("sync").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(out_of(&o).contains("non supprimé"), "{}", out_of(&o));
    assert!(!out_of(&o).contains("non remplacé"), "{}", out_of(&o));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), text);
}

#[test]
fn r2_m4_hooks_outside_a_git_repo_are_silent() {
    let a = Sandbox::new();
    init(&a);
    let outside = a.home.join("not-a-repo");
    std::fs::create_dir(&outside).unwrap();
    for args in [
        &["pull", "--quiet", "--timeout", "3"][..],
        &["push", "--if-changed"][..],
    ] {
        let o = a.comb().current_dir(&outside).args(args).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", out_of(&o));
        assert_eq!(out_of(&o), "", "{args:?}");
    }
    // Explicit commands still report the error.
    let o = a.comb().current_dir(&outside).arg("pull").output().unwrap();
    assert!(!o.status.success());
}

#[test]
fn project_outside_git_syncs_by_folder_name() {
    let a = Sandbox::new();
    let b = a.second_machine();
    for sb in [&a, &b] {
        std::fs::remove_dir_all(sb.project.join(".git")).unwrap();
        init(sb);
        let o = sb.comb().args(["link", "--json"]).output().unwrap();
        assert!(o.status.success(), "{}", out_of(&o));
        assert!(out_of(&o).contains("\"project\""), "{}", out_of(&o));
    }
    write_mem(&a, "notes", "shared fact\n");
    let o = a.comb().arg("push").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    let o = b.comb().arg("pull").output().unwrap();
    assert!(o.status.success(), "{}", out_of(&o));
    assert!(read_mem(&b, "notes").unwrap().contains("shared fact"));
    assert!(!b.project.join(".git").exists());
}

#[test]
fn project_outside_git_takes_name_from_arg_or_comb_yaml() {
    let a = Sandbox::new();
    std::fs::remove_dir_all(a.project.join(".git")).unwrap();
    init(&a);
    std::fs::write(a.project.join(".comb.yaml"), "name: from-yaml\n").unwrap();
    let o = a.comb().args(["link", "--json"]).output().unwrap();
    assert!(out_of(&o).contains("\"from-yaml\""), "{}", out_of(&o));
    let o = a
        .comb()
        .args(["link", "explicit", "--json"])
        .output()
        .unwrap();
    assert!(out_of(&o).contains("\"explicit\""), "{}", out_of(&o));
    assert!(
        out_of(&o).contains(ProjectId::from_name("explicit").as_str()),
        "{}",
        out_of(&o)
    );
}
