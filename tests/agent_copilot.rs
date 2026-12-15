use comb::agents::{AgentCtx, adapters, copilot};
use comb::config::UserConfig;
use comb::entry::{AgentFilter, Entry, MemoryType, Scope};
use comb::project::ProjectId;
use comb::state::ProjectState;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Env {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    ctx: AgentCtx,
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

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    let ctx = AgentCtx {
        home,
        repo_root: repo.clone(),
        project: ProjectId::from_name("app"),
        dry_run: false,
        global: false,
    };
    Env {
        _tmp: tmp,
        repo,
        ctx,
    }
}

impl Env {
    fn file(&self) -> PathBuf {
        self.repo
            .join(".github/instructions/comb-memory.instructions.md")
    }
}

fn adapter() -> Box<dyn comb::agents::Adapter> {
    store_adapter(false)
}

fn store_adapter(write_store: bool) -> Box<dyn comb::agents::Adapter> {
    let mut cfg = UserConfig::new("v");
    cfg.copilot_write_store = write_store;
    adapters(&["copilot".to_string()], &cfg).unwrap().remove(0)
}

fn entry(slug: &str, ty: MemoryType, updated: &str, desc: &str, body: &str) -> Entry {
    let mut e = Entry::parse(slug, &format!("{body}\n"), "claude-code").unwrap();
    e.meta.r#type = ty;
    e.meta.updated = updated.into();
    e.meta.description = desc.into();
    e.meta.scope = Scope::Project;
    e
}

fn map(es: Vec<Entry>) -> BTreeMap<String, Entry> {
    es.into_iter().map(|e| (e.slug.clone(), e)).collect()
}

const HEADER: &str = "---\napplyTo: \"**\"\n---\n<!-- Généré par comb depuis la mémoire du projet. Ne pas éditer : vos modifications seraient refusées au prochain rendu. -->\n";

#[test]
fn detect_mode_is_fallback() {
    let e = env();
    assert_eq!(copilot::detect_mode(&e.repo), copilot::Mode::Fallback);
    let set = adapter().collect(&e.ctx).unwrap();
    assert!(set.entries.is_empty());
    assert!(set.reliable, "absent store is reliable (nothing there)");
}

#[test]
fn fallback_file_is_excluded_from_git() {
    let e = env();
    let es = map(vec![entry("a", MemoryType::Project, "", "d", "body a")]);
    let mut st = ProjectState::default();
    let r = adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    assert_eq!(r.written, vec![e.file()]);
    assert!(e.file().is_file());
    assert_eq!(git(&e.repo, &["status", "--porcelain"]), "");
    let text = std::fs::read_to_string(e.file()).unwrap();
    assert!(text.starts_with(HEADER), "{text}");
    assert!(text.contains("## a\n\nbody a\n"));
    // idempotent
    let r2 = adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    assert!(r2.written.is_empty() && r2.refused.is_empty());
}

#[test]
fn fallback_orders_by_type_then_date() {
    let e = env();
    let es = map(vec![
        entry(
            "r1",
            MemoryType::Reference,
            "2026-01-01T00:00:00Z",
            "d",
            "B-r1",
        ),
        entry("u1", MemoryType::User, "2026-01-02T00:00:00Z", "d", "B-u1"),
        entry(
            "p-old",
            MemoryType::Project,
            "2026-01-01T00:00:00Z",
            "d",
            "B-pold",
        ),
        entry(
            "p-new",
            MemoryType::Project,
            "2026-03-01T00:00:00Z",
            "d",
            "B-pnew",
        ),
        entry("f-none", MemoryType::Feedback, "", "d", "B-fnone"),
        entry(
            "f-dated",
            MemoryType::Feedback,
            "2026-02-01T00:00:00Z",
            "d",
            "B-fdated",
        ),
    ]);
    let mut st = ProjectState::default();
    adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    let text = std::fs::read_to_string(e.file()).unwrap();
    let pos: Vec<usize> = ["B-fdated", "B-fnone", "B-pnew", "B-pold", "B-u1", "B-r1"]
        .iter()
        .map(|s| text.find(s).unwrap())
        .collect();
    assert!(pos.windows(2).all(|w| w[0] < w[1]), "{text}");
}

