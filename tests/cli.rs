use assert_cmd::Command;
use predicates::prelude::*;

#[test]
fn help_lists_all_commands() {
    let mut cmd = Command::cargo_bin("comb").unwrap();
    let mut a = cmd.arg("--help").assert().success();
    for c in [
        "init", "link", "ls", "pull", "push", "sync", "status", "diff", "render", "hooks", "doctor",
    ] {
        a = a.stdout(predicate::str::contains(c));
    }
}
