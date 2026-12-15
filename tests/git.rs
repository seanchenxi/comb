mod common;

use comb::git::{Git, PushOutcome};
use common::Sandbox;

fn clone_of(sb: &Sandbox, name: &str) -> Git {
    let dest = sb.comb_home.join(name);
    let mut g = Git::clone(sb.vault_bare.to_str().unwrap(), &dest, None).unwrap();
    for (k, v) in sb.git_env() {
        g = g.with_env(k, v);
    }
    g
}

fn write_commit(g: &Git, file: &str, msg: &str) -> Option<String> {
    std::fs::write(g.dir().join(file), msg).unwrap();
    g.commit_all(msg).unwrap()
}

#[test]
fn commit_all_returns_none_when_clean() {
    let sb = Sandbox::new();
    let g = clone_of(&sb, "a");
    assert_eq!(g.commit_all("nothing").unwrap(), None);
    assert!(write_commit(&g, "f.txt", "one").is_some());
    assert_eq!(g.commit_all("again").unwrap(), None);
    assert_eq!(g.head().unwrap().unwrap().len(), 40);
}

#[test]
fn push_rejected_when_remote_moved() {
    let sb = Sandbox::new();
    let a = clone_of(&sb, "a");
    let b = clone_of(&sb, "b");
    write_commit(&a, "a.txt", "from a");
    assert_eq!(a.push().unwrap(), PushOutcome::Pushed);
    assert_eq!(a.push().unwrap(), PushOutcome::NothingToPush);
    write_commit(&b, "b.txt", "from b");
    assert_eq!(b.push().unwrap(), PushOutcome::Rejected);
    // a fresh clone sees the pushed commit and has nothing to fast-forward
    let c = clone_of(&sb, "c");
    assert!(!c.fast_forward().unwrap());
    c.fetch().unwrap();
    assert_eq!(c.head().unwrap(), a.head().unwrap());
}

#[test]
fn fast_forward_moves_head_and_never_merges() {
    let sb = Sandbox::new();
    let a = clone_of(&sb, "a");
    let b = clone_of(&sb, "b");
    assert!(!b.fast_forward().unwrap(), "empty remote");
    write_commit(&a, "a.txt", "from a");
    a.push().unwrap();
    b.fetch().unwrap();
    assert_eq!(b.remote_head().unwrap(), a.head().unwrap());
    assert!(b.fast_forward().unwrap());
    assert_eq!(b.head().unwrap(), a.head().unwrap());
    assert!(!b.fast_forward().unwrap());
    // diverge: ff-only must fail rather than create a merge commit
    write_commit(&a, "a2.txt", "a2");
    a.push().unwrap();
    write_commit(&b, "b.txt", "b");
    b.fetch().unwrap();
    assert!(b.fast_forward().is_err());
}

#[test]
fn ahead_count_counts_unpushed() {
    let sb = Sandbox::new();
    let a = clone_of(&sb, "a");
    assert_eq!(a.ahead_count().unwrap(), 0);
    write_commit(&a, "1.txt", "1");
    write_commit(&a, "2.txt", "2");
    assert_eq!(a.ahead_count().unwrap(), 2);
    a.push().unwrap();
    assert_eq!(a.ahead_count().unwrap(), 0);
    write_commit(&a, "3.txt", "3");
    assert_eq!(a.ahead_count().unwrap(), 1);
}

#[test]
fn origin_url_and_is_tracked() {
    let sb = Sandbox::new();
    let g = Git::open(&sb.project);
    assert_eq!(g.origin_url().unwrap().as_deref(), Some(common::ORIGIN_URL));
    let a = clone_of(&sb, "a");
    assert_eq!(a.origin_url().unwrap().as_deref(), sb.vault_bare.to_str());
    write_commit(&a, "t.txt", "t");
    std::fs::write(a.dir().join("u.txt"), "u").unwrap();
    assert!(a.is_tracked(std::path::Path::new("t.txt")).unwrap());
    assert!(!a.is_tracked(std::path::Path::new("u.txt")).unwrap());
}