#[test]
fn fallback_respects_16k_budget() {
    let e = env();
    let big = "x".repeat(6000);
    let es = map(vec![
        entry(
            "a",
            MemoryType::Feedback,
            "2026-03-01T00:00:00Z",
            "desc-a",
            &big,
        ),
        entry(
            "b",
            MemoryType::Feedback,
            "2026-02-01T00:00:00Z",
            "desc-b",
            &big,
        ),
        entry(
            "c",
            MemoryType::Feedback,
            "2026-01-01T00:00:00Z",
            "desc-c",
            &big,
        ),
        entry(
            "d",
            MemoryType::Project,
            "2026-01-01T00:00:00Z",
            "desc-d",
            "small body d",
        ),
    ]);
    let mut st = ProjectState::default();
    adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    let text = std::fs::read_to_string(e.file()).unwrap();
    assert!(text.len() <= 16384, "{}", text.len());
    assert!(text.contains(&format!("## a\n\n{big}\n")));
    assert!(text.contains(&format!("## b\n\n{big}\n")));
    assert!(text.contains("## c\n\ndesc-c\n"));
    assert!(text.contains("## d\n\ndesc-d\n"));
    assert!(!text.contains("small body d"));
}

#[test]
fn budget_truncates_list_when_descriptions_do_not_fit() {
    let e = env();
    let es: Vec<Entry> = (0..2000)
        .map(|i| {
            entry(
                &format!("s{i:04}"),
                MemoryType::Project,
                "",
                "some description",
                "body",
            )
        })
        .collect();
    let mut st = ProjectState::default();
    adapter().render(&e.ctx, &map(es), &mut st, false).unwrap();
    let text = std::fs::read_to_string(e.file()).unwrap();
    assert!(text.len() <= 16384 && text.len() > 15000);
    assert!(text.contains("## s0000"));
    assert!(!text.contains("## s1999"));
}

#[test]
fn hand_edited_render_is_refused() {
    let e = env();
    let es = map(vec![entry("a", MemoryType::Project, "", "d", "one")]);
    let mut st = ProjectState::default();
    adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    std::fs::write(e.file(), "mine\n").unwrap();
    let es2 = map(vec![entry("a", MemoryType::Project, "", "d", "two")]);
    let r = adapter().render(&e.ctx, &es2, &mut st, false).unwrap();
    assert_eq!(r.refused, vec![e.file()]);
    assert!(r.written.is_empty());
    assert_eq!(std::fs::read_to_string(e.file()).unwrap(), "mine\n");
}

#[test]
fn foreign_file_at_path_is_refused() {
    let e = env();
    std::fs::create_dir_all(e.file().parent().unwrap()).unwrap();
    std::fs::write(e.file(), "someone else\n").unwrap();
    let es = map(vec![entry("a", MemoryType::Project, "", "d", "one")]);
    let mut st = ProjectState::default();
    let r = adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    assert_eq!(r.refused, vec![e.file()]);
    assert_eq!(std::fs::read_to_string(e.file()).unwrap(), "someone else\n");
}

#[test]
fn force_overwrites_hand_edit() {
    let e = env();
    let es = map(vec![entry("a", MemoryType::Project, "", "d", "one")]);
    let mut st = ProjectState::default();
    adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    std::fs::write(e.file(), "mine\n").unwrap();
    let r = adapter().render(&e.ctx, &es, &mut st, true).unwrap();
    assert_eq!(r.written, vec![e.file()]);
    assert!(std::fs::read_to_string(e.file()).unwrap().contains("one"));
}

#[test]
fn empty_set_removes_only_unmodified_own_file() {
    let e = env();
    let es = map(vec![entry("a", MemoryType::Project, "", "d", "one")]);
    let mut st = ProjectState::default();
    adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    let r = adapter()
        .render(&e.ctx, &BTreeMap::new(), &mut st, false)
        .unwrap();
    assert_eq!(r.removed, vec![e.file()]);
    assert!(!e.file().exists() && st.outputs.is_empty());
    // modified: left alone
    adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    std::fs::write(e.file(), "mine\n").unwrap();
    let r = adapter()
        .render(&e.ctx, &BTreeMap::new(), &mut st, false)
        .unwrap();
    assert!(r.removed.is_empty());
    assert!(e.file().exists());
    // foreign: left alone
    let e2 = env();
    std::fs::create_dir_all(e2.file().parent().unwrap()).unwrap();
    std::fs::write(e2.file(), "x\n").unwrap();
    let mut st2 = ProjectState::default();
    adapter()
        .render(&e2.ctx, &BTreeMap::new(), &mut st2, false)
        .unwrap();
    assert!(e2.file().exists());
}

