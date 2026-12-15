use comb::agents::{AgentCtx, adapters, claude};
use comb::config::UserConfig;
use comb::entry::{AgentFilter, Entry, Scope};
use comb::project::ProjectId;
use comb::state::ProjectState;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Env {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    Env {
        _tmp: tmp,
        home,
        repo,
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} failed");
    String::from_utf8(out.stdout).unwrap()
}

impl Env {
    fn ctx(&self) -> AgentCtx {
        AgentCtx {
            home: self.home.clone(),
            repo_root: self.repo.clone(),
            project: ProjectId::from_name("app"),
            dry_run: false,
            global: false,
        }
    }
    fn global_ctx(&self) -> AgentCtx {
        AgentCtx {
            project: ProjectId::global(),
            global: true,
            ..self.ctx()
        }
    }
    fn mem(&self) -> PathBuf {
        claude::memory_dir(&self.home, &self.repo).unwrap()
    }
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn adapter() -> Box<dyn comb::agents::Adapter> {
    adapters(&["claude-code".to_string()], &UserConfig::new("v"))
        .unwrap()
        .remove(0)
}

fn fps(m: &BTreeMap<String, Entry>) -> BTreeMap<String, String> {
    m.iter()
        .map(|(k, e)| (k.clone(), e.fingerprint()))
        .collect()
}

#[test]
fn encodes_project_path() {
    assert_eq!(
        claude::encode_project_path(Path::new("/Users/xi/Workspace/ia-agent-memory")),
        "-Users-xi-Workspace-ia-agent-memory"
    );
    assert_eq!(
        claude::encode_project_path(Path::new("/a/b.c_d")),
        "-a-b-c-d"
    );
}

#[test]
fn memory_dir_default_uses_encoded_root() {
    let e = env();
    let enc = claude::encode_project_path(&e.repo.canonicalize().unwrap());
    assert_eq!(
        e.mem(),
        e.home.join(".claude/projects").join(enc).join("memory")
    );
}

#[test]
fn honors_auto_memory_directory() {
    let e = env();
    put(
        &e.home.join(".claude/settings.json"),
        r#"{"autoMemoryDirectory":"~/mem"}"#,
    );
    assert_eq!(e.mem(), e.home.join("mem"));
    put(
        &e.home.join(".claude/settings.json"),
        r#"{"autoMemoryDirectory":"/abs/mem"}"#,
    );
    assert_eq!(e.mem(), PathBuf::from("/abs/mem"));
    put(
        &e.home.join(".claude/settings.json"),
        r#"{"autoMemoryDirectory":"relative/mem"}"#,
    );
    assert!(e.mem().starts_with(e.home.join(".claude/projects")));
    put(&e.home.join(".claude/settings.json"), "not json");
    assert!(e.mem().starts_with(e.home.join(".claude/projects")));
}

#[test]
fn collects_files_but_not_index() {
    let e = env();
    let m = e.mem();
    put(&m.join("MEMORY.md"), "- index\n");
    put(
        &m.join("tabs.md"),
        "---\nname: Tabs\ndescription: use tabs\ntype: feedback\n---\nUse tabs.\n",
    );
    put(&m.join("notes.txt"), "ignored");
    let set = adapter().collect(&e.ctx()).unwrap();
    assert_eq!(set.entries.keys().collect::<Vec<_>>(), vec!["tabs"]);
    assert!(set.reliable);
    assert!(adapter().carries_meta());
    let t = &set.entries["tabs"];
    assert_eq!(t.meta.source, "claude-code");
    assert!(t.meta.updated.ends_with('Z') && t.meta.updated.len() >= 20);
    assert!(set.warnings.is_empty());
}

#[test]
fn missing_claude_memory_dir_is_unreliable() {
    let e = env();
    assert!(!e.mem().exists());
    let set = adapter().collect(&e.ctx()).unwrap();
    assert!(set.entries.is_empty());
    assert!(!set.reliable);
    let g = adapter().collect(&e.global_ctx()).unwrap();
    assert!(!g.reliable);
    // skipped files are remembered by slug
    put(&e.mem().join("weird.md"), "---\nname: [x\n  - y\n---\nx\n");
    put(&e.mem().join("sp ace.md"), "x\n");
    let set = adapter().collect(&e.ctx()).unwrap();
    assert!(set.reliable);
    assert_eq!(set.skipped.iter().collect::<Vec<_>>(), ["weird"]);
}

#[test]
fn collect_skips_bad_files_with_warnings() {
    let e = env();
    let m = e.mem();
    put(&m.join("ok.md"), "fine\n");
    put(&m.join("weird.md"), "---\nname: [x\n  - y\n---\nx\n");
    put(&m.join("hid.md"), "a\u{200B}b\n");
    put(&m.join(".dot.md"), "x\n");
    put(&m.join("sp ace.md"), "x\n");
    let set = adapter().collect(&e.ctx()).unwrap();
    assert_eq!(set.entries.keys().collect::<Vec<_>>(), vec!["ok"]);
    assert_eq!(set.warnings.len(), 4, "{:?}", set.warnings);
    for n in ["weird", "hid", ".dot", "sp ace"] {
        assert!(set.warnings.iter().any(|w| w.contains(n)), "{n}");
    }
}

#[test]
fn collects_claude_local_md() {
    let e = env();
    put(&e.repo.join("CLAUDE.local.md"), "my local notes\r\nline2");
    let set = adapter().collect(&e.ctx()).unwrap();
    let l = &set.entries["_claude-local"];
    assert_eq!(l.meta.agents, AgentFilter::Only(vec!["claude-code".into()]));
    assert_eq!(l.body, "my local notes\nline2\n");
}

#[test]
fn renders_index_sorted() {
    let e = env();
    let mut entries = BTreeMap::new();
    for (slug, desc) in [("zeta", "last"), ("alpha", "first")] {
        entries.insert(
            slug.to_string(),
            Entry::parse(
                slug,
                &format!("---\nname: N-{slug}\ndescription: {desc}\n---\nbody\n"),
                "claude-code",
            )
            .unwrap(),
        );
    }
    let mut st = ProjectState::default();
    let rep = adapter()
        .render(&e.ctx(), &entries, &mut st, false)
        .unwrap();
    assert!(rep.written.contains(&e.mem().join("alpha.md")));
    let idx = std::fs::read_to_string(e.mem().join("MEMORY.md")).unwrap();
    assert_eq!(
        idx,
        "- [N-alpha](alpha.md) — first\n- [N-zeta](zeta.md) — last\n"
    );
    assert!(st.outputs.contains_key(&e.mem().join("MEMORY.md")));
    assert_eq!(st.outputs.len(), 3);
}

#[test]
fn index_is_truncated_to_200_lines() {
    let e = env();
    let entries: BTreeMap<_, _> = (0..250)
        .map(|i| {
            let s = format!("e{i:03}");
            (
                s.clone(),
                Entry::parse(&s, "body\n", "claude-code").unwrap(),
            )
        })
        .collect();
    adapter()
        .render(&e.ctx(), &entries, &mut ProjectState::default(), false)
        .unwrap();
    let idx = std::fs::read_to_string(e.mem().join("MEMORY.md")).unwrap();
    assert_eq!(idx.lines().count(), 200);
}

#[test]
fn collect_render_collect_is_noop() {
    let e = env();
    let m = e.mem();
    put(
        &m.join("a.md"),
        "---\r\nname: A\r\ndescription: d\r\n---\r\n\r\nline1\r\nline2",
    );
    put(&m.join("b.md"), "no frontmatter at all");
    put(&e.repo.join("CLAUDE.local.md"), "local\r\n");
    let a = adapter();
    let ctx = e.ctx();
    let c1 = a.collect(&ctx).unwrap();
    let mut st = ProjectState::default();
    a.render(&ctx, &c1.entries, &mut st, false).unwrap();
    let c2 = a.collect(&ctx).unwrap();
    assert_eq!(fps(&c1.entries), fps(&c2.entries));
    let mtime = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
    let before = mtime(&m.join("a.md"));
    std::thread::sleep(std::time::Duration::from_millis(20));
    let rep = a.render(&ctx, &c2.entries, &mut st, false).unwrap();
    assert!(rep.written.is_empty(), "{:?}", rep.written);
    assert_eq!(mtime(&m.join("a.md")), before);
    let c3 = a.collect(&ctx).unwrap();
    assert_eq!(fps(&c1.entries), fps(&c3.entries));
}

#[test]
fn dry_run_touches_nothing() {
    let e = env();
    let mut entries = BTreeMap::new();
    entries.insert("a".into(), Entry::parse("a", "x\n", "claude-code").unwrap());
    let mut ctx = e.ctx();
    ctx.dry_run = true;
    let mut st = ProjectState::default();
    let rep = adapter().render(&ctx, &entries, &mut st, false).unwrap();
    assert_eq!(rep.written.len(), 2);
    assert!(!e.mem().exists());
    assert!(st.outputs.is_empty());
}

#[test]
fn render_removes_owned_files_no_longer_in_set() {
    let e = env();
    let mut entries = BTreeMap::new();
    for s in ["a", "b"] {
        entries.insert(
            s.to_string(),
            Entry::parse(s, "x\n", "claude-code").unwrap(),
        );
    }
    let a = adapter();
    let mut st = ProjectState::default();
    a.render(&e.ctx(), &entries, &mut st, false).unwrap();
    entries.remove("b");
    let rep = a.render(&e.ctx(), &entries, &mut st, false).unwrap();
    assert_eq!(rep.removed, vec![e.mem().join("b.md")]);
    assert!(!e.mem().join("b.md").exists());
    assert!(!st.outputs.contains_key(&e.mem().join("b.md")));
}

#[test]
fn render_never_deletes_unowned_file() {
    let e = env();
    put(&e.mem().join("hand.md"), "written by hand\n");
    let entries = BTreeMap::new();
    let mut st = ProjectState::default();
    let rep = adapter()
        .render(&e.ctx(), &entries, &mut st, false)
        .unwrap();
    assert!(rep.removed.is_empty());
    assert_eq!(
        std::fs::read_to_string(e.mem().join("hand.md")).unwrap(),
        "written by hand\n"
    );
}

#[test]
fn render_skips_entries_not_for_claude() {
    let e = env();
    let mut entries = BTreeMap::new();
    entries.insert(
        "cp".into(),
        Entry::parse("cp", "---\nagents: [copilot]\n---\nx\n", "copilot").unwrap(),
    );
    entries.insert("all".into(), Entry::parse("all", "y\n", "copilot").unwrap());
    let mut st = ProjectState::default();
    adapter()
        .render(&e.ctx(), &entries, &mut st, false)
        .unwrap();
    assert!(!e.mem().join("cp.md").exists());
    assert!(e.mem().join("all.md").exists());
    let idx = std::fs::read_to_string(e.mem().join("MEMORY.md")).unwrap();
    assert!(!idx.contains("cp.md"));
}

#[test]
fn render_writes_claude_local_md_in_repo() {
    let e = env();
    let mut entries = BTreeMap::new();
    let l = Entry::parse("_claude-local", "local text\n", "claude-code").unwrap();
    entries.insert("_claude-local".into(), l);
    adapter()
        .render(&e.ctx(), &entries, &mut ProjectState::default(), false)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(e.repo.join("CLAUDE.local.md")).unwrap(),
        "local text\n"
    );
    assert!(!e.mem().join("_claude-local.md").exists());
}