#[test]
fn exclude_locally_is_idempotent() {
    let sb = Sandbox::new();
    let g = Git::open(&sb.project);
    let file = sb.project.join("CLAUDE.local.md");
    g.exclude_locally(&file).unwrap();
    g.exclude_locally(&file).unwrap();
    g.exclude_locally(std::path::Path::new("other.md")).unwrap();
    let ex = std::fs::read_to_string(sb.project.join(".git/info/exclude")).unwrap();
    assert_eq!(ex.lines().filter(|l| *l == "/CLAUDE.local.md").count(), 1);
    assert_eq!(ex.lines().filter(|l| *l == "other.md").count(), 1);
    std::fs::write(&file, "x").unwrap();
    assert_eq!(g.run(&["status", "--porcelain"]).unwrap().trim(), "");
}

#[cfg(unix)]
#[test]
fn timeout_kills_git() {
    use comb::git::GitError;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("git");
    // The core.sshCommand probe answers at once: only the network call hangs.
    std::fs::write(
        &shim,
        "#!/bin/sh\n[ \"$1\" = config ] && exit 1\nsleep 30 &\nwait\n",
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let g = Git::open(dir.path())
        .with_program(shim)
        .with_timeout(Some(Duration::from_secs(1)));
    let t = Instant::now();
    let err = g.run(&["fetch"]).unwrap_err();
    assert!(matches!(err, GitError::Timeout { .. }), "{err:?}");
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test]
fn push_rejected_under_non_english_locale() {
    let sb = Sandbox::new();
    let a = clone_of(&sb, "a");
    let b = clone_of(&sb, "b").with_env("LANG", "fr_FR.UTF-8");
    write_commit(&a, "a.txt", "from a");
    assert_eq!(a.push().unwrap(), PushOutcome::Pushed);
    write_commit(&b, "b.txt", "from b");
    assert_eq!(b.push().unwrap(), PushOutcome::Rejected);
}

#[cfg(unix)]
#[test]
fn network_calls_default_to_batch_mode_ssh() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("git");
    std::fs::write(
        &shim,
        "#!/bin/sh\nif [ \"$1\" = config ]; then [ -n \"$SSHCFG\" ] && echo \"$SSHCFG\" && exit 0; exit 1; fi\necho \"ssh=${GIT_SSH_COMMAND-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let g = || Git::open(dir.path()).with_program(&shim);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        for args in [&["fetch"][..], &["push"][..], &["ls-remote", "origin"][..]] {
            assert_eq!(
                g().run(args).unwrap(),
                "ssh=ssh -o BatchMode=yes\n",
                "{args:?}"
            );
        }
        // local calls are left alone
        assert_eq!(g().run(&["status"]).unwrap(), "ssh=unset\n");
        // core.sshCommand configured by the user: not overridden
        assert_eq!(
            g().with_env("SSHCFG", "ssh -i key")
                .run(&["fetch"])
                .unwrap(),
            "ssh=unset\n"
        );
    }
    // GIT_SSH_COMMAND set by the user: kept
    assert_eq!(
        g().with_env("GIT_SSH_COMMAND", "mine")
            .run(&["fetch"])
            .unwrap(),
        "ssh=mine\n"
    );
}

#[cfg(unix)]
#[test]
fn ssh_command_is_probed_once_per_handle() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("git");
    let log = dir.path().join("calls");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\n[ \"$1\" = config ] && exit 1\nexit 0\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let g = Git::open(dir.path()).with_program(&shim);
    for args in [&["fetch"][..], &["push"][..], &["fetch"][..]] {
        g.run(args).unwrap();
    }
    let calls = std::fs::read_to_string(&log).unwrap();
    let probes = calls.lines().filter(|l| *l == "config").count();
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        assert_eq!(probes, 1, "{calls}");
    } else {
        assert_eq!(probes, 0, "{calls}");
    }
}
