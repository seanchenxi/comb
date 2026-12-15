mod common;

use comb::codec::Plain;
use comb::dirs::Dirs;
use comb::entry::Entry;
use comb::git::Git;
use comb::project::ProjectId;
use comb::vault::{ProjectMeta, Vault};
use common::Sandbox;
use std::collections::BTreeMap;

fn open(sb: &Sandbox) -> Vault {
    let dirs = Dirs::from_root(Some(sb.comb_home.clone())).unwrap();
    dirs.ensure().unwrap();
    let env: Vec<_> = sb
        .git_env()
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    Vault::open_or_clone_with(&dirs, sb.vault_bare.to_str().unwrap(), &env, None).unwrap()
}

fn entry(slug: &str, body: &str) -> Entry {
    Entry::parse(slug, body, "test").unwrap()
}

fn meta(id: &ProjectId) -> ProjectMeta {
    ProjectMeta {
        id: id.clone(),
        name: "App".into(),
        remote: Some("github.com/Xi/App".into()),
    }
}

fn set(entries: &[Entry]) -> BTreeMap<String, Entry> {
    entries
        .iter()
        .map(|e| (e.slug.clone(), e.clone()))
        .collect()
}

#[test]
fn init_empty_remote_writes_vault_yaml() {
    let sb = Sandbox::new();
    let v = open(&sb);
    let yaml = std::fs::read_to_string(v.git().dir().join("comb.vault.yaml")).unwrap();
    assert_eq!(yaml, "format: 1\nencryption: none\n");
    // pushed to the bare remote
    let bare = Git::open(&sb.vault_bare);
    assert!(bare.head().unwrap().is_some());
    // reopening works
    let again = open(&sb);
    assert_eq!(again.git().head().unwrap(), v.git().head().unwrap());
}

#[test]
fn entries_roundtrip_through_vault() {
    let sb = Sandbox::new();
    let v = open(&sb);
    let id = ProjectId::from_name("app");
    let entries = set(&[entry("a", "alpha\n"), entry("b", "beta\n")]);
    v.write_entries(&id, &meta(&id), &entries, &Default::default())
        .unwrap();
    let dir = v.git().dir().join("p").join(id.as_str());
    assert!(dir.join("entries/a.md").exists());
    assert!(dir.join("project.yaml").exists());
    let read = v.read_entries(&id).unwrap();
    assert!(read.warnings.is_empty());
    assert_eq!(read.entries, entries);
    let projects = v.list_projects().unwrap();
    assert_eq!(projects, vec![meta(&id)]);
    assert!(
        v.read_entries(&ProjectId::from_name("none"))
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn removed_slug_is_deleted_from_vault() {
    let sb = Sandbox::new();
    let v = open(&sb);
    let id = ProjectId::from_name("app");
    v.write_entries(
        &id,
        &meta(&id),
        &set(&[entry("a", "x\n"), entry("b", "y\n")]),
        &Default::default(),
    )
    .unwrap();
    v.write_entries(
        &id,
        &meta(&id),
        &set(&[entry("a", "x\n")]),
        &Default::default(),
    )
    .unwrap();
    let dir = v.git().dir().join("p").join(id.as_str()).join("entries");
    assert!(dir.join("a.md").exists());
    assert!(!dir.join("b.md").exists());
}

#[test]
fn entry_with_hidden_char_is_skipped() {
    let sb = Sandbox::new();
    let v = open(&sb);
    let id = ProjectId::from_name("app");
    v.write_entries(
        &id,
        &meta(&id),
        &set(&[entry("a", "x\n")]),
        &Default::default(),
    )
    .unwrap();
    let dir = v.git().dir().join("p").join(id.as_str()).join("entries");
    std::fs::write(dir.join("bad.md"), "hi\u{200B}there\n").unwrap();
    let read = v.read_entries(&id).unwrap();
    assert_eq!(read.entries.keys().collect::<Vec<_>>(), vec!["a"]);
    assert_eq!(read.warnings.len(), 1);
    assert!(read.warnings[0].contains("bad"), "{:?}", read.warnings);
    assert!(read.skipped.contains("bad"), "{:?}", read.skipped);
}

#[test]
fn kept_slugs_are_neither_written_nor_removed() {
    let sb = Sandbox::new();
    let v = open(&sb);
    let id = ProjectId::from_name("app");
    let dir = v.git().dir().join("p").join(id.as_str()).join("entries");
    v.write_entries(
        &id,
        &meta(&id),
        &set(&[entry("a", "x\n")]),
        &Default::default(),
    )
    .unwrap();
    std::fs::write(dir.join("bad.md"), "hi\u{200B}there\n").unwrap();
    let keep: std::collections::BTreeSet<String> = ["bad".to_string(), "a".to_string()].into();
    v.write_entries(&id, &meta(&id), &set(&[entry("a", "changed\n")]), &keep)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("bad.md")).unwrap(),
        "hi\u{200B}there\n"
    );
    assert!(
        std::fs::read_to_string(dir.join("a.md"))
            .unwrap()
            .contains("x")
    );
}