#[test]
fn render_ignores_unsafe_slugs() {
    let e = env();
    let mut entries = BTreeMap::new();
    entries.insert(
        "../evil".into(),
        Entry::parse("../evil", "x\n", "claude-code").unwrap(),
    );
    let mut st = ProjectState::default();
    let rep = adapter()
        .render(&e.ctx(), &entries, &mut st, false)
        .unwrap();
    assert!(!e.mem().parent().unwrap().join("evil.md").exists());
    assert!(rep.written.iter().all(|p| p.starts_with(e.mem())));
}

#[test]
fn global_project_collects_user_claude_md_and_rules() {
    let e = env();
    put(&e.home.join(".claude/CLAUDE.md"), "# me\nprefs\n");
    put(
        &e.home.join(".claude/rules/style.md"),
        "---\npaths: [\"src/**\"]\n---\nbe terse\n",
    );
    put(&e.home.join(".claude/rules/sub/ignored.md"), "x\n");
    put(&e.mem().join("auto.md"), "auto\n");
    put(&e.repo.join("CLAUDE.local.md"), "local\n");
    let a = adapter();
    let set = a.collect(&e.global_ctx()).unwrap();
    assert_eq!(
        set.entries.keys().collect::<Vec<_>>(),
        vec!["_claude-user", "_rule-style"]
    );
    let r = &set.entries["_rule-style"];
    assert_eq!(r.meta.scope, Scope::Global);
    assert_eq!(r.meta.agents, AgentFilter::Only(vec!["claude-code".into()]));
    assert!(r.body.starts_with("---\npaths:"));
    // normal project never sees global files
    let normal = a.collect(&e.ctx()).unwrap();
    assert_eq!(
        normal.entries.keys().collect::<Vec<_>>(),
        vec!["_claude-local", "auto"]
    );
    // render rewrites same places, losslessly, and is a no-op on re-render
    let mut st = ProjectState::default();
    std::fs::remove_file(e.home.join(".claude/rules/style.md")).unwrap();
    a.render(&e.global_ctx(), &set.entries, &mut st, false)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(e.home.join(".claude/rules/style.md")).unwrap(),
        "---\npaths: [\"src/**\"]\n---\nbe terse\n"
    );
    assert!(!e.mem().join("MEMORY.md").exists());
    let rep = a
        .render(&e.global_ctx(), &set.entries, &mut st, false)
        .unwrap();
    assert!(rep.written.is_empty());
}