#[test]
fn agent_filter_and_global_and_dry_run() {
    let e = env();
    let mut only_claude = entry("c", MemoryType::Project, "", "d", "claude only");
    only_claude.meta.agents = AgentFilter::Only(vec!["claude-code".into()]);
    let es = map(vec![
        only_claude,
        entry("a", MemoryType::Project, "", "d", "for all"),
    ]);
    let mut st = ProjectState::default();
    let dry = AgentCtx {
        dry_run: true,
        ..env().ctx
    };
    let r = adapter()
        .render(
            &AgentCtx {
                repo_root: e.repo.clone(),
                ..dry
            },
            &es,
            &mut st,
            false,
        )
        .unwrap();
    assert_eq!(r.written, vec![e.file()]);
    assert!(!e.file().exists() && st.outputs.is_empty());
    assert_eq!(
        std::fs::read_dir(e.repo.join(".git/info")).unwrap().count(),
        1
    );

    adapter().render(&e.ctx, &es, &mut st, false).unwrap();
    let text = std::fs::read_to_string(e.file()).unwrap();
    assert!(text.contains("for all") && !text.contains("claude only"));

    let g = AgentCtx {
        global: true,
        project: ProjectId::global(),
        ..env().ctx
    };
    let e3 = env();
    let g = AgentCtx {
        repo_root: e3.repo.clone(),
        ..g
    };
    let mut st3 = ProjectState::default();
    let r = adapter().render(&g, &es, &mut st3, false).unwrap();
    assert_eq!(r, Default::default());
    assert!(!e3.file().exists());
}

// ---- Task 9: local store `.github/copilot-memories.jsonl` ----

const FIXTURE: &str = include_str!("fixtures/copilot-memories.jsonl");

impl Env {
    fn store(&self) -> PathBuf {
        self.repo.join(".github/copilot-memories.jsonl")
    }

    fn put_store(&self, text: &str) {
        std::fs::create_dir_all(self.repo.join(".github")).unwrap();
        std::fs::write(self.store(), text).unwrap();
    }
}

fn hash8(line: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(line.as_bytes()))[..8].to_string()
}

