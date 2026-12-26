use super::Repo;
use std::fs;
use std::os::unix::fs::PermissionsExt;

impl Repo {
    fn hook(&self, body: &str) {
        let dir = self.checkout.join(".git/hooks");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("post-checkout");
        fs::write(&file, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn failing_checkout_hook_restores_only_the_tracking_values_still_owned_by_the_run() {
    let fixture = Repo::new();
    fixture.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    fixture.git(&["config", "branch.topic.remote", "old-source"]);
    fixture.git(&["config", "branch.topic.merge", "refs/heads/old"]);
    fixture.hook("git config branch.topic.remote changed-by-hook\ngit config branch.topic.note 'keep this note'\nexit 41");
    fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    fixture.assert_no_checkout("sample project-topic");
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(
        fixture.git(&["config", "branch.topic.remote"]),
        "changed-by-hook"
    );
    assert_eq!(
        fixture.git(&["config", "branch.topic.merge"]),
        "refs/heads/old"
    );
    assert_eq!(
        fixture.git(&["config", "branch.topic.note"]),
        "keep this note"
    );
}

#[test]
fn a_failing_checkout_hook_can_leave_a_commit_but_not_a_registered_worktree() {
    let fixture = Repo::new();
    fixture.hook("git commit --allow-empty -qm 'hook work'\nexit 1");
    let result = fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("git worktree add failed ("));
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s", "topic"]),
        "hook work"
    );
    fixture.assert_no_checkout("sample project-topic");
}

#[test]
fn replacing_a_worktree_during_checkout_does_not_make_rollback_remove_its_replacement() {
    let fixture = Repo::new();
    fixture.git(&["branch", "keep"]);
    fixture.hook(
        r#"old="$PWD"
git worktree move "$old" ../moved
git -c core.hooksPath=/dev/null worktree add --quiet -- "$old" keep
exit 1"#,
    );
    fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert_eq!(
        fixture.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/keep"
    );
    assert_eq!(
        fixture.git(&["-C", "../moved", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
}

#[test]
fn a_local_branch_named_like_a_remote_ref_uses_its_own_remote_counterpart() {
    let fixture = Repo::new();
    fixture.git(&["branch", "origin/feature"]);
    fixture.git(&["push", "origin", "HEAD:refs/heads/feature"]);
    fixture.git(&["commit", "--allow-empty", "-m", "feature tip"]);
    fixture.git(&["push", "origin", "HEAD:refs/heads/origin/feature"]);
    fixture.run(&["refs/heads/origin/feature", "--no-copy", "--no-setup"], 0);
    assert_eq!(
        fixture.git(&[
            "-C",
            "../sample project-origin-feature",
            "symbolic-ref",
            "HEAD"
        ]),
        "refs/heads/origin/feature"
    );
    assert_eq!(
        fixture.git(&[
            "-C",
            "../sample project-origin-feature",
            "log",
            "-1",
            "--format=%s"
        ]),
        "feature tip"
    );
}

fn unborn_repository() -> Repo {
    let fixture = Repo::new();
    fixture.git(&["checkout", "--orphan", "new-root"]);
    // With no references in either repository Git infers --orphan (2.42+).
    fixture.git(&["branch", "-D", "main"]);
    fixture
}

#[test]
fn an_unborn_checkout_matches_the_installed_git_capability() {
    let control = unborn_repository();
    let git_add = control
        .command("git")
        .args(["worktree", "add", "-b", "probe", "--", "../probe"])
        .output()
        .unwrap();

    let fixture = unborn_repository();
    let output = fixture.cli().arg("topic").output().unwrap();
    let destination = fixture.sandbox.path().join("sample project-topic");
    let head = fixture
        .command("git")
        .arg("-C")
        .arg(&destination)
        .args(["symbolic-ref", "HEAD"])
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    let state = (
        git_add.status.success(),
        output.status.code(),
        destination.exists(),
        head.trim(),
        diagnostic.contains("needs git 2.42 or newer"),
    );
    assert!(
        matches!(
            state,
            (true, Some(0), true, "refs/heads/topic", false) | (false, Some(1), false, "", true)
        ),
        "git worktree add: {git_add:?}; CLI: {state:?}, {diagnostic}"
    );
    assert_eq!(
        fixture.git(&["for-each-ref", "--format=%(refname)", "refs/heads"]),
        ""
    );
}

#[test]
fn older_git_is_refused_before_creating_an_unborn_worktree() {
    let fixture = unborn_repository();
    super::executable(
        &fixture,
        "git",
        r#"if [ "$1" = --version ]; then
    printf '%s\n' 'git version 2.41.0'
    exit 0
fi
PATH=${PATH#*:} exec git "$@""#,
    );
    let output = fixture.run(&["topic"], 1);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim_end(),
        "Creating a worktree in a repository with no commits needs git 2.42 or newer (found 2.41)."
    );
    fixture.assert_no_checkout("sample project-topic");
}

#[test]
fn a_remote_ref_with_a_matching_suffix_is_not_the_requested_branch() {
    let fixture = Repo::new();
    fixture.git(&["push", "origin", "HEAD:refs/heads/refs/heads/topic"]);
    fixture.git(&["commit", "--allow-empty", "-m", "current checkout"]);
    fixture.run(&["topic", "--no-copy", "--no-setup"], 0);
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s", "topic"]),
        "current checkout"
    );
}

#[test]
fn rollback_preserves_edits_between_branch_creation_and_the_config_snapshot() {
    let fixture = inherited_tracking("origin");
    super::executable(
        &fixture,
        "git",
        r#"export PATH=${PATH#*:}
git "$@" || exit $?
if [ "$1" = branch ] && git show-ref --verify --quiet refs/heads/topic; then
    git config branch.topic.rebase false
fi"#,
    );
    fixture.hook(
        r#"git config branch.topic.rebase > "$HOME/checkout-attempted"
git config branch.topic.rebase true
exit 41"#,
    );
    fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert_eq!(
        fs::read_to_string(fixture.sandbox.path().join("checkout-attempted")).unwrap(),
        "false\n"
    );
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(fixture.git(&["config", "branch.topic.rebase"]), "true");
}

#[test]
fn rollback_restores_tracking_inherited_from_head() {
    check_inherited_tracking_rollback("origin", "origin\nrefs/heads/base\ntrue\n");
}

#[test]
fn rollback_restores_rebase_for_an_inherited_dot_remote() {
    check_inherited_tracking_rollback(".", ".\nrefs/heads/base\ntrue\n");
}

fn inherited_tracking(remote: &str) -> Repo {
    let fixture = Repo::new();
    fixture.git(&["config", "branch.main.remote", remote]);
    fixture.git(&["config", "branch.main.merge", "refs/heads/base"]);
    fixture.git(&["config", "branch.autoSetupMerge", "inherit"]);
    fixture.git(&["config", "branch.autoSetupRebase", "remote"]);
    fixture.git(&["config", "branch.topic.remote", "previous"]);
    fixture.git(&["config", "branch.topic.rebase", "false"]);
    fixture
}

fn check_inherited_tracking_rollback(remote: &str, expected: &str) {
    let fixture = inherited_tracking(remote);
    fixture.hook(
        r#"{
        git config branch.topic.remote
        git config branch.topic.merge
        git config branch.topic.rebase
    } > "$HOME/tracking"
    exit 41"#,
    );
    let output = fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    let tracking = fs::read_to_string(fixture.sandbox.path().join("tracking"))
        .unwrap_or_else(|e| panic!("{e}: {output:?}"));
    assert_eq!(tracking, expected);
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(fixture.git(&["config", "branch.topic.remote"]), "previous");
    assert_eq!(fixture.git(&["config", "branch.topic.rebase"]), "false");
    assert_eq!(
        fixture
            .git(&["config", "--get-regexp", r"^branch\.topic\."])
            .lines()
            .count(),
        2
    );
}

#[test]
fn incompatible_inherited_merge_refs_fail_before_branch_creation() {
    let fixture = inherited_tracking("origin");
    fixture.git(&["config", "--add", "branch.main.merge", "refs/heads/another"]);
    let destination = fixture.sandbox.path().join("sample project-topic");
    fs::create_dir(&destination).unwrap();
    let sentinel = destination.join("keep");
    fs::write(&sentinel, "keep").unwrap();
    let output = fixture.run(&["topic", "--yes", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("multiple upstream branches"),
        "{output:?}"
    );
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
}

#[test]
fn preview_checks_tracking_before_recommending_a_checkout() {
    let fixture = inherited_tracking("origin");
    fixture.git(&["config", "--add", "branch.main.merge", "refs/heads/another"]);
    let output = fixture.run(&["topic", "--dry-run"], 1);
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("multiple upstream branches"),
        "{output:?}"
    );
    assert!(!diagnostic.contains("Checkout:"), "{output:?}");
}

#[test]
fn rollback_restores_the_original_merge_target_under_a_remapped_origin() {
    let fixture = Repo::new();
    fixture.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    fixture.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/team/*:refs/remotes/origin/*",
    ]);
    fixture.git(&["config", "branch.topic.merge", "refs/heads/old"]);
    fixture.hook(
        r#"git config branch.topic.merge > "$HOME/merge"
    exit 41"#,
    );
    let output = fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert_eq!(
        fs::read_to_string(fixture.sandbox.path().join("merge"))
            .unwrap_or_else(|e| panic!("{e}: {output:?}")),
        "refs/heads/team/topic\n"
    );
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(
        fixture.git(&["config", "--get-all", "branch.topic.merge"]),
        "refs/heads/old"
    );
}