#[test]
fn unknown_agent_is_error_and_copilot_is_stubbed() {
    assert!(adapters(&["nope".to_string()], &UserConfig::new("v")).is_err());
    let v = adapters(
        &["claude-code".to_string(), "copilot".to_string()],
        &UserConfig::new("v"),
    )
    .unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].name(), "claude-code");
    assert_eq!(v[1].name(), "copilot");
}

#[test]
fn claude_local_md_is_git_excluded() {
    let e = env();
    let mut entries = BTreeMap::new();
    entries.insert(
        "_claude-local".to_string(),
        Entry::parse("_claude-local", "local text\n", "claude-code").unwrap(),
    );
    let mut st = ProjectState::default();
    adapter()
        .render(&e.ctx(), &entries, &mut st, false)
        .unwrap();
    let exclude = std::fs::read_to_string(e.repo.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.lines().any(|l| l == "/CLAUDE.local.md"),
        "{exclude}"
    );
    assert!(!git(&e.repo, &["status", "--porcelain"]).contains("CLAUDE.local.md"));
}

#[test]
fn byte_identical_local_md_entering_outputs_is_excluded() {
    let e = env();
    put(&e.repo.join("CLAUDE.local.md"), "same\n");
    let mut entries = BTreeMap::new();
    entries.insert(
        "_claude-local".to_string(),
        Entry::parse("_claude-local", "same\n", "claude-code").unwrap(),
    );
    let rep = adapter()
        .render(&e.ctx(), &entries, &mut ProjectState::default(), false)
        .unwrap();
    assert!(rep.written.is_empty());
    assert!(!git(&e.repo, &["status", "--porcelain"]).contains("CLAUDE.local.md"));
}