fn exclude_lines(repo: &Path) -> Vec<String> {
    std::fs::read_to_string(repo.join(".git/info/exclude"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn detects_store_mode_from_fixture() {
    let e = env();
    let d = copilot::detect(&e.repo);
    assert_eq!(d.mode, copilot::Mode::Fallback);
    assert!(d.schema.is_none() && d.reason.is_some());

    e.put_store(FIXTURE);
    let d = copilot::detect(&e.repo);
    assert_eq!(d.mode, copilot::Mode::Store);
    assert_eq!(
        d.schema,
        Some(copilot::StoreSchema {
            text_key: "content".into(),
            id_key: Some("id".into()),
        })
    );
    assert_eq!(d.reason, None);
    assert_eq!(copilot::detect_mode(&e.repo), copilot::Mode::Store);

    // other candidate keys, blank lines ignored, id absent on one line
    e.put_store(
        "{\"uuid\":\"u1\",\"fact\":\"a\",\"text\":1}\n\n{\"fact\":\"b\",\"uuid\":\"u2\"}\n",
    );
    let d = copilot::detect(&e.repo);
    assert_eq!(d.mode, copilot::Mode::Store);
    assert_eq!(
        d.schema,
        Some(copilot::StoreSchema {
            text_key: "fact".into(),
            id_key: Some("uuid".into()),
        })
    );
    e.put_store("{\"id\":\"1\",\"memory\":\"a\"}\n{\"memory\":\"b\"}\n");
    assert_eq!(
        copilot::detect(&e.repo).schema,
        Some(copilot::StoreSchema {
            text_key: "memory".into(),
            id_key: None,
        })
    );
}

#[test]
fn malformed_line_falls_back_with_reason() {
    let e = env();
    for bad in [
        format!("{FIXTURE}not json\n"),
        format!("{FIXTURE}[1, 2]\n"),
        format!("{FIXTURE}{{\"id\":\"m-003\",\"note\":\"no text key\"}}\n"),
        "\n\n".to_string(),
    ] {
        e.put_store(&bad);
        let d = copilot::detect(&e.repo);
        assert_eq!(d.mode, copilot::Mode::Fallback, "{bad}");
        assert!(d.schema.is_none());
        let reason = d.reason.expect("a reason");
        assert!(!reason.is_empty());
        let set = adapter().collect(&e.ctx).unwrap();
        assert!(set.entries.is_empty());
        assert!(!set.reliable, "{bad}");
        assert_eq!(set.warnings.len(), 1, "{:?}", set.warnings);
        assert!(set.warnings[0].contains(&reason), "{:?}", set.warnings);
    }
    e.put_store(&format!("{FIXTURE}not json\n"));
    assert!(copilot::detect(&e.repo).reason.unwrap().contains("line 3"));
}

#[test]
fn collects_copilot_lines_as_entries() {
    let e = env();
    e.put_store(FIXTURE);
    let set = adapter().collect(&e.ctx).unwrap();
    assert!(set.warnings.is_empty(), "{:?}", set.warnings);
    assert!(set.reliable);
    assert!(!adapter().carries_meta());
    let slugs: Vec<&str> = set.entries.keys().map(String::as_str).collect();
    assert_eq!(slugs, ["copilot-m-001", "copilot-m-002"]);
    let a = &set.entries["copilot-m-001"];
    assert_eq!(a.slug, "copilot-m-001");
    assert_eq!(a.body, "Use pnpm, not npm.\n");
    assert_eq!(a.meta.name, "copilot-m-001");
    assert_eq!(a.meta.description, "Use pnpm, not npm.");
    assert_eq!(a.meta.source, "copilot");
    assert_eq!(a.meta.r#type, MemoryType::Project);
    assert_eq!(a.meta.scope, Scope::Project);
    assert_eq!(a.meta.agents, AgentFilter::All);
    assert!(!a.meta.updated.is_empty());

    // no id, an id that is not a valid slug, an invisible character
    let no_id = r#"{"content":"first line\nsecond line"}"#;
    let bad_id = r#"{"id":"a/b","content":"x"}"#;
    let hidden = "{\"id\":\"h\",\"content\":\"a\u{200B}b\"}";
    e.put_store(&format!("{no_id}\r\n{bad_id}\n{hidden}\n"));
    let set = adapter().collect(&e.ctx).unwrap();
    let slugs: Vec<String> = set.entries.keys().cloned().collect();
    let mut want = vec![
        format!("copilot-{}", hash8(no_id)),
        format!("copilot-{}", hash8(bad_id)),
    ];
    want.sort();
    assert_eq!(slugs, want);
    let n = &set.entries[&format!("copilot-{}", hash8(no_id))];
    assert_eq!(n.body, "first line\nsecond line\n");
    assert_eq!(n.meta.description, "first line");
    assert_eq!(set.warnings.len(), 1, "{:?}", set.warnings);
    assert!(set.warnings[0].contains("invisible"), "{:?}", set.warnings);
}

#[test]
fn copilot_bad_line_is_skipped_not_deleted() {
    let e = env();
    let hidden = "{\"id\":\"h\",\"content\":\"a\u{200B}b\"}";
    let ok = r#"{"id":"k","content":"fine"}"#;
    e.put_store(&format!("{ok}\n{hidden}\n"));
    let set = adapter().collect(&e.ctx).unwrap();
    assert!(set.reliable);
    assert_eq!(set.skipped.iter().collect::<Vec<_>>(), ["copilot-h"]);
    // a comb_slug that is invalid: identity unknown → unreliable
    let bad = r#"{"id":"z","content":"x","comb_slug":"a/b"}"#;
    e.put_store(&format!("{ok}\n{bad}\n"));
    let set = adapter().collect(&e.ctx).unwrap();
    assert!(!set.reliable);
    assert!(set.skipped.is_empty());
}

fn claude_entry(slug: &str, body: &str) -> Entry {
    entry(slug, MemoryType::Feedback, "", "d", body)
}

#[test]
fn comb_written_lines_are_not_duplicated() {
    let e = env();
    e.put_store(FIXTURE);
    let a = store_adapter(true);
    let mut es = a.collect(&e.ctx).unwrap().entries;
    es.insert(
        "use-tabs".into(),
        claude_entry("use-tabs", "Always use tabs."),
    );
    let mut st = ProjectState::default();
    let r = a.render(&e.ctx, &es, &mut st, false).unwrap();
    assert_eq!(r.written, vec![e.store()]);
    assert!(!e.file().exists());
    let text = std::fs::read_to_string(e.store()).unwrap();
    assert_eq!(
        text,
        format!(
            "{FIXTURE}{}\n",
            r#"{"content":"Always use tabs.","id":"use-tabs","comb_slug":"use-tabs","comb_source":"claude-code"}"#
        )
    );
    assert!(st.outputs.contains_key(&e.store()));

    let set = a.collect(&e.ctx).unwrap();
    assert!(set.warnings.is_empty(), "{:?}", set.warnings);
    let slugs: Vec<&str> = set.entries.keys().map(String::as_str).collect();
    assert_eq!(slugs, ["copilot-m-001", "copilot-m-002", "use-tabs"]);
    let t = &set.entries["use-tabs"];
    assert_eq!(t.meta.source, "claude-code");
    assert_eq!(t.body, "Always use tabs.\n");

    // idempotent: same set, nothing written, bytes unchanged
    let r = a.render(&e.ctx, &es, &mut st, false).unwrap();
    assert_eq!(r, Default::default());
    assert_eq!(std::fs::read_to_string(e.store()).unwrap(), text);

    // a comb line whose comb_slug is invalid is skipped with a warning
    e.put_store(&format!(
        "{FIXTURE}{}\n",
        r#"{"content":"x","comb_slug":"../evil","comb_source":"claude-code"}"#
    ));
    let set = a.collect(&e.ctx).unwrap();
    assert_eq!(set.entries.len(), 2);
    assert_eq!(set.warnings.len(), 1, "{:?}", set.warnings);
}

#[test]
fn untouched_copilot_lines_are_byte_identical() {
    let e = env();
    let l1 = r#"{ "id" : "m-001",  "content":"keep me" , "extra": [1, 2.50] }"#;
    let l2 = r#"{"content":"drop me","id":"m-002"}"#;
    let l3 = r#"{"zeta":true,"content":"old text","id":"m-003","alpha":null}"#;
    e.put_store(&format!("{l1}\n{l2}\n{l3}\n"));
    let a = store_adapter(true);
    let mut es = a.collect(&e.ctx).unwrap().entries;
    es.remove("copilot-m-002");
    es.get_mut("copilot-m-003").unwrap().body = "new text\n".into();
    let mut st = ProjectState::default();
    a.render(&e.ctx, &es, &mut st, false).unwrap();
    let text = std::fs::read_to_string(e.store()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0], l1);
    // edited in the vault: text replaced, other keys kept in their order
    assert_eq!(
        lines[1],
        r#"{"zeta":true,"content":"new text","id":"m-003","alpha":null}"#
    );
    // an unchanged store is left alone (no rewrite)
    let before = std::fs::metadata(e.store()).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let es = a.collect(&e.ctx).unwrap().entries;
    let r = a.render(&e.ctx, &es, &mut st, false).unwrap();
    assert!(r.written.is_empty());
    let after = std::fs::metadata(e.store()).unwrap().modified().unwrap();
    assert_eq!(before, after);
}

#[test]
fn store_file_is_excluded_from_git() {
    let want = "/.github/copilot-memories.jsonl".to_string();
    // seen by collect
    let e = env();
    e.put_store(FIXTURE);
    adapter().collect(&e.ctx).unwrap();
    assert!(exclude_lines(&e.repo).contains(&want));
    assert_eq!(git(&e.repo, &["status", "--porcelain"]), "");
    // seen by render (write_store off)
    let e = env();
    e.put_store(FIXTURE);
    let mut st = ProjectState::default();
    adapter()
        .render(&e.ctx, &BTreeMap::new(), &mut st, false)
        .unwrap();
    assert!(exclude_lines(&e.repo).contains(&want));
    // seen by render (write_store on)
    let e = env();
    e.put_store(FIXTURE);
    store_adapter(true)
        .render(&e.ctx, &BTreeMap::new(), &mut st, false)
        .unwrap();
    assert!(exclude_lines(&e.repo).contains(&want));
    // outside any git repository there is nothing to exclude from
    let e = env();
    e.put_store(FIXTURE);
    std::fs::remove_dir_all(e.repo.join(".git")).unwrap();
    assert!(adapter().collect(&e.ctx).is_ok());
}

#[test]
fn write_store_off_never_touches_store_and_renders_missing_via_fallback() {
    let e = env();
    e.put_store(FIXTURE);
    let a = adapter();
    let mut es = a.collect(&e.ctx).unwrap().entries;
    let mut st = ProjectState::default();

    // everything already in the store: no fallback file
    let r = a.render(&e.ctx, &es, &mut st, false).unwrap();
    assert!(r.written.is_empty(), "{r:?}");
    assert!(!e.file().exists());

    es.insert(
        "use-tabs".into(),
        claude_entry("use-tabs", "Always use tabs."),
    );
    let mut other = es["copilot-m-001"].clone();
    other.slug = "copilot-m-999".into();
    other.meta.name = "copilot-m-999".into();
    other.body = "From the other machine.\n".into();
    es.insert(other.slug.clone(), other);
    es.remove("copilot-m-002"); // deleted elsewhere: store still untouched
    let r = a.render(&e.ctx, &es, &mut st, false).unwrap();
    assert_eq!(r.written, vec![e.file()]);
    assert_eq!(std::fs::read_to_string(e.store()).unwrap(), FIXTURE);
    let text = std::fs::read_to_string(e.file()).unwrap();
    assert!(text.contains("Always use tabs."), "{text}");
    assert!(text.contains("From the other machine."), "{text}");
    assert!(!text.contains("Use pnpm"), "{text}");
    assert!(!st.outputs.contains_key(&e.store()));

    // back to only store entries: owned fallback file removed
    let es = a.collect(&e.ctx).unwrap().entries;
    let r = a.render(&e.ctx, &es, &mut st, false).unwrap();
    assert_eq!(r.removed, vec![e.file()]);
    assert!(!e.file().exists());
}

#[test]
fn write_store_on_removes_owned_fallback_and_respects_dry_run() {
    let e = env();
    let es = map(vec![claude_entry("use-tabs", "Always use tabs.")]);
    let mut st = ProjectState::default();
    store_adapter(true)
        .render(&e.ctx, &es, &mut st, false)
        .unwrap();
    assert!(e.file().exists()); // no store yet: fallback

    e.put_store(FIXTURE);
    let a = store_adapter(true);
    let mut all = a.collect(&e.ctx).unwrap().entries;
    all.extend(es);
    let dry = AgentCtx {
        dry_run: true,
        ..env().ctx
    };
    let dry = AgentCtx {
        repo_root: e.repo.clone(),
        ..dry
    };
    let mut st_dry = st.clone();
    let r = a.render(&dry, &all, &mut st_dry, false).unwrap();
    assert_eq!(r.written, vec![e.store()]);
    assert_eq!(std::fs::read_to_string(e.store()).unwrap(), FIXTURE);
    assert!(e.file().exists());
    assert_eq!(st_dry, st);

    let r = a.render(&e.ctx, &all, &mut st, false).unwrap();
    assert_eq!(r.written, vec![e.store()]);
    assert_eq!(r.removed, vec![e.file()]);
    assert!(!e.file().exists());
    assert!(
        std::fs::read_to_string(e.store())
            .unwrap()
            .contains(r#""comb_slug":"use-tabs""#)
    );
}

#[test]
fn global_project_ignores_store() {
    let e = env();
    e.put_store(FIXTURE);
    let g = AgentCtx {
        global: true,
        project: ProjectId::global(),
        ..env().ctx
    };
    let g = AgentCtx {
        repo_root: e.repo.clone(),
        ..g
    };
    let a = store_adapter(true);
    assert!(a.collect(&g).unwrap().entries.is_empty());
    let es = map(vec![claude_entry("use-tabs", "x")]);
    let mut st = ProjectState::default();
    assert_eq!(
        a.render(&g, &es, &mut st, false).unwrap(),
        Default::default()
    );
    assert_eq!(std::fs::read_to_string(e.store()).unwrap(), FIXTURE);
}

#[test]
fn skipped_store_line_is_kept_and_not_duplicated() {
    let e = env();
    let hidden = "{\"id\":\"h\",\"content\":\"a\u{200B}b\"}";
    let ok = r#"{"id":"k","content":"fine"}"#;
    e.put_store(&format!("{ok}\n{hidden}\n"));
    let a = store_adapter(true);
    let set = a.collect(&e.ctx).unwrap();
    let mut es = set.entries.clone();
    // the vault still has its last readable version
    es.insert("copilot-h".into(), claude_entry("copilot-h", "old h"));
    let mut st = ProjectState::default();
    a.render_skipping(&e.ctx, &es, &set.skipped, &mut st, false)
        .unwrap();
    let text = std::fs::read_to_string(e.store()).unwrap();
    assert_eq!(text, format!("{ok}\n{hidden}\n"));
    // fallback mode: the skipped slug is not shown either
    let a = adapter();
    a.render_skipping(&e.ctx, &es, &set.skipped, &mut st, false)
        .unwrap();
    assert!(!e.file().exists() || !std::fs::read_to_string(e.file()).unwrap().contains("old h"));
}
