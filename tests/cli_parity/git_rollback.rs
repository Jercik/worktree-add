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
    fixture.run(&["topic", "--no-copy", "--no-setup"], 1);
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

#[test]
fn an_unborn_head_can_supply_another_unborn_worktree() {
    let fixture = Repo::new();
    fixture.git(&["checkout", "--orphan", "new-root"]);
    // With no references in either repository Git infers --orphan (2.42+).
    fixture.git(&["branch", "-D", "main"]);
    let version = fixture.git(&["--version"]);
    let mut parts = version.split_whitespace().nth(2).unwrap().split('.');
    let git_version = (
        parts.next().unwrap().parse::<u32>().unwrap(),
        parts.next().unwrap().parse::<u32>().unwrap(),
    );
    if git_version < (2, 42) {
        let output = fixture.run(&["topic"], 1);
        assert!(String::from_utf8_lossy(&output.stderr).contains("needs git 2.42 or newer"));
        return;
    }
    fixture.run(&["topic"], 0);
    assert_eq!(
        fixture.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    assert_eq!(
        fixture.git(&["for-each-ref", "--format=%(refname)", "refs/heads"]),
        ""
    );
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