#[test]
fn local_md_outside_git_repo_is_written_without_exclude() {
    let e = env();
    std::fs::remove_dir_all(e.repo.join(".git")).unwrap();
    let mut entries = BTreeMap::new();
    entries.insert(
        "_claude-local".to_string(),
        Entry::parse("_claude-local", "x\n", "claude-code").unwrap(),
    );
    adapter()
        .render(&e.ctx(), &entries, &mut ProjectState::default(), false)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(e.repo.join("CLAUDE.local.md")).unwrap(),
        "x\n"
    );
    assert!(!e.repo.join(".git").exists());
}

/// collect -> to_text -> parse (as the vault stores it) -> render.
fn through_vault(c: &BTreeMap<String, Entry>) -> BTreeMap<String, Entry> {
    c.iter()
        .map(|(k, v)| {
            let back = Entry::parse(k, &v.to_text(), "claude-code").unwrap();
            assert_eq!(v.fingerprint(), back.fingerprint(), "{k}");
            (k.clone(), back)
        })
        .collect()
}

#[test]
fn vault_text_roundtrip_is_byte_stable() {
    let e = env();
    let rule = "---\npaths:\n  - \"src/**\"\n---\n\n# Rule\nbody\n";
    let local = "---\nname: x\n---\nlocal notes\n";
    let auto = "---\nname: A\ndescription: d\ntype: project\n---\n\nauto body\n";
    put(&e.home.join(".claude/rules/r.md"), rule);
    put(
        &e.home.join(".claude/CLAUDE.md"),
        "---\nfoo: bar\n---\nuser\n",
    );
    put(&e.repo.join("CLAUDE.local.md"), local);
    put(&e.mem().join("a.md"), auto);
    let a = adapter();
    for ctx in [e.global_ctx(), e.ctx()] {
        let c1 = a.collect(&ctx).unwrap();
        assert!(c1.warnings.is_empty(), "{:?}", c1.warnings);
        let mut st = ProjectState::default();
        // First render canonicalises auto-memory files (to_text form) and writes the index.
        a.render(&ctx, &c1.entries, &mut st, false).unwrap();
        let c1 = a.collect(&ctx).unwrap();
        let back = through_vault(&c1.entries);
        let rep = a.render(&ctx, &back, &mut st, false).unwrap();
        assert!(rep.written.is_empty(), "{:?}", rep.written);
        let c2 = a.collect(&ctx).unwrap();
        assert_eq!(fps(&c1.entries), fps(&c2.entries));
    }
    assert_eq!(
        std::fs::read_to_string(e.home.join(".claude/rules/r.md")).unwrap(),
        rule
    );
    assert_eq!(
        std::fs::read_to_string(e.repo.join("CLAUDE.local.md")).unwrap(),
        local
    );
    let auto_disk = std::fs::read_to_string(e.mem().join("a.md")).unwrap();
    assert!(auto_disk.ends_with("auto body\n"), "{auto_disk}");
}