#[test]
fn network_timeout_applies_to_network_handle_only() {
    let sb = Sandbox::new();
    let dirs = Dirs::from_root(Some(sb.comb_home.clone())).unwrap();
    dirs.ensure().unwrap();
    let env: Vec<_> = sb
        .git_env()
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    let t = std::time::Duration::from_secs(7);
    let v =
        Vault::open_or_clone_with(&dirs, sb.vault_bare.to_str().unwrap(), &env, Some(t)).unwrap();
    assert_eq!(v.git().timeout(), None);
    assert_eq!(v.net().timeout(), Some(t));
}

#[test]
fn unknown_vault_encryption_is_error() {
    let sb = Sandbox::new();
    let v = open(&sb);
    std::fs::write(
        v.git().dir().join("comb.vault.yaml"),
        "format: 1\nencryption: age\n",
    )
    .unwrap();
    let dirs = Dirs::from_root(Some(sb.comb_home.clone())).unwrap();
    let err = Vault::open_or_clone(&dirs, sb.vault_bare.to_str().unwrap(), None)
        .err()
        .expect("must fail");
    assert!(err.to_string().contains("age"), "{err}");
    let _ = Plain;
}

fn try_open(sb: &Sandbox) -> anyhow::Result<Vault> {
    let dirs = Dirs::from_root(Some(sb.comb_home.clone())).unwrap();
    dirs.ensure().unwrap();
    let env: Vec<_> = sb
        .git_env()
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    Vault::open_or_clone_with(&dirs, sb.vault_bare.to_str().unwrap(), &env, None)
}

#[test]
fn second_machine_clones_populated_vault_with_master_default_head() {
    let sb = Sandbox::new();
    // Bare remote whose default branch is master, while comb pushes main.
    std::fs::remove_dir_all(&sb.vault_bare).unwrap();
    std::fs::create_dir(&sb.vault_bare).unwrap();
    let st = std::process::Command::new("git")
        .args(["init", "--bare", "-b", "master"])
        .current_dir(&sb.vault_bare)
        .envs(sb.git_env())
        .output()
        .unwrap();
    assert!(st.status.success());
    let a = open(&sb);
    let id = ProjectId::from_name("app");
    let entries = set(&[entry("a", "alpha\n")]);
    a.write_entries(&id, &meta(&id), &entries, &Default::default())
        .unwrap();
    a.git().commit_all("add").unwrap();
    a.git().push().unwrap();

    let sb2 = sb.second_machine();
    let b = open(&sb2);
    let yaml = std::fs::read_to_string(b.git().dir().join("comb.vault.yaml")).unwrap();
    assert_eq!(yaml, "format: 1\nencryption: none\n");
    assert_eq!(b.read_entries(&id).unwrap().entries, entries);
    assert_eq!(b.git().head().unwrap(), a.git().head().unwrap());
}

#[test]
fn failed_first_push_is_retried_on_next_open() {
    let sb = Sandbox::new();
    let dirs = Dirs::from_root(Some(sb.comb_home.clone())).unwrap();
    dirs.ensure().unwrap();
    let st = std::process::Command::new("git")
        .args(["clone", "--quiet"])
        .arg(&sb.vault_bare)
        .arg(dirs.data.join("vault"))
        .envs(sb.git_env())
        .output()
        .unwrap();
    assert!(st.status.success());
    let moved = sb.vault_bare.with_extension("away");
    std::fs::rename(&sb.vault_bare, &moved).unwrap();
    assert!(try_open(&sb).is_err());
    std::fs::rename(&moved, &sb.vault_bare).unwrap();
    let v = try_open(&sb).unwrap();
    assert!(Git::open(&sb.vault_bare).head().unwrap().is_some());
    assert_eq!(v.git().ahead_count().unwrap(), 0);
}

#[test]
fn invalid_slugs_are_rejected_and_skipped() {
    let sb = Sandbox::new();
    let v = open(&sb);
    let id = ProjectId::from_name("app");
    let bad = set(&[entry("../evil", "x\n")]);
    assert!(
        v.write_entries(&id, &meta(&id), &bad, &Default::default())
            .is_err()
    );
    v.write_entries(
        &id,
        &meta(&id),
        &set(&[entry("a", "x\n")]),
        &Default::default(),
    )
    .unwrap();
    let dir = v.git().dir().join("p").join(id.as_str()).join("entries");
    std::fs::write(dir.join(".dot.md"), "x\n").unwrap();
    let read = v.read_entries(&id).unwrap();
    assert_eq!(read.entries.keys().collect::<Vec<_>>(), vec!["a"]);
    assert_eq!(read.warnings.len(), 1);
}
