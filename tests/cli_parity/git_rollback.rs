use super::Repo;
use std::fs;

impl Repo {
    pub(super) fn hook(&self, body: &str) {
        let dir = self.checkout.join(".git/hooks");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("post-checkout");
        super::write_script(&file, &format!("#!/bin/sh\nset -eu\n{body}\n"));
    }
}

#[test]
fn failing_setup_restores_only_the_tracking_values_still_owned_by_the_run() {
    let fixture = Repo::new();
    fixture.npm("git config branch.topic.remote changed-by-hook\ngit config branch.topic.note 'keep this note'\nexit 41");
    fixture.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    fixture.git(&["config", "branch.topic.remote", "old-source"]);
    fixture.git(&["config", "branch.topic.merge", "refs/heads/old"]);

    fixture.run(&["topic", "--no-copy"], 1);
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
fn a_failing_checkout_hook_keeps_its_registration_and_commit() {
    let fixture = Repo::new();
    fixture.hook("git commit --allow-empty -qm 'hook work'\nexit 1");
    let result = fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("git worktree add failed ("));
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s", "topic"]),
        "hook work"
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("Cannot confirm"));
    assert_eq!(
        fixture.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
}

#[test]
fn rollback_preserves_the_replacement_after_a_successful_checkout_hook() {
    assert_checkout_replacement_survives(0);
}

#[test]
fn rollback_preserves_the_replacement_after_a_failed_checkout_hook() {
    assert_checkout_replacement_survives(1);
}

fn assert_checkout_replacement_survives(exit: u8) {
    let fixture = Repo::new();
    fixture.npm("touch \"$HOME/setup-started\"");
    fixture.git(&["branch", "keep"]);
    fixture.hook(&format!(
        r#"old="$PWD"
git worktree move "$old" ../moved
git -c core.hooksPath=/dev/null worktree add --quiet -- "$old" keep
exit {exit}"#
    ));
    let output = fixture.run(&["topic", "--no-copy"], 1);
    let warning = String::from_utf8_lossy(&output.stderr);
    assert!(
        warning.contains("Another checkout may now occupy the destination.")
            && warning.contains("Remove only a checkout you can identify as this run’s"),
        "{warning}"
    );
    assert!(!fixture.sandbox.path().join("setup-started").exists());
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
    fixture.git(&["config", "branch.autoSetupMerge", "inherit"]);
    fixture.git(&["config", "branch.autoSetupRebase", "always"]);
    fixture.git(&["config", "branch.new-root.remote", "origin"]);
    fixture.git(&["config", "--add", "branch.new-root.merge", "refs/heads/one"]);
    fixture.git(&["config", "--add", "branch.new-root.merge", "refs/heads/two"]);
    if git_add.status.success() {
        let preview = fixture.run(&["topic", "--dry-run"], 0);
        let message = String::from_utf8_lossy(&preview.stderr);
        assert!(
            message.contains("new orphan branch topic with no commits"),
            "{message}"
        );
    }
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
        diagnostic.contains("needs Git 2.42 or newer"),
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
    let fixture = Repo::new();
    fixture.git(&["checkout", "--orphan", "new-root"]);
    fixture.intercept_git(
        r#"if [ "$1" = --version ]; then
    printf '%s\n' 'git version 2.41.0'
    exit 0
fi"#,
    );
    let output = fixture.run(&["topic"], 1);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim_end(),
        "Creating a worktree from a current branch with no commits needs Git 2.42 or newer (found 2.41)."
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
    fixture.intercept_git(r#"if [ "$1" = config ] && [ "${2:-}" = --local ] && [ "$(git config branch.topic.rebase)" = true ]; then
    git config branch.topic.rebase false
fi"#);
    fixture.npm(
        r#"git config branch.topic.rebase > "$HOME/checkout-attempted"
git config branch.topic.rebase true
exit 41"#,
    );
    fixture.run(&["topic", "--no-copy"], 1);
    assert_eq!(
        fs::read_to_string(fixture.sandbox.path().join("checkout-attempted")).unwrap(),
        "false\n"
    );
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(fixture.git(&["config", "branch.topic.rebase"]), "true");
}

#[test]
fn failed_verification_restores_tracking_published_before_the_checkout() {
    let fixture = inherited_tracking("origin");
    fixture.intercept_git(
        r#"if [ "$1" = config ] && [ "${2:-}" = --local ] && [ "$(git config branch.topic.rebase)" = true ]; then
    printf 'cannot read published tracking values\n' >&2
    exit 77
fi"#,
    );
    let output = fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("cannot read published tracking values"),
        "{diagnostic}"
    );
    fixture.assert_no_checkout("sample project-topic");
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    let settings = fixture.git(&["config", "--get-regexp", r"^branch\.topic\."]);
    let mut values: Vec<_> = settings.lines().collect();
    values.sort_unstable();
    assert_eq!(
        values,
        ["branch.topic.rebase false", "branch.topic.remote previous"]
    );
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
    fixture.npm(
        r#"{
        git config branch.topic.remote
        git config branch.topic.merge
        git config branch.topic.rebase
    } > "$HOME/tracking"
    exit 41"#,
    );
    let output = fixture.run(&["topic", "--no-copy"], 1);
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
fn rollback_restores_the_original_merge_target_under_a_matching_origin() {
    let fixture = Repo::new();
    fixture.npm(
        r#"git config branch.topic.merge > "$HOME/merge"
    exit 41"#,
    );
    fixture.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    fixture.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/topic:refs/remotes/origin/topic",
    ]);
    fixture.git(&["config", "branch.topic.merge", "refs/heads/old"]);

    let output = fixture.run(&["topic", "--no-copy"], 1);
    assert_eq!(
        fs::read_to_string(fixture.sandbox.path().join("merge"))
            .unwrap_or_else(|e| panic!("{e}: {output:?}")),
        "refs/heads/topic\n"
    );
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(
        fixture.git(&["config", "--get-all", "branch.topic.merge"]),
        "refs/heads/old"
    );
}

#[test]
fn a_concurrent_checkout_inside_the_same_reservation_keeps_its_files() {
    let repo = Repo::new();
    repo.git(&["branch", "keep"]);
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "$2" = add ]; then
    git worktree add -q "../sample project-topic" keep
    printf valuable > "../sample project-topic/local"
fi"#,
    );
    let output = repo.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Cannot confirm"),
        "{output:?}"
    );
    assert_eq!(
        fs::read(repo.sandbox.path().join("sample project-topic/local")).unwrap(),
        b"valuable"
    );
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/keep"
    );
}

#[test]
fn tracking_never_overwrites_a_change_made_during_branch_creation() {
    check_intervening_edit(inherited_tracking("origin"));
    let fixture = Repo::new();
    fixture.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    check_intervening_edit(fixture);
}