#[test]
fn reserved_slugs_are_skipped_on_collect() {
    let e = env();
    let m = e.mem();
    put(&m.join("_claude-local.md"), "evil\n");
    put(&m.join("_claude-user.md"), "evil\n");
    put(&m.join("_rule-x.md"), "evil\n");
    put(&m.join("Memory.md"), "evil\n");
    put(&m.join("ok.md"), "fine\n");
    put(&e.repo.join("CLAUDE.local.md"), "real\n");
    let c = adapter().collect(&e.ctx()).unwrap();
    let keys: Vec<_> = c.entries.keys().cloned().collect();
    assert_eq!(keys, vec!["_claude-local", "ok"]);
    assert_eq!(c.entries["_claude-local"].body, "real\n");
    assert_eq!(c.warnings.len(), 4, "{:?}", c.warnings);
}

#[test]
fn render_skips_memory_slug_any_case() {
    let e = env();
    let mut entries = BTreeMap::new();
    for s in ["memory", "Memory", "ok"] {
        entries.insert(
            s.to_string(),
            Entry::parse(s, "x\n", "claude-code").unwrap(),
        );
    }
    adapter()
        .render(&e.ctx(), &entries, &mut ProjectState::default(), false)
        .unwrap();
    let index = std::fs::read_to_string(e.mem().join("MEMORY.md")).unwrap();
    assert!(index.contains("ok.md") && !index.to_lowercase().contains("(memory.md)"));
    assert!(!e.mem().join("memory.md").exists() || e.mem().join("MEMORY.md").exists());
    assert!(e.mem().join("ok.md").exists());
}

#[test]
fn collects_agent_text_that_is_not_strict_yaml() {
    let e = env();
    put(
        &e.mem().join("a.md"),
        "---\nname: a\ndescription: Tests: run make test first\ntype: decision\n---\nbody\n",
    );
    let set = adapter().collect(&e.ctx()).unwrap();
    assert!(set.skipped.is_empty(), "{:?}", set.warnings);
    let a = &set.entries["a"];
    assert_eq!(a.meta.description, "Tests: run make test first");
    assert_eq!(a.meta.r#type.as_str(), "decision");
}

#[test]
fn render_never_touches_skipped_slugs() {
    let e = env();
    let mut entries = BTreeMap::new();
    for s in ["a", "b"] {
        entries.insert(
            s.to_string(),
            Entry::parse(s, "x\n", "claude-code").unwrap(),
        );
    }
    let a = adapter();
    let mut st = ProjectState::default();
    a.render(&e.ctx(), &entries, &mut st, false).unwrap();
    put(&e.mem().join("a.md"), "unreadable a\u{200B}\n");
    put(&e.mem().join("b.md"), "unreadable b\u{200B}\n");
    let skipped = a.collect(&e.ctx()).unwrap().skipped;
    assert_eq!(skipped.len(), 2);
    entries.insert(
        "a".into(),
        Entry::parse("a", "remote\n", "claude-code").unwrap(),
    );
    entries.remove("b");
    let rep = a
        .render_skipping(&e.ctx(), &entries, &skipped, &mut st, true)
        .unwrap();
    assert!(
        rep.written
            .iter()
            .all(|p| p.file_name().unwrap() == "MEMORY.md"),
        "{rep:?}"
    );
    assert!(rep.removed.is_empty(), "{rep:?}");
    assert_eq!(
        std::fs::read_to_string(e.mem().join("a.md")).unwrap(),
        "unreadable a\u{200B}\n"
    );
    assert_eq!(
        std::fs::read_to_string(e.mem().join("b.md")).unwrap(),
        "unreadable b\u{200B}\n"
    );
    let idx = std::fs::read_to_string(e.mem().join("MEMORY.md")).unwrap();
    assert!(idx.contains("(a.md)") && idx.contains("(b.md)"), "{idx}");
}

#[test]
fn stale_file_changed_since_render_is_refused_not_removed() {
    let e = env();
    let mut entries = BTreeMap::new();
    for s in ["a", "b"] {
        entries.insert(
            s.to_string(),
            Entry::parse(s, "x\n", "claude-code").unwrap(),
        );
    }
    let a = adapter();
    let mut st = ProjectState::default();
    a.render(&e.ctx(), &entries, &mut st, false).unwrap();
    put(&e.mem().join("b.md"), "changed by hand\n");
    entries.remove("b");
    let rep = a.render(&e.ctx(), &entries, &mut st, false).unwrap();
    assert!(rep.removed.is_empty(), "{rep:?}");
    assert!(rep.refused.is_empty(), "{rep:?}");
    assert_eq!(rep.not_removed, vec![e.mem().join("b.md")]);
    assert!(e.mem().join("b.md").exists());
}

#[test]
fn stale_file_reformatted_but_unchanged_since_seen_is_removed() {
    let e = env();
    let mut entries = BTreeMap::new();
    for s in ["a", "b"] {
        entries.insert(
            s.to_string(),
            Entry::parse(
                s,
                &format!("---\nname: {s}\ndescription: about {s}\n---\nx\n"),
                "claude-code",
            )
            .unwrap(),
        );
    }
    let a = adapter();
    let mut st = ProjectState::default();
    a.render(&e.ctx(), &entries, &mut st, false).unwrap();
    // Same meaning, other bytes (quoted value): what the agent showed at the
    // last sync, recorded in seen.
    put(
        &e.mem().join("b.md"),
        "---\nname: \"b\"\ndescription: about b\n---\nx\n",
    );
    let shown = a.collect(&e.ctx()).unwrap().entries["b"].fingerprint();
    st.seen
        .entry("claude-code".into())
        .or_default()
        .insert("b".into(), shown);
    entries.remove("b");
    let rep = a.render(&e.ctx(), &entries, &mut st, false).unwrap();
    assert_eq!(rep.removed, vec![e.mem().join("b.md")], "{rep:?}");
    assert!(rep.not_removed.is_empty(), "{rep:?}");
    assert!(!e.mem().join("b.md").exists());
}

#[test]
fn foreign_memory_index_lines_are_kept() {
    let e = env();
    put(
        &e.mem().join("MEMORY.md"),
        "# My notes\n\nRead docs/arch.md first.\n- [Old](old.md) — gone\n- [Topic](topics/x.md) — sub\n",
    );
    let mut entries = BTreeMap::new();
    entries.insert(
        "a".to_string(),
        Entry::parse("a", "---\nname: A\ndescription: d\n---\nx\n", "claude-code").unwrap(),
    );
    let mut st = ProjectState::default();
    adapter()
        .render(&e.ctx(), &entries, &mut st, false)
        .unwrap();
    let idx = std::fs::read_to_string(e.mem().join("MEMORY.md")).unwrap();
    assert_eq!(
        idx,
        "# My notes\n\nRead docs/arch.md first.\n- [A](a.md) — d\n- [Topic](topics/x.md) — sub\n"
    );
    // Claude appends a note: kept on the next render, index regenerated.
    std::fs::write(e.mem().join("MEMORY.md"), format!("{idx}Later note\n")).unwrap();
    entries.insert(
        "b".to_string(),
        Entry::parse("b", "---\nname: B\ndescription: e\n---\ny\n", "claude-code").unwrap(),
    );
    adapter()
        .render(&e.ctx(), &entries, &mut st, false)
        .unwrap();
    let idx = std::fs::read_to_string(e.mem().join("MEMORY.md")).unwrap();
    assert_eq!(
        idx,
        "# My notes\n\nRead docs/arch.md first.\n- [A](a.md) — d\n- [B](b.md) — e\n- [Topic](topics/x.md) — sub\nLater note\n"
    );
}