fn check_intervening_edit(fixture: Repo) {
    fixture.intercept_git(
        r#"if [ "$1" = branch ] && [ "${2:-}" = --no-track ]; then
    git "$@"
    git config branch.topic.remote intervening
    exit 0
fi"#,
    );
    let output = fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Tracking settings for 'topic' changed"),
        "{output:?}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("Failed to clean up branch"),
        "{output:?}"
    );
    assert_eq!(fixture.git(&["branch", "--list", "topic"]), "");
    assert_eq!(
        fixture.git(&["config", "branch.topic.remote"]),
        "intervening"
    );
    fixture.assert_no_checkout("sample project-topic");
}

#[test]
fn a_new_checkout_can_be_locked_by_its_hook() {
    let repo = Repo::new();
    fs::create_dir_all(repo.checkout.join(".git/worktrees")).unwrap();
    fs::write(repo.checkout.join(".git/worktrees/.DS_Store"), "metadata").unwrap();
    repo.hook("git worktree lock .");
    repo.run(&["topic", "--no-setup", "--no-copy"], 0);
    assert!(
        repo.git(&["worktree", "list", "--porcelain"])
            .contains("locked")
    );
}

#[test]
fn changed_registration_prevents_rollback_even_if_the_directory_and_branch_match() {
    let repo = Repo::new();
    repo.npm(
        r#"
admin=$(git rev-parse --absolute-git-dir)
mv "$admin" "$HOME/original-admin"
cp -R "$HOME/original-admin" "$admin"
printf valuable > local
exit 27
"#,
    );
    let output = repo.run(&["topic", "--no-copy"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("registration changed"),
        "{output:?}"
    );
    assert_eq!(
        fs::read(repo.sandbox.path().join("sample project-topic/local")).unwrap(),
        b"valuable"
    );
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn successful_setup_that_switches_branch_stops_before_app_launch() {
    let repo = Repo::new();
    repo.npm("git checkout --quiet --detach");
    super::executable(&repo, "open", r#"touch "$HOME/opened""#);
    let output = repo.run(&["topic", "--no-copy", "--app", "Editor"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Expected branch"),
        "{output:?}"
    );
    assert!(!repo.sandbox.path().join("opened").exists());
}

#[test]
fn a_checkout_during_verification_blocks_the_fast_forward() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    fs::write(repo.checkout.join("next"), "new").unwrap();
    repo.git(&["add", "next"]);
    repo.git(&["commit", "-m", "next"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.intercept_git(
        r#"if [ "$1" = for-each-ref ] && [ -d '../sample project-topic' ] && [ ! -d ../later ]; then
    git worktree add -q ../later topic
fi"#,
    );
    let output = repo.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("already checked out"),
        "{output:?}"
    );
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD^"])
    );
    assert_eq!(repo.git(&["-C", "../later", "status", "--short"]), "");
}

#[test]
fn a_new_checkout_does_not_depend_on_an_unrelated_missing_backlink() {
    let repo = Repo::new();
    let damaged = repo.checkout.join(".git/worktrees/damaged");
    fs::create_dir_all(&damaged).unwrap();
    fs::write(damaged.join("locked"), "initializing").unwrap();
    repo.run(&["topic", "--no-setup", "--no-copy"], 0);
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    assert_eq!(fs::read(damaged.join("locked")).unwrap(), b"initializing");
}

#[test]
fn rollback_preserves_an_unrelated_registration_without_a_backlink() {
    let repo = Repo::new();
    let damaged = repo.checkout.join(".git/worktrees/damaged");
    fs::create_dir_all(&damaged).unwrap();
    fs::write(damaged.join("locked"), "initializing").unwrap();
    repo.npm("exit 41");
    let output = repo.run(&["topic", "--no-copy"], 1);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("exited with code 41."), "{error}");
    assert!(
        !repo.sandbox.path().join("sample project-topic").exists(),
        "{error}"
    );
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    assert_eq!(fs::read(damaged.join("locked")).unwrap(), b"initializing");
}

#[test]
fn an_existing_parent_branch_blocks_the_child_replacement_preview() {
    assert_namespace_conflict("feature", "feature/topic", "sample project-feature-topic");
}

#[test]
fn an_existing_child_branch_blocks_the_parent_replacement_preview() {
    assert_namespace_conflict("feature/topic", "feature", "sample project-feature");
}

fn assert_namespace_conflict(existing: &str, requested: &str, destination: &str) {
    let repo = Repo::new();
    repo.git(&["branch", existing]);
    let dest = repo.sandbox.path().join(destination);
    fs::write(&dest, "keep").unwrap();
    let result = repo.run(&[requested, "--dry-run", "--yes"], 1);
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostics.contains("conflicts with existing local ref"),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("Would move"), "{diagnostics}");
    assert_eq!(fs::read(dest).unwrap(), b"keep");
}

#[test]
fn a_symbolic_branch_cannot_fast_forward_the_current_checkout() {
    let repo = Repo::new();
    let original = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "--detach"]);
    repo.git(&["commit", "--allow-empty", "-m", "next"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["switch", "main"]);
    repo.git(&["symbolic-ref", "refs/heads/topic", "refs/heads/main"]);
    let result = repo.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("symbolic local branch"));
    assert_eq!(repo.git(&["rev-parse", "main"]), original);
    assert_eq!(
        repo.git(&["symbolic-ref", "refs/heads/topic"]),
        "refs/heads/main"
    );
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn a_detached_rebase_merge_reserves_its_branch() {
    assert_operation_reservation(
        "rebase-merge/head-name",
        "refs/heads/topic\n",
        "reserved by an unfinished rebase",
        "finish or abort the rebase",
    );
}

#[test]
fn a_detached_rebase_apply_reserves_its_branch() {
    assert_operation_reservation(
        "rebase-apply/head-name",
        "refs/heads/topic\n",
        "reserved by an unfinished rebase",
        "finish or abort the rebase",
    );
}

#[test]
fn a_detached_rebase_reserves_the_branches_it_will_update() {
    assert_operation_reservation(
        "rebase-merge/update-refs",
        "refs/heads/topic\n",
        "reserved by an unfinished rebase",
        "finish or abort the rebase",
    );
}

#[test]
fn a_detached_bisect_reserves_its_branch() {
    assert_operation_reservation(
        "BISECT_START",
        "topic\n",
        "reserved by an unfinished bisect",
        "git bisect reset",
    );
}

fn assert_operation_reservation(marker: &str, contents: &str, reason: &str, advice: &str) {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "topic", "../other"]);
    repo.git(&["-C", "../other", "checkout", "--detach"]);
    let path = repo.checkout.join(".git/worktrees/other").join(marker);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
    let dest = repo.sandbox.path().join("sample project-topic");
    fs::write(&dest, "keep").unwrap();
    let result = repo.run(&["topic", "--dry-run", "--yes"], 1);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains(reason), "{result:?}");
    assert!(stderr.contains(advice), "{result:?}");
    assert_eq!(fs::read(dest).unwrap(), b"keep");
}

#[test]
fn branch_aliases_block_changes_when_git_ignores_case() {
    let repo = Repo::new();
    repo.git(&["config", "core.ignoreCase", "true"]);
    let result = repo.run(&["Main", "--dry-run", "--yes"], 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("conflicts with existing local ref"));
}

fn rollback_switch_fixture(subsequent_git: &str) -> Repo {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "other", "../other"]);
    repo.npm("exit 7");
    repo.intercept_rollback(
        r#"touch "$HOME/rolling-back""#,
        &format!(
            r#"if [ -f "$HOME/rolling-back" ]; then
{subsequent_git}
fi"#
        ),
    );
    repo
}

#[test]
fn switching_to_a_branch_during_prepared_rollback_keeps_it() {
    let repo = rollback_switch_fixture(
        r#"if [ "$1" = for-each-ref ]; then
    git -C ../other switch --quiet topic
fi"#,
    );
    let output = repo.run(&["topic", "--no-copy"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("already checked out"),
        "{output:?}"
    );
    assert_eq!(
        repo.git(&["-C", "../other", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD"])
    );
}

#[test]
fn an_unborn_parent_branch_reserves_its_namespace() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/root/topic"]);
    repo.git(&["checkout", "--orphan", "root"]);
    let output = repo.run(&["root/topic", "--no-setup", "--no-copy"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(
            "Branch 'root/topic' conflicts with the branch name 'root' reserved by worktree"
        ),
        "{output:?}"
    );
    assert_eq!(repo.git(&["branch", "--list", "root/topic"]), "");
}

#[test]
fn rollback_blocks_a_switch_to_the_branch_being_deleted_after_the_final_listing() {
    let repo = rollback_switch_fixture(
        r#"if [ "$1" = worktree ] && [ "$2" = list ]; then
    git "$@"
    if git -C ../other switch --quiet topic; then
        echo switched > "$HOME/outcome"
    else
        echo blocked > "$HOME/outcome"
    fi
    exit 0
fi"#,
    );
    let output = repo.run(&["topic", "--no-copy"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exited with code 7"),
        "{output:?}"
    );
    assert_eq!(
        fs::read(repo.sandbox.path().join("outcome"))
            .unwrap_or_else(|error| panic!("No switch outcome: {error}: {output:?}")),
        b"blocked\n"
    );
    assert_eq!(
        repo.git(&["-C", "../other", "symbolic-ref", "HEAD"]),
        "refs/heads/other"
    );
    assert_eq!(repo.git(&["-C", "../other", "status", "--short"]), "");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn an_active_index_writer_prevents_branch_cleanup() {
    let repo = Repo::new();
    repo.npm(
        r#"printf busy > "../sample project/.git/index.lock"
exit 7"#,
    );
    repo.run(&["topic", "--no-copy"], 1);
    assert_eq!(
        fs::read(repo.checkout.join(".git/index.lock")).unwrap(),
        b"busy"
    );
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD"])
    );
}

#[test]
fn a_tracking_lock_blocks_the_replacement_preview() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let dest = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("keep"), "private").unwrap();
    fs::write(repo.checkout.join(".git/config.lock"), "busy").unwrap();
    let output = repo.run(
        &["topic", "--yes", "--no-copy", "--no-setup", "--dry-run"],
        1,
    );
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostics.contains("Cannot lock"), "{diagnostics}");
    assert!(
        !diagnostics.to_lowercase().contains("would move"),
        "{diagnostics}"
    );
    assert_eq!(fs::read(dest.join("keep")).unwrap(), b"private");
    assert_eq!(
        fs::read(repo.checkout.join(".git/config.lock")).unwrap(),
        b"busy"
    );
}

#[test]
fn an_operation_reserves_a_case_alias_without_a_local_branch() {
    let repo = Repo::new();
    repo.git(&["config", "core.ignoreCase", "true"]);
    repo.git(&["worktree", "add", "--detach", "../other"]);
    let operation = repo.checkout.join(".git/worktrees/other/rebase-merge");
    fs::create_dir(&operation).unwrap();
    fs::write(operation.join("head-name"), "refs/heads/topic\n").unwrap();
    let output = repo.run(&["Topic", "--dry-run", "--yes"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("reserved by an unfinished rebase"),
        "{output:?}"
    );
}

#[test]
fn remapped_tracking_stops_before_fetch_or_replacement() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "other remote tip"]);
    repo.git(&["update-ref", "refs/remotes/origin/topic", "HEAD"]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/team/*:refs/remotes/origin/*",
    ]);
    let dest = repo.sandbox.path().join("sample project-topic");
    fs::write(&dest, "keep").unwrap();
    let result = repo.run(&["topic", "--dry-run", "--yes"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("remote.origin.fetch"),
        "{result:?}"
    );
    assert_eq!(fs::read(dest).unwrap(), b"keep");
    let result = repo.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("remote.origin.fetch"),
        "{result:?}"
    );
    assert_eq!(
        repo.git(&["rev-parse", "origin/topic"]),
        repo.git(&["rev-parse", "HEAD"])
    );
}

#[test]
fn a_supplemental_fetch_preserves_the_first_tracking_destination() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "refs/heads/topic:",
    ]);
    repo.run(&["topic", "--dry-run"], 0);
    repo.run(&["topic", "--no-copy", "--no-setup"], 0);
    assert_eq!(
        repo.git(&["rev-parse", "--symbolic-full-name", "topic@{u}"]),
        "refs/remotes/origin/topic"
    );
}

fn origin_with_empty_destination() -> Repo {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["config", "remote.origin.fetch", "refs/heads/topic:"]);
    repo
}

fn after_mirror_warning(diagnostics: &str) -> &str {
    let (warning, advice) = diagnostics
        .split_once("only if you intend to publish")
        .unwrap_or_else(|| panic!("Missing mirror publication condition: {diagnostics}"));
    assert!(warning.contains("push to origin"), "{diagnostics}");
    assert!(
        warning.contains("publish refs/remotes/origin/topic"),
        "{diagnostics}"
    );
    advice
}

fn check_insertion_advice(repo: &Repo) {
    let result = repo.run(&["topic", "--dry-run"], 1);
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostics.contains("If remote.origin.mirror is enabled"),
        "{diagnostics}"
    );
    let advice = after_mirror_warning(&diagnostics);
    assert!(
        advice.contains("git config --show-origin --get-all remote.origin.fetch"),
        "{diagnostics}"
    );
    assert!(
        advice.contains("first entry matching refs/heads/topic with an empty destination"),
        "{diagnostics}"
    );
    assert!(
        advice.contains("In the file that defines it"),
        "{diagnostics}"
    );
    assert!(
        advice.contains("[remote \"origin\"] section before that entry"),
        "{diagnostics}"
    );
    assert!(
        advice
            .lines()
            .any(|line| line.trim() == r#"fetch = "+refs/heads/topic:refs/remotes/origin/topic""#),
        "{diagnostics}"
    );
    assert!(
        !diagnostics.contains("set-branches --add origin"),
        "{diagnostics}"
    );
    assert!(
        !diagnostics.contains("--add remote.origin.fetch"),
        "{diagnostics}"
    );
}

#[test]
fn missing_mapping_advice_places_the_tracking_ref_before_an_empty_destination() {
    let repo = origin_with_empty_destination();
    check_insertion_advice(&repo);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/topic:refs/remotes/origin/topic",
    ]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "refs/heads/topic:",
    ]);
    repo.run(&["topic", "--dry-run"], 0);
}

#[test]
fn an_empty_destination_before_the_tracking_mapping_blocks_preview() {
    let repo = origin_with_empty_destination();
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "refs/heads/topic:",
    ]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/origin/*",
    ]);
    let result = repo.run(&["topic", "--dry-run"], 1);
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostics.contains("empty destination"), "{diagnostics}");
    assert!(
        diagnostics.contains(
            "Move the tracking mapping before the first matching entry with an empty destination"
        ),
        "{diagnostics}"
    );
    assert!(diagnostics.contains("Keep any wildcard"), "{diagnostics}");
    assert!(
        diagnostics.contains("fully qualified names on both sides"),
        "{diagnostics}"
    );
    assert!(
        !diagnostics.contains("refs/heads/topic:refs/remotes/origin/topic"),
        "{diagnostics}"
    );
}

#[test]
fn competing_tracking_destinations_stop_before_fetch() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/other/*",
    ]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/origin/*",
    ]);
    let refs = repo.git(&["for-each-ref", "refs/remotes"]);
    for args in [
        &["topic", "--dry-run"][..],
        &["topic", "--no-setup", "--no-copy"],
    ] {
        let result = repo.run(args, 1);
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("different destination"),
            "{result:?}"
        );
        assert_eq!(repo.git(&["for-each-ref", "refs/remotes"]), refs);
    }
}

#[test]
fn a_rebase_reserves_only_the_full_branch_name() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "--detach", "../other"]);
    let admin = repo.checkout.join(".git/worktrees/other/rebase-merge");
    fs::create_dir(&admin).unwrap();
    fs::write(admin.join("head-name"), "refs/heads/topic\n").unwrap();
    repo.run(&["refs/heads/refs/heads/topic", "--dry-run"], 0);
}

pub(super) enum RefHookPhase {
    Create,
    Rollback,
    UpdateRef,
}

pub(super) enum RefHookSignal {
    Terminate,
    Interrupt,
    InterruptAndEscalate,
}

impl Repo {
    pub(super) fn run_interrupted_ref_hook(
        &self,
        phase: RefHookPhase,
        signal: RefHookSignal,
        args: &[&str],
    ) -> std::process::Output {
        let (body, marker, expected) = match signal {
            RefHookSignal::Terminate => (
                r#"trap ': > "$HOME/stopped"; exit 1' TERM
    kill -TERM "$STOP_CLI""#,
                "stopped",
                143,
            ),
            RefHookSignal::Interrupt => (
                r#"trap ': > "$HOME/stopped"; exit 1' TERM
    kill -INT "$STOP_CLI""#,
                "stopped",
                130,
            ),
            RefHookSignal::InterruptAndEscalate => (
                r#"trap ': > "$HOME/escalating"; kill -INT "$STOP_CLI"; sleep 10; : > "$HOME/timed-out"; exit 1' TERM
    kill -INT "$STOP_CLI""#,
                "escalating",
                130,
            ),
        };
        let hook = self.checkout.join(".git/hooks/reference-transaction");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        super::write_script(
            &hook,
            &format!(
                r#"#!/bin/bash
if [[ $1 = prepared && -n ${{STOP_CLI:-}} ]]; then
    sleep 10 &
    timer=$!
    {body}
    wait "$timer"
    : > "$HOME/timed-out"
    exit 1
fi
exit 0
"#
            ),
        );
        match phase {
            RefHookPhase::Create => {
                self.intercept_git(
                    r#"if [ "$1" = branch ] && [ "${2:-}" = --no-track ]; then
    export STOP_CLI=$PPID
fi"#,
                );
            }
            RefHookPhase::Rollback => {
                self.npm(r#"kill -INT "$PPID""#);
                self.intercept_rollback("export STOP_CLI=$PPID", "");
            }
            RefHookPhase::UpdateRef => {
                self.intercept_git(
                    r#"if [ "$1" = update-ref ]; then
    export STOP_CLI=$PPID
fi"#,
                );
            }
        }
        let output = self.run(args, expected);
        assert!(
            !self.sandbox.path().join("timed-out").exists(),
            "{output:?}"
        );
        assert!(self.sandbox.path().join(marker).exists(), "{output:?}");
        self.assert_no_checkout("sample project-topic");
        output
    }
}

#[test]
fn termination_stops_a_hook_during_branch_creation() {
    let repo = Repo::new();
    repo.run_interrupted_ref_hook(
        RefHookPhase::Create,
        RefHookSignal::Terminate,
        &["topic", "--no-copy"],
    );
    assert!(!repo.checkout.join(".git/refs/heads/topic.lock").exists());
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn a_second_signal_can_stop_a_rollback_hook() {
    let repo = Repo::new();
    let output = repo.run_interrupted_ref_hook(
        RefHookPhase::Rollback,
        RefHookSignal::Terminate,
        &["topic", "--no-copy"],
    );
    assert!(!repo.checkout.join(".git/refs/heads/topic.lock").exists());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Failed to clean up branch"),
        "{output:?}"
    );
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD"])
    );
}

#[test]
fn a_second_interrupt_stops_a_hook_that_ignored_termination() {
    let repo = Repo::new();
    repo.run_interrupted_ref_hook(
        RefHookPhase::Create,
        RefHookSignal::InterruptAndEscalate,
        &["topic", "--no-copy"],
    );
}

#[test]
fn rollback_preserves_a_checkout_with_an_initialized_submodule() {
    let repo = Repo::new();
    repo.git(&["clone", ".", "../library"]);
    repo.git(&[
        "submodule",
        "add",
        repo.sandbox.path().join("library").to_str().unwrap(),
        "dependency",
    ]);
    repo.git(&["commit", "-m", "add library"]);
    repo.hook("git submodule update --init\nprintf 'unique' > dependency/local");
    repo.npm("exit 41");
    let output = repo.run(&["topic", "--no-copy"], 1);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostics.contains("Failed to clean up worktree"),
        "{output:?}"
    );
    assert!(diagnostics.contains("git worktree list"), "{output:?}");
    assert!(diagnostics.contains("initialized submodules"), "{output:?}");
    assert_eq!(
        fs::read(
            repo.sandbox
                .path()
                .join("sample project-topic/dependency/local")
        )
        .unwrap(),
        b"unique"
    );
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
}

#[test]
fn a_push_mirror_needs_an_explicit_fetch_mapping() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["config", "--unset-all", "remote.origin.fetch"]);
    repo.git(&["config", "remote.origin.mirror", "true"]);
    let result = repo.run(&["topic", "--dry-run"], 1);
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    let mapping = "+refs/heads/topic:refs/remotes/origin/topic";
    assert!(
        diagnostics.contains("remote.origin.mirror is enabled"),
        "{diagnostics}"
    );
    let advice = after_mirror_warning(&diagnostics);
    assert!(advice.contains(mapping), "{diagnostics}");
    assert!(
        advice.contains("git config --local --add remote.origin.fetch <mapping>"),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("set-branches --add"), "{diagnostics}");
    repo.git(&["config", "--local", "--add", "remote.origin.fetch", mapping]);
    repo.run(&["topic", "--dry-run"], 0);
}

#[test]
fn missing_mapping_explains_how_to_fetch_an_existing_branch() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.git(&["push", "origin", "topic"]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/main:refs/remotes/origin/main",
    ]);
    let output = repo.run(&["topic", "--dry-run"], 1);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostics.contains("git remote set-branches --add origin"),
        "{output:?}"
    );
    assert!(
        !diagnostics.contains("configure upstream tracking"),
        "{output:?}"
    );
}

#[test]
fn a_failed_mirror_lookup_keeps_the_missing_mapping_and_the_cause() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["config", "--unset-all", "remote.origin.fetch"]);
    repo.intercept_git(
        r#"if [ "$1" = config ] && [ "${4:-}" = remote.origin.mirror ]; then
    echo 'injected mirror lookup failure' >&2
    exit 128
fi"#,
    );
    let output = repo.run(&["topic", "--dry-run"], 1);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "remote.origin.fetch",
        "refs/heads/topic",
        "refs/remotes/origin/topic",
        "injected mirror lookup failure",
    ] {
        assert!(diagnostics.contains(expected), "{diagnostics}");
    }
}

#[test]
fn a_linked_checkout_refuses_to_replace_a_dangling_symlink() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "other", "../linked"]);
    let link = repo.sandbox.path().join("sample project-topic");
    std::os::unix::fs::symlink("missing", &link).unwrap();
    let output = repo
        .cli()
        .current_dir(repo.sandbox.path().join("linked"))
        .args(["topic", "--offline", "--dry-run", "--yes"])
        .output()
        .unwrap();
    super::expect_status(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("main worktree"),
        "{output:?}"
    );
    assert_eq!(
        fs::read_link(link).unwrap(),
        std::path::Path::new("missing")
    );
}

#[test]
fn dry_run_rejects_a_dangling_symbolic_child_before_offering_replacement() {
    let repo = Repo::new();
    repo.git(&[
        "symbolic-ref",
        "refs/heads/topic/nested/child",
        "refs/heads/missing",
    ]);
    let dest = repo.sandbox.path().join("sample project-topic");
    fs::write(&dest, "valuable").unwrap();
    let output = repo.run(&["topic", "--offline", "--dry-run", "--yes"], 1);
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostics.contains("conflicts"), "{diagnostics}");
    assert!(
        !diagnostics.to_lowercase().contains("would move"),
        "{diagnostics}"
    );
    assert_eq!(fs::read(dest).unwrap(), b"valuable");
}

#[test]
fn an_included_merge_target_stops_the_replacement_preview() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let extra = repo.checkout.join(".git/extra");
    let config = "[branch \"topic\"]\nmerge = refs/heads/old\n";
    fs::write(&extra, config).unwrap();
    repo.git(&["config", "include.path", "extra"]);
    let dest = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("keep"), "local").unwrap();
    let result = repo.run(
        &["topic", "--dry-run", "--yes", "--no-copy", "--no-setup"],
        1,
    );
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostics.contains("outside the repository config"),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("Would move"), "{diagnostics}");
    assert!(diagnostics.contains("branch.topic.merge"), "{diagnostics}");
    assert!(diagnostics.contains("branch.topic.remote"), "{diagnostics}");
    assert!(!diagnostics.contains("rebase"), "{diagnostics}");
    assert_eq!(fs::read_to_string(extra).unwrap(), config);
    assert_eq!(fs::read(dest.join("keep")).unwrap(), b"local");
}

#[test]
fn a_branch_specific_include_cannot_silently_change_the_new_upstream() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let extra = repo.checkout.join(".git/extra");
    let config = "[branch \"topic\"]\nmerge = refs/heads/old\n";
    fs::write(&extra, config).unwrap();
    repo.git(&["config", "includeIf.onbranch:topic.path", "extra"]);
    let result = repo.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Effective tracking settings"),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(extra).unwrap(), config);
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn a_gitfile_cannot_name_a_fifo_as_a_directory() {
    let repo = Repo::new();
    let dest = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join(".git"), "gitdir: pipe\n").unwrap();
    super::expect_status(
        &repo
            .command("mkfifo")
            .arg(dest.join("pipe"))
            .output()
            .unwrap(),
        0,
    );
    let result = repo.run(
        &["topic", "--yes", "--dry-run", "--no-copy", "--no-setup"],
        1,
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Cannot verify Git directory"),
        "{result:?}"
    );
}

#[test]
fn a_bare_rebase_key_is_not_rewritten_as_an_explicit_value() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["config", "branch.autoSetupRebase", "always"]);
    let config = repo.checkout.join(".git/config");
    let mut before = fs::read(&config).unwrap();
    before.extend_from_slice(b"\n[branch \"topic\"]\nrebase\n");
    fs::write(&config, &before).unwrap();
    let result = repo.run(&["topic", "--no-copy", "--no-setup"], 1);
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    assert!(
        diagnostics.contains("branch.topic.rebase has no value"),
        "{diagnostics}"
    );
    assert_eq!(fs::read(config).unwrap(), before);
    assert!(!repo.sandbox.path().join("sample project-topic").exists());
}

#[test]
fn separate_explicit_mappings_distinguish_a_branch_named_like_a_full_ref() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "doubled"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/refs/heads/topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "unrelated"]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/topic:refs/remotes/origin/topic",
    ]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "+refs/heads/refs/heads/topic:refs/remotes/origin/refs/heads/topic",
    ]);
    let full = "refs/heads/refs/heads/topic";
    repo.run(&[full, "--dry-run"], 0);
    repo.run(&[full, "--no-setup", "--no-copy"], 0);
    assert_eq!(
        repo.git(&["show-ref", "--verify", "--hash", full]),
        repo.git(&["rev-parse", "HEAD^"])
    );
    assert_eq!(
        repo.git(&[
            "show-ref",
            "--verify",
            "--hash",
            "refs/remotes/origin/topic"
        ]),
        repo.git(&["rev-parse", "HEAD^^"])
    );
}

#[test]
fn an_unadvertised_full_name_can_still_redirect_a_doubled_branch() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/refs/heads/topic"]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "+refs/heads/topic:refs/remotes/origin/topic",
    ]);
    let result = repo.run(&["refs/heads/refs/heads/topic", "--dry-run"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("different destination"),
        "{result:?}"
    );
}

#[test]
fn a_doubled_ref_prefix_does_not_make_the_requested_branch_exist() {
    let repo = Repo::new();
    repo.git(&["branch", "--no-track", "--", "refs/heads/ghost", "HEAD"]);
    let tip = repo.git(&["rev-parse", "HEAD"]);
    repo.run(&["ghost", "--no-copy", "--no-setup"], 0);
    assert_eq!(
        repo.git(&["show-ref", "--verify", "--hash", "refs/heads/ghost"]),
        tip
    );
    assert_eq!(
        repo.git(&[
            "show-ref",
            "--verify",
            "--hash",
            "refs/heads/refs/heads/ghost"
        ]),
        tip
    );
}

#[test]
fn a_rebase_reserves_a_unicode_case_alias() {
    assert_rebase_reserves_alias("Équipe", "équipe");
}

#[test]
fn a_rebase_reserves_a_decomposed_unicode_alias() {
    assert_rebase_reserves_alias("Équipe", "e\u{301}quipe");
}

#[test]
fn a_rebase_reserves_a_sharp_s_case_alias() {
    assert_rebase_reserves_alias("straße", "STRAẞE");
}

fn assert_rebase_reserves_alias(reserved: &str, alias: &str) {
    let repo = Repo::new();
    repo.git(&["config", "core.ignoreCase", "true"]);
    repo.git(&["worktree", "add", "--detach", "../other"]);
    let operation = repo.checkout.join(".git/worktrees/other/rebase-merge");
    fs::create_dir(&operation).unwrap();
    fs::write(
        operation.join("head-name"),
        format!("refs/heads/{reserved}\n"),
    )
    .unwrap();
    let output = repo.run(&[alias, "--dry-run", "--yes"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("reserved by an unfinished rebase"),
        "{output:?}"
    );
}

#[test]
fn an_existing_unicode_branch_blocks_a_case_alias_in_a_parent_component() {
    let repo = Repo::new();
    repo.git(&["config", "core.ignoreCase", "true"]);
    repo.git(&["branch", "Équipe"]);
    let result = repo.run(&["e\u{301}quipe/topic", "--dry-run", "--yes"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("conflicts with existing local ref"),
        "{result:?}"
    );
}

#[test]
fn a_stale_check_uses_the_fetched_tip_not_the_earlier_advertisement() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "main"]);
    repo.intercept_git(
        r#"if [ "$1" = ls-remote ] && [ "${4:-}" = refs/heads/main ] && [ ! -f "$HOME/fetch-ran" ]; then
    printf '%040d\trefs/heads/main\n' 42
    exit 0
fi
if [ "$1" = fetch ]; then
    touch "$HOME/fetch-ran"
fi"#,
    );
    repo.run(&["topic", "--no-copy", "--no-setup"], 0);
    assert!(repo.sandbox.path().join("fetch-ran").is_file());
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "main"])
    );
}

#[test]
fn a_short_topic_source_fetches_for_a_local_branch_but_cannot_create_tracking() {
    check_short_mapping("+topic:refs/remotes/origin/topic");
}

#[test]
fn a_short_heads_source_fetches_for_a_local_branch_but_cannot_create_tracking() {
    check_short_mapping("+heads/topic:refs/remotes/origin/topic");
}

#[test]
fn a_short_wildcard_destination_fetches_for_a_local_branch_but_cannot_create_tracking() {
    check_short_mapping("+refs/heads/*:remotes/origin/*");
}

fn check_short_mapping(spec: &str) {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
    repo.git(&["config", "remote.origin.fetch", spec]);
    assert_short_mapping_refusal(&repo, "--dry-run");
    assert_short_mapping_refusal(&repo, "--no-setup");
    repo.git(&["branch", "topic"]);
    repo.run(&["topic", "--no-setup", "--no-copy"], 0);
    assert_eq!(
        repo.git(&["rev-parse", "refs/remotes/origin/topic"]),
        repo.git(&["rev-parse", "HEAD"])
    );
}

fn assert_short_mapping_refusal(repo: &Repo, mode: &str) {
    let result = repo.run(&["topic", mode], 1);
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostics.contains("fully qualified"), "{diagnostics}");
    assert!(diagnostics.contains("Keep any wildcard"), "{diagnostics}");
    assert!(
        diagnostics.contains("expand to refs/heads/topic:refs/remotes/origin/topic"),
        "{diagnostics}"
    );
    assert_eq!(repo.git(&["for-each-ref", "refs/remotes"]), "");
}

fn repo_with_a_short_fetch_source_and_a_same_named_tag() -> Repo {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "different"]);
    repo.git(&["push", "origin", "HEAD:refs/tags/topic"]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+topic:refs/remotes/origin/topic",
    ]);
    repo
}

fn assert_ambiguous_short_source_refusal(repo: &Repo, args: &[&str]) {
    let result = repo.run(args, 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Ambiguous short fetch source"),
        "{result:?}"
    );
    assert_eq!(repo.git(&["for-each-ref", "refs/heads/topic"]), "");
}

#[test]
fn a_short_fetch_source_preview_refuses_a_same_named_tag() {
    let repo = repo_with_a_short_fetch_source_and_a_same_named_tag();
    assert_ambiguous_short_source_refusal(&repo, &["topic", "--dry-run"]);
}

#[test]
fn a_short_fetch_source_cannot_track_a_same_named_tag() {
    let repo = repo_with_a_short_fetch_source_and_a_same_named_tag();
    assert_ambiguous_short_source_refusal(&repo, &["topic", "--no-setup"]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/topic:refs/remotes/origin/topic",
    ]);
    repo.run(&["topic", "--no-copy", "--no-setup"], 0);
    repo.git(&["fetch", "origin"]);
    assert_eq!(
        repo.git(&["rev-parse", "topic@{u}"]),
        repo.git(&["rev-parse", "HEAD^"])
    );
}

#[test]
fn a_reftable_preview_warns_about_hidden_symbolic_descendants() {
    let repo = Repo::new();
    let init = repo
        .command("git")
        .args([
            "init",
            "--template=",
            "-b",
            "main",
            "--ref-format=reftable",
            "nested",
        ])
        .output()
        .unwrap();
    if init.status.code() == Some(129) {
        return;
    }
    super::expect_status(&init, 0);
    repo.git(&["-C", "nested", "commit", "--allow-empty", "-m", "base"]);
    repo.git(&[
        "-C",
        "nested",
        "symbolic-ref",
        "refs/heads/topic/child",
        "refs/heads/missing",
    ]);
    let preview = repo
        .cli()
        .current_dir(repo.checkout.join("nested"))
        .args(["topic", "--offline", "--dry-run"])
        .output()
        .unwrap();
    super::expect_status(&preview, 0);
    assert!(
        String::from_utf8_lossy(&preview.stderr)
            .contains("dangling symbolic refs below refs/heads/topic/"),
        "{preview:?}"
    );
}

#[test]
fn a_conflicting_destination_without_the_refs_prefix_blocks_replacement() {
    let repo = Repo::new();
    repo.git(&[
        "push",
        "origin",
        "HEAD:refs/heads/topic",
        "HEAD:refs/heads/main",
    ]);
    repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "+refs/heads/main:remotes/origin/topic",
    ]);
    let existing = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&existing).unwrap();
    let result = repo.run(&["topic", "--dry-run", "--yes"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("different source"),
        "{result:?}"
    );
}

#[test]
fn short_exclusions_do_not_match_the_full_branch_name() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/origin/*",
    ]);
    repo.git(&["config", "--add", "remote.origin.fetch", "^topic"]);
    repo.git(&["config", "--add", "remote.origin.fetch", "^heads/topic"]);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
    repo.run(&["topic", "--no-copy", "--no-setup"], 0);
    assert_eq!(
        repo.git(&["rev-parse", "--symbolic-full-name", "topic@{u}"]),
        "refs/remotes/origin/topic"
    );
    assert_eq!(
        repo.git(&["rev-parse", "topic@{u}"]),
        repo.git(&["rev-parse", "HEAD"])
    );
    assert_eq!(
        repo.git(&["config", "branch.topic.merge"]),
        "refs/heads/topic"
    );
}

#[test]
fn a_bare_branch_fetch_source_cannot_add_a_second_destination() {
    assert_second_destination_rejected("topic:refs/remotes/other/topic");
}

#[test]
fn a_heads_prefixed_fetch_source_cannot_add_a_second_destination() {
    assert_second_destination_rejected("heads/topic:refs/remotes/other/topic");
}

fn assert_second_destination_rejected(refspec: &str) {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
    repo.git(&["config", "--add", "remote.origin.fetch", refspec]);

    let preview = repo.run(&["topic", "--dry-run"], 1);
    assert!(
        String::from_utf8_lossy(&preview.stderr).contains("different destination"),
        "{preview:?}"
    );
    assert_eq!(repo.git(&["for-each-ref", "refs/remotes"]), "");

    let real = repo.run(&["topic", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&real.stderr).contains("different destination"),
        "{real:?}"
    );
    assert_eq!(repo.git(&["for-each-ref", "refs/remotes"]), "");
}

fn assert_tag_named_head_rejected(args: &[&str]) {
    let repo = Repo::new();
    repo.git(&["update-ref", "refs/tags/HEAD", "refs/heads/main"]);
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/unborn"]);
    let output = repo.run(args, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("another reference resolves as HEAD"),
        "{output:?}"
    );
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(repo.git(&["for-each-ref", "refs/heads/topic"]), "");
}

#[test]
fn a_tag_named_head_cannot_supply_history_to_an_unborn_branch_preview() {
    assert_tag_named_head_rejected(&["topic", "--dry-run"]);
}

#[test]
fn a_tag_named_head_cannot_supply_history_to_an_unborn_branch_real_run() {
    assert_tag_named_head_rejected(&["topic", "--no-setup"]);
}

#[test]
fn termination_allows_git_worktree_add_to_run_its_cleanup() {
    let repo = Repo::new();
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "$2" = add ]; then
    trap 'touch "$HOME/cleaned"; exit 1' TERM
    kill -TERM "$PPID"
    sleep 10
    exit 2
fi"#,
    );
    repo.run(&["topic", "--offline", "--no-copy", "--no-setup"], 143);
    assert!(repo.sandbox.path().join("cleaned").is_file());
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn termination_during_checkout_lets_git_retire_the_initializing_registration() {
    let repo = Repo::new();
    repo.hook("exit 0");
    fs::write(
        repo.checkout.join(".gitattributes"),
        "tracked.txt filter=block\n",
    )
    .unwrap();
    repo.git(&["add", ".gitattributes"]);
    repo.git(&["commit", "-m", "filter tracked file"]);
    repo.git(&[
        "config",
        "filter.block.smudge",
        "kill -TERM \"$WORKTREE_TEST_CLI\"; exec sleep 10",
    ]);
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "$2" = add ]; then
    export WORKTREE_TEST_CLI="$PPID"
fi"#,
    );
    repo.run(&["topic", "--offline", "--no-copy", "--no-setup"], 143);
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn a_branch_specific_fetch_exclusion_cannot_leave_the_new_upstream_stale() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let extra = repo.checkout.join(".git/extra");
    let config = "[remote \"origin\"]\nfetch = ^refs/heads/topic\n";
    fs::write(&extra, config).unwrap();
    repo.git(&["config", "includeIf.onbranch:topic.path", "extra"]);
    let result = repo.run(&["topic", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("remote.origin.fetch excludes refs/heads/topic"),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(extra).unwrap(), config);
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn an_unlisted_checkout_remains_reserved_without_its_backlink() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "topic", "../live"]);
    fs::remove_file(repo.checkout.join(".git/worktrees/live/gitdir")).unwrap();
    let result = repo.run(&["topic", "--offline", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("already checked out"),
        "{result:?}"
    );
    assert_eq!(
        repo.git(&["-C", "../live", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn a_locked_checkouts_forward_link_survives_loss_of_the_backlink() {
    check_unlisted_locked_checkout(b"\n");
}

#[test]
fn a_locked_checkout_with_a_crlf_gitfile_cannot_be_replaced() {
    check_unlisted_locked_checkout(b"\r\n");
}

fn check_unlisted_locked_checkout(ending: &[u8]) {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    repo.git(&["worktree", "lock", "../sample project-topic"]);
    let admin = repo.sandbox.path().join(repo.git(&[
        "-C",
        "../sample project-topic",
        "rev-parse",
        "--absolute-git-dir",
    ]));
    let gitfile = repo.sandbox.path().join("sample project-topic/.git");
    let bytes = fs::read(&gitfile).unwrap();
    let mut name = bytes.strip_suffix(b"\n").unwrap().to_vec();
    if name.ends_with(b"\r") {
        name.pop();
    }
    name.extend_from_slice(ending);
    fs::write(gitfile, name).unwrap();
    fs::remove_file(admin.join("gitdir")).unwrap();
    let result = repo.run(&["topic", "--offline", "--yes", "--dry-run"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Unlisted linked worktree"),
        "{result:?}"
    );
    assert!(admin.join("locked").is_file());
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/old"
    );
}

#[test]
fn a_parent_cannot_replace_a_locked_child_missing_its_backlink() {
    let repo = Repo::new();
    let child = "../sample project-topic/child";
    repo.git(&["worktree", "add", "-b", "old", child]);
    repo.git(&["worktree", "lock", child]);
    let admin = repo.checkout.join(".git/worktrees/child");
    fs::remove_file(admin.join("gitdir")).unwrap();
    let result = repo.run(&["topic", "--offline", "--yes", "--dry-run"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("Cannot locate the worktree"),
        "{result:?}"
    );
    assert!(admin.join("locked").is_file());
    assert_eq!(
        repo.git(&["-C", child, "symbolic-ref", "HEAD"]),
        "refs/heads/old"
    );
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn legacy_listings_refuse_newline_paths_before_checkout() {
    let mut repo = Repo::new();
    let path = repo.sandbox.path().join("two\nlines");
    fs::rename(&repo.checkout, &path).unwrap();
    repo.checkout = path;
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "${2:-}" = list ] && [ "${4:-}" = -z ]; then exit 129; fi"#,
    );
    let result = repo.run(&["topic", "--offline", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("newline"),
        "{result:?}"
    );
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    assert!(!repo.sandbox.path().join("two\nlines-topic").exists());
}

#[test]
fn a_disappearing_branch_cannot_be_substituted_by_a_suffix_match_during_fetch() {
    let repo = Repo::new();
    let base = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["branch", "topic"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "unrelated"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/refs/heads/topic"]);
    repo.intercept_git(
        r#"if [ "$1" = fetch ]; then
        git --git-dir=../upstream.git update-ref -d refs/heads/topic
    fi"#,
    );
    let output = repo.run(&["topic", "--no-setup", "--no-copy"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Origin no longer advertises refs/heads/topic"),
        "{output:?}"
    );
    assert_eq!(repo.git(&["rev-parse", "refs/remotes/origin/topic"]), base);
    assert_eq!(repo.git(&["rev-parse", "refs/heads/topic"]), base);
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn a_full_local_ref_preserves_a_trailing_nonbreaking_space() {
    let repo = Repo::new();
    repo.git(&["branch", "topic\u{a0}"]);
    repo.run(&["refs/heads/topic\u{a0}", "--no-copy", "--no-setup"], 0);
    let output = repo
        .command("git")
        .args(["-C", "../sample project-topic-", "symbolic-ref", "HEAD"])
        .output()
        .unwrap();
    super::expect_status(&output, 0);
    assert_eq!(output.stdout, "refs/heads/topic\u{a0}\n".as_bytes());
}

#[test]
fn a_changed_tracking_policy_stops_before_creating_the_branch() {
    let repo = Repo::new();
    repo.git(&["config", "branch.autoSetupMerge", "always"]);
    repo.git(&["config", "branch.autoSetupRebase", "never"]);
    repo.intercept_git(
        r#"if [ "$*" = "config --get branch.autoSetupRebase" ]; then
    git "$@"
    git config branch.autoSetupRebase always
    exit 0
fi"#,
    );
    let result = repo.run(&["topic", "--offline", "--no-copy", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("Tracking settings for 'topic' changed after planning"),
        "{result:?}"
    );
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    assert!(!repo.sandbox.path().join("sample project-topic").exists());
}

#[test]
fn a_moved_locked_checkout_is_not_hidden_by_its_stale_backlink() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "child", "../other"]);
    repo.git(&["worktree", "lock", "../other"]);
    let parent = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&parent).unwrap();
    fs::rename(repo.sandbox.path().join("other"), parent.join("child")).unwrap();
    let result = repo.run(&["topic", "--offline", "--yes", "--dry-run"], 1);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("Cannot locate the worktree") && error.contains("child/.git"),
        "{error}"
    );
    assert_eq!(
        repo.git(&[
            "-C",
            "../sample project-topic/child",
            "symbolic-ref",
            "HEAD"
        ]),
        "refs/heads/child"
    );
}

#[test]
fn rollback_leaves_a_nested_checkout_with_a_missing_backlink_in_place() {
    let repo = Repo::new();
    repo.npm(
        r#"git worktree add -qb inner child
git worktree lock child
printf precious > child/notes
rm "$(git -C child rev-parse --absolute-git-dir)/gitdir"
exit 41"#,
    );
    let result = repo.run(&["topic", "--offline", "--no-copy"], 1);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("exited with code 41.") && error.contains("Cannot locate the worktree"),
        "{error}"
    );
    assert_eq!(
        fs::read(repo.sandbox.path().join("sample project-topic/child/notes")).unwrap(),
        b"precious"
    );
    assert!(repo.checkout.join(".git/worktrees/child/locked").is_file());
    assert_eq!(
        repo.git(&[
            "-C",
            "../sample project-topic/child",
            "symbolic-ref",
            "HEAD"
        ]),
        "refs/heads/inner"
    );
}

#[test]
fn a_hook_deleting_the_branch_stops_setup_without_removing_the_checkout() {
    let repo = Repo::new();
    repo.npm("touch \"$HOME/setup-started\"");
    repo.git(&["branch", "topic"]);
    repo.hook("git update-ref -d refs/heads/topic");
    let result = repo.run(&["topic", "--offline", "--no-copy"], 1);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("no longer points to a commit"), "{error}");
    assert!(!repo.sandbox.path().join("setup-started").exists());
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}
