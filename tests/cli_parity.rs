use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Repo {
    sandbox: TempDir,
    checkout: PathBuf,
}

struct LinkedWorktree {
    checkout: PathBuf,
    admin: PathBuf,
}

#[cfg(target_os = "linux")]
enum LockAfterListing {
    AfterTrash,
    WhileStaged,
}

fn expect_status(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

impl Repo {
    fn new() -> Self {
        let sandbox = tempfile::tempdir().unwrap();
        let checkout = sandbox.path().join("sample project");
        fs::create_dir(&checkout).unwrap();
        fs::create_dir(sandbox.path().join("bin")).unwrap();
        let repo = Self { sandbox, checkout };
        repo.git(&["init", "-b", "main", "--template="]);
        fs::create_dir_all(repo.checkout.join(".git/info")).unwrap();
        repo.git(&["init", "--bare", "--template=", "../upstream.git"]);
        repo.git(&["remote", "add", "origin", "../upstream.git"]);
        fs::write(repo.checkout.join("tracked.txt"), "committed\n").unwrap();
        repo.git(&["add", "tracked.txt"]);
        repo.git(&["commit", "-m", "base"]);
        repo
    }

    #[cfg(unix)]
    fn intercept_git(&self, body: &str) {
        executable(
            self,
            "git",
            &format!("\nPATH=${{PATH#*:}}\n{body}\nexec git \"$@\"\n"),
        );
    }

    #[cfg(unix)]
    fn intercept_rollback(&self, on_delete: &str, other_commands: &str) {
        self.intercept_git(&format!(
            r#"if [ "$1" = update-ref ] && [ "${{3:-}}" = 'worktree-add: rollback' ]; then
    {on_delete}
    exec git "$@"
fi
{other_commands}"#
        ));
    }

    fn supports_no_lazy_fetch(&self) -> bool {
        self.command("git")
            .args(["--no-lazy-fetch", "--version"])
            .output()
            .unwrap()
            .status
            .success()
    }

    fn command(&self, name: &str) -> Command {
        let bin = self.sandbox.path().join("bin");
        let system_path = env::var_os("PATH").unwrap();
        let path =
            env::join_paths(std::iter::once(bin).chain(env::split_paths(&system_path))).unwrap();
        let mut command = Command::new(name);
        for (key, _) in env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                command.env_remove(key);
            }
        }
        command
            .current_dir(&self.checkout)
            .env("PATH", path)
            .env("HOME", self.sandbox.path())
            .env("XDG_CONFIG_HOME", self.sandbox.path().join("config"))
            .env("XDG_DATA_HOME", self.sandbox.path().join("data"))
            .env("GIT_CONFIG_GLOBAL", self.sandbox.path().join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_AUTHOR_NAME", "Test Author")
            .env("GIT_AUTHOR_EMAIL", "author@example.org")
            .env("GIT_COMMITTER_NAME", "Test Author")
            .env("GIT_COMMITTER_EMAIL", "author@example.org")
            .env("LC_ALL", "C")
            .env_remove("CI")
            .env_remove("WORKTREE_ADD_APP");
        command
    }

    fn add_worktree(&self, branch: &str, path: &Path) {
        self.git_with(|git| git.args(["worktree", "add", "-b", branch]).arg(path));
    }

    fn add_old_worktree_at_topic_destination(&self) -> LinkedWorktree {
        let checkout = self.sandbox.path().join("sample project-topic");
        self.add_worktree("old", &checkout);
        let admin = PathBuf::from(self.git_at(&checkout, &["rev-parse", "--absolute-git-dir"]));
        LinkedWorktree { checkout, admin }
    }

    #[cfg(target_os = "linux")]
    fn trashed_worktree(&self, original: &LinkedWorktree) -> LinkedWorktree {
        let trash = self.sandbox.path().join("data/Trash/files");
        LinkedWorktree {
            checkout: trash.join(original.checkout.file_name().unwrap()),
            admin: trash.join(original.admin.file_name().unwrap()),
        }
    }

    #[cfg(target_os = "linux")]
    fn replace_topic_locking_after_listing(&self, target: &Path, when: LockAfterListing) -> Output {
        let condition = match when {
            LockAfterListing::AfterTrash => r#"[ -d "$XDG_DATA_HOME/Trash/files" ]"#,
            LockAfterListing::WhileStaged => r#"[ -f .git/index.lock ] && [ ! -e "$LOCK_TARGET" ]"#,
        };
        self.intercept_git(&format!(
            r#"if [ "$1" = worktree ] && [ "$2" = list ] && {condition}; then
    git "$@"
    git worktree lock "$LOCK_TARGET"
    exit 0
fi"#
        ));
        let output = self
            .cli()
            .env("LOCK_TARGET", target)
            .args(["topic", "--yes", "--no-setup"])
            .output()
            .unwrap();
        expect_status(&output, 1);
        output
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_with(|git| git.args(args))
    }

    fn git_at(&self, directory: &Path, args: &[&str]) -> String {
        self.git_with(|git| git.current_dir(directory).args(args))
    }

    fn git_with(&self, configure: impl FnOnce(&mut Command) -> &mut Command) -> String {
        let output = configure(&mut self.command("git")).output().unwrap();
        expect_status(&output, 0);
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    fn cli(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_worktree-add"))
    }

    fn run(&self, args: &[&str], code: i32) -> Output {
        let output = self.cli().args(args).output().unwrap();
        expect_status(&output, code);
        output
    }

    fn assert_no_checkout(&self, directory: &str) {
        assert!(!self.sandbox.path().join(directory).exists());
        assert!(
            !self
                .git(&["worktree", "list", "--porcelain"])
                .contains(directory)
        );
    }

    #[cfg(unix)]
    fn npm(&self, body: &str) {
        fs::write(
            self.checkout.join("package.json"),
            r#"{"packageManager":"npm@10.0.0"}"#,
        )
        .unwrap();
        self.git(&["add", "package.json"]);
        self.git(&["commit", "-m", "manifest"]);
        executable(self, "npm", body);
    }
}

#[cfg(unix)]
fn executable(repo: &Repo, name: &str, body: &str) {
    write_script(
        &repo.sandbox.path().join("bin").join(name),
        &format!("#!/bin/sh\nset -eu\n{body}\n"),
    );
}

// A separate process writes the file: processes forked by parallel tests would otherwise inherit
// the writable descriptor, and running the script could fail with "Text file busy".
#[cfg(unix)]
fn write_script(path: &Path, script: &str) {
    use std::io::Write;
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat >"$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
}

#[test]
fn a_branch_in_the_main_worktree_does_not_suggest_removal() {
    let repo = Repo::new();
    let output = repo.run(&["main", "--offline", "--dry-run"], 1);
    let advice = String::from_utf8_lossy(&output.stderr);
    assert!(
        advice.contains("Open the main worktree or switch to another branch there")
            && !advice.contains("remove")
            && !advice.contains("prune"),
        "{advice}"
    );
}

#[test]
fn missing_destination_registered_on_another_branch_reports_prune_advice() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "other", "../sample project-topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::rename(&target, repo.sandbox.path().join("moved")).unwrap();
    let output = repo.run(&["topic", "--offline", "--dry-run"], 1);
    let advice = String::from_utf8_lossy(&output.stderr);
    assert!(advice.contains("is missing"), "{advice}");
    assert!(
        advice.contains("Git 2.29 or newer")
            && advice.contains("main worktree or bare repository")
            && advice.contains(
                "`git worktree repair <new-path>` to repair its registration. Then retry"
            ),
        "{advice}"
    );
    assert!(
        advice.contains("git worktree prune --dry-run --verbose"),
        "{advice}"
    );
    assert!(
        advice.contains("worktrees/<name>") && advice.contains("gitdir file"),
        "{advice}"
    );
    assert!(
        advice.contains("inspect its registration and lock instead of pruning"),
        "{advice}"
    );
    assert!(
        advice.contains("only if the preview includes this registration and every listed registration is safe to discard"),
        "{advice}"
    );
    assert!(
        repo.git(&["worktree", "list", "--porcelain"])
            .contains("branch refs/heads/other")
    );
    assert!(!target.exists());
}

#[test]
fn creates_a_sibling_from_a_subdirectory_and_keeps_source_edits_out_of_tracked_files() {
    let repo = Repo::new();
    fs::create_dir(repo.checkout.join("sub")).unwrap();
    fs::write(repo.checkout.join("tracked.txt"), "local edit\n").unwrap();
    fs::write(repo.checkout.join(".git/info/exclude"), ".env\n").unwrap();
    fs::write(repo.checkout.join(".env"), "local settings\n").unwrap();
    fs::write(repo.checkout.join("sub/ local.txt"), "untracked\n").unwrap();
    fs::create_dir(repo.checkout.join("sub/dist")).unwrap();
    fs::write(repo.checkout.join("sub/dist/build.js"), "artifact\n").unwrap();

    let output = repo
        .cli()
        .current_dir(repo.checkout.join("sub"))
        .arg("refs/heads/origin/topic")
        .output()
        .unwrap();
    expect_status(&output, 0);
    assert_eq!(output.stdout, b"");
    assert_eq!(output.stderr, b"");
    let target = repo.sandbox.path().join("sample project-origin-topic");
    assert_eq!(
        repo.git(&["-C", target.to_str().unwrap(), "symbolic-ref", "HEAD"]),
        "refs/heads/origin/topic"
    );
    assert_eq!(
        fs::read(target.join("tracked.txt")).unwrap(),
        b"committed\n"
    );
    assert_eq!(
        fs::read(repo.checkout.join("tracked.txt")).unwrap(),
        b"local edit\n"
    );
    assert_eq!(fs::read(target.join(".env")).unwrap(), b"local settings\n");
    assert_eq!(
        fs::read(target.join("sub/ local.txt")).unwrap(),
        b"untracked\n"
    );
    assert!(!target.join("sub/dist").exists());

    let repeated = repo.run(&["refs/heads/origin/topic"], 1);
    let advice = String::from_utf8_lossy(&repeated.stderr);
    assert!(
        advice.contains("Branch 'origin/topic' is already checked out in: ")
            && advice.contains("sample project-origin-topic\nOpen that worktree instead")
            && advice.contains("git worktree prune --dry-run --verbose")
            && advice.contains("the preview includes this registration and every listed registration is safe to discard")
            && advice.contains("open or remove it at its new location. Repair alone does not free the branch"),
        "{advice}"
    );
}

#[cfg(unix)]
#[test]
fn copies_symlinks_verbatim_and_skips_an_ignored_nested_repository() {
    let repo = Repo::new();
    std::os::unix::fs::symlink("../missing", repo.checkout.join("dangling")).unwrap();
    fs::write(repo.checkout.join(".git/info/exclude"), "vendor/\n").unwrap();
    repo.git(&["init", "--template=", "vendor/nested"]);
    fs::write(repo.checkout.join("vendor/local.txt"), "copied\n").unwrap();

    let output = repo.run(&["topic"], 0);
    let target = repo.sandbox.path().join("sample project-topic");
    assert_eq!(
        fs::read_link(target.join("dangling")).unwrap(),
        Path::new("../missing")
    );
    assert_eq!(
        fs::read(target.join("vendor/local.txt")).unwrap(),
        b"copied\n"
    );
    assert!(!target.join("vendor/nested").exists());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Skipping vendor/nested (contains a .git entry).")
    );
}

#[test]
fn no_copy_and_no_setup_leave_the_tracked_checkout_usable() {
    let repo = Repo::new();
    fs::write(repo.checkout.join("package.json"), "invalid manifest").unwrap();
    repo.git(&["add", "package.json"]);
    repo.git(&["commit", "-m", "manifest"]);
    fs::write(repo.checkout.join("local"), "not copied").unwrap();

    let output = repo.run(&["topic", "--no-copy", "--no-setup"], 0);
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--no-copy"));
    assert!(stderr.contains("--no-setup"));
    let target = repo.sandbox.path().join("sample project-topic");
    assert_eq!(
        fs::read(target.join("package.json")).unwrap(),
        b"invalid manifest"
    );
    assert!(!target.join("local").exists());
}

#[test]
fn invalid_options_report_errors_on_stderr_and_do_not_create_a_branch() {
    let repo = Repo::new();
    let output = repo.run(&["topic", "--unknown"], 1);
    assert_eq!(output.stdout, b"");
    assert!(String::from_utf8_lossy(&output.stderr).contains("--unknown"));
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn preview_includes_the_plan_after_conditional_replacement() {
    let repo = Repo::new();
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "local").unwrap();
    let expected_destination = PathBuf::from(repo.git(&["rev-parse", "--show-toplevel"]))
        .parent()
        .unwrap()
        .join("sample project-topic");
    let output = repo.run(&["topic", "--dry-run", "--no-copy", "--no-setup"], 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Re-run without --dry-run and with --yes"),
        "{stderr}"
    );
    let (_, after_move) = stderr
        .split_once("With approval, would move")
        .expect(&stderr);
    assert_eq!(
        stderr.matches("Back up staged changes").count(),
        1,
        "{stderr}"
    );
    assert!(
        after_move.contains(&format!(
            "Checkout: new branch topic from HEAD. Destination: {expected_destination:?}"
        )),
        "{stderr}"
    );
    assert!(after_move.contains("Would skip project setup"), "{stderr}");
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"local");
    assert!(!target.join(".git").exists());
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn preview_shows_remote_tracking_and_local_copies_without_fetching_or_creating() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
    fs::write(repo.checkout.join(".env"), "local").unwrap();
    let fetch_head = repo.checkout.join(".git/FETCH_HEAD");
    assert!(!fetch_head.exists());

    let output = repo.run(&["--dry-run", "--", "remotes/origin/topic"], 0);
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Would fetch origin/topic"));
    assert!(stderr.contains("Checkout: new branch topic tracking origin/topic"));
    assert!(stderr.contains("Would copy .env"));
    assert!(!fetch_head.exists());
    assert_eq!(repo.git(&["branch", "-a", "--list", "*topic"]), "");
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn a_symbolic_remote_destination_cannot_advance_the_checked_out_branch() {
    let repo = Repo::new();
    let start = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["commit", "--allow-empty", "-m", "next"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["reset", "--keep", &start]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/topic",
        "refs/heads/main",
    ]);
    let output = repo.run(&["topic", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("symbolic fetch destination 'refs/remotes/origin/topic'")
    );
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), start);
    repo.assert_no_checkout("sample project-topic");
}

#[test]
#[cfg(unix)]
fn preview_accepts_a_branch_with_a_dot_at_the_end_of_a_parent_component() {
    let repo = Repo::new();
    repo.git(&["branch", "foo./bar"]);
    repo.run(&["--dry-run", "foo./bar"], 0);
}

#[test]
fn preview_does_not_offer_to_replace_a_directory_blocked_by_a_symbolic_parent() {
    let repo = Repo::new();
    repo.git(&["symbolic-ref", "refs/heads/base", "refs/heads/missing"]);
    fs::create_dir(repo.sandbox.path().join("sample project-base-child")).unwrap();
    let output = repo.run(&["--yes", "--dry-run", "base/child"], 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("symbolic local branch 'base'"), "{stderr}");
    assert!(!stderr.contains("Would move"), "{stderr}");
}

#[test]
fn a_diverged_branch_is_refused_before_replacing_the_destination() {
    let repo = Repo::new();
    repo.git(&["switch", "-c", "topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "local topic"]);
    repo.git(&["switch", "main"]);
    repo.git(&["commit", "--allow-empty", "-m", "remote topic"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "original").unwrap();

    let output = repo.run(&["topic", "--yes"], 1);
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ahead by 1 and behind by 1"));
    assert!(stderr.contains("git branch -m"));
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"original");
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s", "topic"]),
        "local topic"
    );
}

#[test]
fn preview_reports_when_checking_the_start_point_would_require_fetching() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "main"]);
    repo.git(&["clone", "-b", "main", "../upstream.git", "../other"]);
    repo.git(&[
        "-C",
        "../other",
        "commit",
        "--allow-empty",
        "-m",
        "remote-only",
    ]);
    repo.git(&["-C", "../other", "push", "origin", "main"]);

    let result = repo.run(&["topic", "--dry-run"], 1);
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostic.contains("Cannot compare 'main' with origin/main without fetching"));
    assert!(diagnostic.contains("Update 'main' from origin/main, then retry."));
    assert!(
        diagnostic.contains("To create 'topic' from the current HEAD anyway, pass --allow-stale.")
    );
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s", "refs/remotes/origin/main"]),
        "base"
    );
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn rejects_stale_start_points_unless_explicitly_allowed() {
    let repo = Repo::new();
    repo.git(&["commit", "--allow-empty", "-m", "upstream"]);
    repo.git(&["push", "origin", "main"]);
    repo.git(&["reset", "--hard", "HEAD~"]);

    let refused = repo.run(&["topic"], 1);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("1 commit behind origin/main"));
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    repo.assert_no_checkout("sample project-topic");

    repo.run(&["topic", "--allow-stale"], 0);
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "topic"]), "base");
}

#[cfg(unix)]
#[test]
fn setup_failure_removes_the_tracking_branch_and_restores_its_prior_config() {
    let repo = Repo::new();
    repo.npm("printf 'install argv: %s\\n' \"$*\"\nexit 23");
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["config", "--add", "branch.topic.note", "first"]);
    repo.git(&["config", "--add", "branch.topic.note", "second\nline"]);
    repo.git(&["config", "branch.topic.remote", "previous"]);
    repo.git(&["config", "branch.topic.extra.note", "unrelated"]);

    let output = repo.run(&["topic"], 1);
    assert_eq!(output.stdout, b"install argv: install\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("23"));
    assert!(stderr.contains("Deleted branch 'topic'"));
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    assert_eq!(
        repo.git(&["config", "--null", "--get-all", "branch.topic.note"]),
        "first\0second\nline\0"
    );
    assert_eq!(
        repo.git(&["config", "--get-all", "branch.topic.remote"]),
        "previous"
    );
    assert_eq!(
        repo.git(&["config", "--get", "branch.topic.extra.note"]),
        "unrelated"
    );
    let merge = repo
        .command("git")
        .args(["config", "--get-all", "branch.topic.merge"])
        .output()
        .unwrap();
    expect_status(&merge, 1);
}

#[cfg(unix)]
#[test]
fn a_fast_forwarded_preexisting_branch_survives_setup_failure() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.npm("exit 29");
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);

    let output = repo.run(&["topic"], 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("29"));
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "topic"]), "manifest");
    repo.assert_no_checkout("sample project-topic");
}

#[cfg(unix)]
#[test]
fn a_created_branch_advanced_during_setup_survives_rollback() {
    let repo = Repo::new();
    repo.npm("git commit --allow-empty -qm 'commit during setup'\nexit 24");
    let output = repo.run(&["topic"], 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("24"));
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s", "topic"]),
        "commit during setup"
    );
    repo.assert_no_checkout("sample project-topic");
}

#[cfg(unix)]
#[test]
fn a_branch_checked_out_elsewhere_during_setup_is_not_deleted() {
    let repo = Repo::new();
    repo.npm("git checkout --quiet --detach\ngit worktree add --quiet ../rescue topic\nexit 27");
    let output = repo.run(&["topic"], 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("27"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("leaving the checkout untouched"));
    assert_eq!(
        repo.git(&[
            "-C",
            "../sample project-topic",
            "rev-parse",
            "--abbrev-ref",
            "HEAD"
        ]),
        "HEAD"
    );
    assert_eq!(
        repo.git(&["-C", "../rescue", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "topic"]), "manifest");
}

#[cfg(unix)]
#[test]
fn a_failed_run_cleans_up_after_its_stderr_reader_closes() {
    let repo = Repo::new();
    repo.npm(
        r#": > "$HOME/setup-started"
exit 1"#,
    );
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["config", "branch.topic.remote", "previous"]);
    repo.intercept_rollback(r"printf 'rollback diagnostic\n' >&2", "");
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = repo.cli().arg("topic").stderr(writer).output().unwrap();
    expect_status(&output, 1);
    assert!(repo.sandbox.path().join("setup-started").is_file());
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    assert_eq!(
        repo.git(&["config", "--get-all", "branch.topic.remote"]),
        "previous"
    );
}

#[cfg(unix)]
#[test]
fn sigint_during_setup_exits_130_and_cleans_up_its_checkout_and_branch() {
    let repo = Repo::new();
    repo.npm("kill -INT \"$PPID\"");
    let output = repo.run(&["topic"], 130);
    assert!(String::from_utf8_lossy(&output.stderr).contains("SIGINT"));
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[test]
fn a_branch_name_collision_cannot_replace_the_checkout_running_the_command() {
    let repo = Repo::new();
    repo.git(&[
        "worktree",
        "add",
        "-b",
        "feature/x",
        "--",
        "../sample project-feature-x",
    ]);
    let linked = repo.sandbox.path().join("sample project-feature-x");
    fs::write(linked.join("uncommitted"), "important").unwrap();
    let mut cli = repo.cli();
    // Linux trash stays in this fixture's XDG_DATA_HOME; do not authorize system trash elsewhere.
    #[cfg(target_os = "linux")]
    cli.arg("--yes");
    let output = cli.current_dir(&linked).arg("feature-x").output().unwrap();
    expect_status(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("holds the checkout you are running from")
    );
    assert_eq!(fs::read(linked.join("uncommitted")).unwrap(), b"important");
}

#[test]
fn submodule_worktrees_land_outside_the_parent_checkout() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "main"]);
    repo.git(&[
        "--git-dir=../upstream.git",
        "symbolic-ref",
        "HEAD",
        "refs/heads/main",
    ]);
    repo.git(&["submodule", "add", "../upstream.git", "modules/component"]);
    let output = repo
        .cli()
        .current_dir(repo.checkout.join("modules/component"))
        .args(["feature/sub"])
        .output()
        .unwrap();
    expect_status(&output, 0);
    let worktree = repo.sandbox.path().join("component-feature-sub");
    assert_eq!(
        fs::read(worktree.join("tracked.txt")).unwrap(),
        b"committed\n"
    );
    assert_eq!(
        repo.git(&["-C", "../component-feature-sub", "symbolic-ref", "HEAD"]),
        "refs/heads/feature/sub"
    );
    assert!(!repo.checkout.join("modules/component-feature-sub").exists());
}

#[cfg(unix)]
fn interactive_replacement(configure: impl FnOnce(&mut Command)) -> Output {
    use std::fs::File;
    use std::io::Write;
    let repo = Repo::new();
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "existing content").unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut terminal = File::from(pty.master);
    terminal.write_all(b"n\n\x04").unwrap();
    let mut command = repo.cli();
    configure(&mut command);
    let output = command
        .args(["topic", "--interactive"])
        .stdin(pty.slave)
        .output()
        .unwrap();
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"existing content");
    output
}

#[cfg(unix)]
#[test]
fn invisible_confirmation_is_a_failure_not_a_cancellation() {
    let output = interactive_replacement(|command| {
        command.stderr(fs::File::open("/dev/null").unwrap());
    });
    expect_status(&output, 1);
}

#[cfg(unix)]
#[test]
fn ci_refuses_to_prompt_even_with_interactive_terminal_input() {
    let output = interactive_replacement(|command| {
        command.env("CI", "true");
    });
    expect_status(&output, 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("disabled in CI")
            && stderr
                .split_once("--yes")
                .is_some_and(|(warning, _)| warning.contains("staged changes")),
        "{stderr}"
    );
    assert!(!stderr.contains("[y/N]"), "{stderr}");
}

#[test]
fn refusal_to_replace_an_existing_directory_does_not_fast_forward_the_local_branch() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "upstream"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "existing content").unwrap();
    let refused = repo.run(&["topic"], 1);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("non-interactive"));
    let (warning, _) = stderr
        .split_once("Re-run with --yes")
        .expect("approval instructions");
    assert!(
        warning.contains("Different branches can share a destination.")
            && warning.contains("Check the path with --dry-run"),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "Destination {:?} already exists.",
            PathBuf::from(repo.git(&["rev-parse", "--show-toplevel"]))
                .parent()
                .unwrap()
                .join("sample project-topic")
        )),
        "{stderr}"
    );
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "topic"]), "base");
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"existing content");
}

#[cfg(unix)]
#[path = "cli_parity/project_and_apps.rs"]
mod project_and_apps;

#[test]
fn accepts_the_literal_at_sign_as_a_branch_name() {
    let repo = Repo::new();
    repo.run(&["--", "@"], 0);
    assert_eq!(
        repo.git(&["-C", "../sample project-@", "symbolic-ref", "HEAD"]),
        "refs/heads/@"
    );
}

#[path = "cli_parity/files.rs"]
mod files;

#[test]
fn app_consumes_its_flag_shaped_name_and_boolean_flags_may_repeat() {
    let repo = Repo::new();
    let output = repo.run(
        &[
            "topic",
            "--no-setup",
            "--no-setup",
            "--dry-run",
            "--app",
            "--open",
        ],
        0,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Would skip project setup (--no-setup)"));
    assert!(stderr.contains("in \"--open\""));
}

#[cfg(unix)]
#[path = "cli_parity/git_rollback.rs"]
mod git_rollback;

#[cfg(target_os = "linux")]
#[test]
fn replacing_a_registered_destination_saves_local_files_in_the_trash() {
    let repo = Repo::new();
    let name = "sample project-topic";
    repo.git(&["worktree", "add", "-b", "unrelated", "../stale"]);
    fs::remove_dir_all(repo.sandbox.path().join("stale")).unwrap();
    repo.git(&[
        "worktree",
        "add",
        "-b",
        "previous",
        "../sample project-topic",
    ]);
    let destination = repo.sandbox.path().join(name);
    fs::write(destination.join("unsaved"), b"local data").unwrap();

    repo.run(&["topic", "--yes", "--no-setup"], 0);

    assert!(
        repo.git(&["worktree", "list", "--porcelain"])
            .contains("branch refs/heads/unrelated\n")
    );
    let trash = repo.sandbox.path().join("data/Trash/files").join(name);
    assert_eq!(fs::read(trash.join("unsaved")).unwrap(), b"local data");
    assert!(!destination.join("unsaved").exists());
    assert_eq!(
        repo.git(&[
            "-C",
            "../sample project-topic",
            "symbolic-ref",
            "--short",
            "HEAD"
        ]),
        "topic"
    );
    assert_eq!(
        repo.git(&["branch", "--list", "previous"]).trim(),
        "previous"
    );
}

#[cfg(unix)]
#[test]
fn version_reports_an_unwritable_stdout() {
    let output = Command::new(env!("CARGO_BIN_EXE_worktree-add"))
        .arg("--version")
        .stdout(fs::File::open("/dev/null").unwrap())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Could not write to stdout"));
}

#[cfg(unix)]
#[test]
fn an_unwritable_preview_is_a_failure() {
    let repo = Repo::new();
    let result = repo
        .cli()
        .args(["--dry-run", "topic"])
        .stderr(fs::File::open("/dev/null").unwrap())
        .status()
        .unwrap();
    assert_eq!(result.code(), Some(1));
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn short_help_lists_the_precautions_before_unattended_replacement() {
    assert_replacement_precautions("-h");
}

#[test]
fn long_help_lists_the_precautions_before_unattended_replacement() {
    assert_replacement_precautions("--help");
}

fn assert_replacement_precautions(flag: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_worktree-add"))
        .arg(flag)
        .output()
        .unwrap();
    expect_status(&output, 0);
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("Git 2.18 or newer"), "{flag}: {help}");
    let (_, warnings) = help
        .split_once("Before using --yes:")
        .unwrap_or_else(|| panic!("{flag}: missing 'Before using --yes:' in {help}"));
    let mut words = warnings.split_whitespace();
    let mut expect_warning = |expected: &str| {
        let count = expected.split_whitespace().count();
        let actual = words.by_ref().take(count).collect::<Vec<_>>().join(" ");
        assert_eq!(
            actual, expected,
            "{flag}: expected {expected:?} next in {warnings}"
        );
    };
    expect_warning("- Use Git 2.27 or newer with files ref storage.");
    expect_warning("- Preview with --dry-run. Different branches can share a destination.");
    expect_warning("- Check for worktrees of other repositories at or inside it.");
    expect_warning("Their locks won’t prevent replacement.");
    expect_warning("- Back up any linked worktree’s staged changes outside the destination.");
    expect_warning("This flag moves the destination to trash without prompting.");
}

#[cfg(unix)]
#[test]
fn help_fails_when_the_reader_has_closed_the_pipe() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_worktree-add"))
        .arg("--help")
        .stdout(writer)
        .output()
        .unwrap();
    expect_status(&output, 141);
    assert!(output.stderr.is_empty());
}

#[test]
fn a_locked_destination_is_not_a_replacement_candidate() {
    let repo = Repo::new();
    repo.git(&[
        "worktree",
        "add",
        "-b",
        "previous",
        "../sample project-topic",
    ]);
    repo.git(&[
        "worktree",
        "lock",
        "--reason",
        "offline",
        "../sample project-topic",
    ]);
    let result = repo.run(&["topic", "--yes", "--dry-run"], 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("locked worktree"));
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/previous"
    );
}

#[cfg(unix)]
fn changed_head_cannot_supply_an_unchecked_start(repo: &Repo, change: &str) {
    repo.git(&["push", "origin", "main"]);
    repo.intercept_git(&format!(
        r#"if [ "$1" = config ] && [ "${{3:-}}" = branch.autoSetupMerge ] && [ ! -e "$HOME/moved" ]; then
    touch "$HOME/moved"
    {change}
fi"#
    ));
    let destination = repo.sandbox.path().join("sample project-topic");
    let mut cli = repo.cli();
    #[cfg(target_os = "linux")]
    {
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep"), "valuable").unwrap();
        cli.arg("--yes");
    }
    let result = cli
        .args(["topic", "--no-setup", "--no-copy"])
        .output()
        .unwrap();
    expect_status(&result, 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("HEAD changed"));
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
    assert!(
        !repo
            .git(&["worktree", "list", "--porcelain"])
            .contains("sample project-topic")
    );
    #[cfg(target_os = "linux")]
    assert_eq!(fs::read(destination.join("keep")).unwrap(), b"valuable");
    #[cfg(not(target_os = "linux"))]
    assert!(!destination.exists());
}

#[cfg(unix)]
#[test]
fn a_new_commit_cannot_supply_an_unchecked_start() {
    let repo = Repo::new();
    changed_head_cannot_supply_an_unchecked_start(&repo, "git commit -q --allow-empty -m moved");
}

#[cfg(unix)]
#[test]
fn a_branch_switch_cannot_supply_an_unchecked_start() {
    let repo = Repo::new();
    repo.git(&["branch", "feature"]);
    repo.git(&["commit", "--allow-empty", "-m", "remote tip"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/feature"]);
    repo.git(&["reset", "--soft", "feature"]);
    let before_commit = repo.git(&["rev-parse", "HEAD"]);
    changed_head_cannot_supply_an_unchecked_start(&repo, "git switch -q feature");
    assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/feature");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), before_commit);
}

#[test]
fn refuses_to_replace_a_parent_and_preserves_its_registered_child() {
    let repo = Repo::new();
    let child = "../sample project-topic/child";
    repo.git(&["worktree", "add", "-b", "nested", child]);
    #[cfg(target_os = "linux")]
    let result = repo.run(&["topic", "--yes", "--no-setup", "--no-copy"], 1);
    #[cfg(not(target_os = "linux"))]
    let result = repo.run(&["topic", "--no-setup", "--no-copy"], 1);

    assert!(String::from_utf8_lossy(&result.stderr).contains("contains a registered worktree"));
    assert_eq!(
        repo.git(&["-C", child, "symbolic-ref", "HEAD"]),
        "refs/heads/nested"
    );
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[cfg(target_os = "linux")]
#[test]
fn offline_creation_from_a_non_utf8_current_branch_uses_its_tip() {
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new();
    repo.git(&["remote", "remove", "origin"]);
    let output = repo
        .command("git")
        .args(["switch", "-c"])
        .arg(std::ffi::OsStr::from_bytes(b"feature-\xff"))
        .output()
        .unwrap();
    expect_status(&output, 0);
    repo.git(&[
        "commit",
        "--quiet",
        "--allow-empty",
        "-m",
        "unique branch tip",
    ]);
    let expected = repo.git(&["rev-parse", "HEAD"]);
    repo.run(&["topic", "--offline", "--no-setup", "--no-copy"], 0);
    assert_eq!(repo.git(&["rev-parse", "topic"]), expected);
}

#[cfg(unix)]
#[test]
fn a_concurrent_branch_update_blocks_checkout_and_survives_rollback() {
    let repo = Repo::new();
    repo.git(&["commit", "--allow-empty", "-m", "next"]);
    repo.hook("touch \"$HOME/checked-out\"");
    repo.intercept_git(
        r#"if [ "$1" = branch ] && [ "${2:-}" = --no-track ] && [ "${4:-}" = topic ]; then
    git "$@"
    git update-ref refs/heads/topic HEAD^
    touch "$HOME/updated-branch"
    exit 0
fi"#,
    );
    let output = repo.run(&["topic", "--no-setup", "--no-copy"], 1);
    let updated = repo.sandbox.path().join("updated-branch").is_file();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        updated && stderr.contains("no longer matches the planned start"),
        "competing update ran: {updated}\nstderr: {stderr}"
    );
    assert!(!repo.sandbox.path().join("checked-out").exists());
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD^"])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_lock_acquired_after_planning_prevents_replacement() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    repo.intercept_git(
        r#"if [ "$1" = update-ref ] && [ "${3:-}" = 'worktree-add: reserve' ]; then
    git worktree lock "../sample project-topic"
fi"#,
    );
    let output = repo.run(&["topic", "--yes"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("locked worktree"),
        "{output:?}"
    );
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/old"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn replacing_a_linked_worktree_saves_its_index_and_submodule_repository() {
    let repo = Repo::new();
    repo.git(&["push", "-u", "origin", "main"]);
    repo.git(&[
        "-C",
        "../upstream.git",
        "symbolic-ref",
        "HEAD",
        "refs/heads/main",
    ]);
    let original = repo.add_old_worktree_at_topic_destination();
    repo.git_at(
        &original.checkout,
        &["submodule", "add", "../upstream.git", "child"],
    );
    let child = repo.git_at(&original.checkout.join("child"), &["rev-parse", "HEAD"]);
    fs::write(original.checkout.join("tracked.txt"), "staged").unwrap();
    repo.git_at(&original.checkout, &["add", "tracked.txt"]);
    let index = fs::read(original.admin.join("index")).unwrap();
    fs::write(original.checkout.join("tracked.txt"), "unstaged").unwrap();
    repo.run(&["topic", "--yes", "--no-setup"], 0);
    let saved = repo.trashed_worktree(&original);
    assert_eq!(fs::read(saved.admin.join("index")).unwrap(), index);
    let git_dir = saved.admin.join("modules/child");
    let saved_git = |args: &[&str]| {
        repo.git_with(|git| {
            git.arg("--git-dir")
                .arg(&git_dir)
                .args(["--work-tree", "."])
                .args(args)
        })
    };
    assert_eq!(saved_git(&["rev-parse", "HEAD"]), child);
    assert_eq!(saved_git(&["cat-file", "-t", &child]), "commit");
    assert_eq!(
        fs::read(saved.checkout.join("tracked.txt")).unwrap(),
        b"unstaged"
    );
    assert_eq!(
        fs::read(saved.checkout.join("child/tracked.txt")).unwrap(),
        b"committed\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_linked_worktree_with_a_missing_git_file_keeps_its_registration_in_place() {
    let repo = Repo::new();
    let LinkedWorktree { checkout, admin } = repo.add_old_worktree_at_topic_destination();
    fs::remove_file(checkout.join(".git")).unwrap();
    let index = fs::read(admin.join("index")).unwrap();
    let result = repo.run(&["topic", "--yes", "--no-setup"], 1);
    assert_eq!(fs::read(admin.join("index")).unwrap(), index);
    assert_eq!(
        fs::read(checkout.join("tracked.txt")).unwrap(),
        b"committed\n"
    );
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(
        message.contains("Missing linked worktree file")
            && message.contains("git worktree prune --dry-run --verbose"),
        "{message}"
    );
    assert_eq!(
        fs::read(admin.join("HEAD")).unwrap(),
        b"ref: refs/heads/old\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_restore_during_retirement_keeps_the_restored_checkout_and_ignored_files() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::write(repo.checkout.join(".git/info/exclude"), "ignored\n").unwrap();
    fs::write(target.join("ignored"), "valuable").unwrap();
    repo.intercept_git(
        r#"saved="$XDG_DATA_HOME/Trash/files/sample project-topic"
if [ -d "$saved" ]; then
    target="../sample project-topic"
    if [ -d "$target" ]; then rmdir "$target"; fi
    mv "$saved" "$target"
    touch "$HOME/restored"
fi"#,
    );
    repo.run(&["topic", "--yes", "--no-setup"], 1);
    assert!(repo.sandbox.path().join("restored").exists());
    assert_eq!(fs::read(target.join("ignored")).unwrap(), b"valuable");
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/old"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_lock_that_git_does_not_list_still_protects_the_registration() {
    let repo = Repo::new();
    let LinkedWorktree { checkout, admin } = repo.add_old_worktree_at_topic_destination();
    let output = repo.replace_topic_locking_after_listing(&checkout, LockAfterListing::AfterTrash);
    assert!(String::from_utf8_lossy(&output.stderr).contains("locked worktree"));
    assert_eq!(
        fs::read(admin.join("HEAD")).unwrap(),
        b"ref: refs/heads/old\n"
    );
    assert!(admin.join("locked").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn replacing_the_confirmed_directory_with_another_checkout_cancels_the_move() {
    let repo = Repo::new();
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "$2" = list ]; then
    if [ -e "$HOME/listed" ]; then
        mv "../sample project-topic" ../original
        git worktree add -q -b old "../sample project-topic"
        printf valuable > "../sample project-topic/keep"
    else
        touch "$HOME/listed"
    fi
fi"#,
    );
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("registration changed"));
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"valuable");
}

#[test]
fn the_shared_git_directory_cannot_be_a_destination() {
    let repo = Repo::new();
    repo.git(&["init", "--separate-git-dir=../sample project-topic"]);
    let output = repo.run(&["topic", "--offline", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("shared Git directory"),
        "{output:?}"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[cfg(unix)]
#[test]
fn changing_main_during_branch_creation_does_not_change_the_planned_start() {
    let repo = Repo::new();
    repo.git(&["config", "branch.autoSetupMerge", "always"]);
    let start = repo.git(&["rev-parse", "HEAD"]);
    repo.intercept_git(
        r#"if [ "$1" = branch ] && [ ! -e "$HOME/advanced" ]; then
    git commit -q --allow-empty -m moved
    touch "$HOME/advanced"
fi"#,
    );
    repo.run(&["topic", "--no-copy", "--no-setup"], 0);
    assert_ne!(repo.git(&["rev-parse", "main"]), start);
    assert_eq!(repo.git(&["rev-parse", "topic"]), start);
    assert_eq!(
        repo.git(&["config", "branch.topic.merge"]),
        "refs/heads/main"
    );
    assert_eq!(repo.git(&["config", "branch.topic.remote"]), ".");
}

#[cfg(target_os = "linux")]
#[test]
fn swapping_an_ordinary_directory_cancels_the_move() {
    let repo = Repo::new();
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    repo.intercept_git(
        r#"if [ "$1" = ls-remote ] && [ ! -e ../original ]; then
    mv "../sample project-topic" ../original
    mkdir "../sample project-topic"
    printf valuable > "../sample project-topic/keep"
fi"#,
    );
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Destination changed"),
        "{output:?}"
    );
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"valuable");
}

#[cfg(target_os = "linux")]
#[test]
fn a_missing_planned_branch_stops_before_replacement() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "valuable").unwrap();
    repo.intercept_git(r#"if [ "$1" = ls-remote ]; then git branch -D topic; fi"#);
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Local branch 'topic' changed"),
        "{output:?}"
    );
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"valuable");
}

#[cfg(target_os = "linux")]
#[test]
fn another_submodule_checkout_keeps_the_old_registration_in_place() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "main"]);
    repo.git(&[
        "-C",
        "../upstream.git",
        "symbolic-ref",
        "HEAD",
        "refs/heads/main",
    ]);
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    repo.git(&[
        "-C",
        "../sample project-topic",
        "submodule",
        "add",
        "../upstream.git",
        "deps/child",
    ]);
    repo.git(&[
        "-C",
        "../sample project-topic/deps/child",
        "worktree",
        "add",
        "--detach",
        "../../../outside",
    ]);
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("another checkout") && stderr.contains("outside"),
        "{stderr}"
    );
    assert_eq!(repo.git(&["-C", "../outside", "status", "--porcelain"]), "");
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/old"
    );
}

#[cfg(target_os = "linux")]
fn read_trashinfo_path(trashinfo: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let content = fs::read_to_string(trashinfo).unwrap();
    let encoded = content
        .lines()
        .find_map(|line| line.strip_prefix("Path="))
        .unwrap_or_else(|| panic!("missing Path= in {content}"));
    let mut bytes = encoded.as_bytes().iter().copied();
    let mut decoded = Vec::with_capacity(encoded.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let pair = [bytes.next().unwrap(), bytes.next().unwrap()];
            let hex = std::str::from_utf8(&pair).unwrap();
            decoded.push(u8::from_str_radix(hex, 16).unwrap());
        } else {
            decoded.push(byte);
        }
    }
    PathBuf::from(std::ffi::OsString::from_vec(decoded))
}

#[cfg(target_os = "linux")]
#[test]
fn interrupt_during_retirement_reports_where_to_recover() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "$2" = list ] && [ -d "$XDG_DATA_HOME/Trash/files" ]; then
    kill -INT "$PPID"
    exit 1
fi"#,
    );
    let output = repo.run(&["topic", "--yes", "--no-setup"], 130);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let sandbox = repo.sandbox.path().canonicalize().unwrap();
    let original = sandbox.join("sample project-topic");
    let staged = read_trashinfo_path(
        &repo
            .sandbox
            .path()
            .join("data/Trash/info/sample project-topic.trashinfo"),
    );
    let staging_dir = staged.parent().unwrap();
    assert_eq!(staging_dir.parent(), Some(sandbox.as_path()));
    assert!(
        staging_dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".worktree-add-")),
        "{staged:?}"
    );
    assert_eq!(
        staged.file_name(),
        Some(std::ffi::OsStr::new("sample project-topic"))
    );
    assert!(
        stderr.matches("SIGINT").count() == 1
            && stderr.contains(&format!("Moved '{}' to trash.", original.display()))
            && stderr.contains("Check its Git registration")
            && stderr.contains(&format!(
                "Moved {original:?} to trash from {staged:?}. Recover files in a separate directory"
            )),
        "{stderr}"
    );
    assert!(
        repo.sandbox
            .path()
            .join("data/Trash/files/sample project-topic/tracked.txt")
            .is_file()
    );
}

#[cfg(target_os = "linux")]
enum TipRace {
    DeleteFetched,
    MoveFetched,
    MoveLocal,
}

#[cfg(target_os = "linux")]
#[test]
fn a_deleted_fetched_tip_stops_before_replacement() {
    let (repo, _) = assert_tip_change_stops_replacement(
        TipRace::DeleteFetched,
        "Fetched branch 'origin/topic' changed",
    );
    assert_eq!(repo.git(&["for-each-ref", "refs/remotes/origin/topic"]), "");
}

#[cfg(target_os = "linux")]
#[test]
fn a_moved_fetched_tip_stops_before_replacement() {
    let (repo, new_tip) = assert_tip_change_stops_replacement(
        TipRace::MoveFetched,
        "Fetched branch 'origin/topic' changed",
    );
    assert_eq!(
        repo.git(&["rev-parse", "--verify", "refs/remotes/origin/topic"]),
        new_tip
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_moved_local_tip_stops_before_replacement() {
    let (repo, new_tip) =
        assert_tip_change_stops_replacement(TipRace::MoveLocal, "Local branch 'topic' changed");
    assert_eq!(
        repo.git(&["rev-parse", "--verify", "refs/heads/topic"]),
        new_tip
    );
}

#[cfg(target_os = "linux")]
fn assert_tip_change_stops_replacement(race: TipRace, expected: &str) -> (Repo, String) {
    let repo = Repo::new();
    let old_tip = repo.git(&["rev-parse", "HEAD"]);
    if matches!(race, TipRace::MoveLocal) {
        repo.git(&["branch", "topic"]);
    }
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "other tip"]);
    let new_tip = repo.git(&["rev-parse", "HEAD"]);
    assert_ne!(new_tip, old_tip);
    let change = match race {
        TipRace::DeleteFetched => {
            format!("git update-ref -d refs/remotes/origin/topic {old_tip}")
        }
        TipRace::MoveFetched => {
            format!("git update-ref refs/remotes/origin/topic HEAD {old_tip}")
        }
        TipRace::MoveLocal => format!("git update-ref refs/heads/topic HEAD {old_tip}"),
    };
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "valuable").unwrap();
    repo.intercept_git(&format!(
        r#"if [ "$1" = fetch ]; then
    git "$@"
    touch "$HOME/fetched"
    exit 0
fi
if [ "$1" = worktree ] && [ "$2" = list ] && [ -f "$HOME/fetched" ] && [ ! -f "$HOME/changed" ]; then
    {change}
    touch "$HOME/changed"
fi"#
    ));
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(repo.sandbox.path().join("changed").is_file(), "{stderr}");
    assert!(stderr.contains(expected), "{stderr}");
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"valuable");
    (repo, new_tip)
}

#[cfg(unix)]
#[test]
fn a_new_directory_in_place_of_the_reservation_stays_empty() {
    let repo = Repo::new();
    repo.intercept_git(
        r#"if [ "$1" = branch ] && [ "${2:-}" = --no-track ]; then
    mv "../sample project-topic" "../reserved"
    mkdir "../sample project-topic"
fi"#,
    );
    let output = repo.run(&["topic", "--no-setup", "--no-copy"], 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Destination was replaced"), "{stderr}");
    let target = repo.sandbox.path().join("sample project-topic");
    assert!(fs::read_dir(target).unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn moving_the_branch_after_fast_forward_blocks_checkout() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "next"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.hook("touch \"$HOME/checked-out\"");
    repo.intercept_git(
        r#"if [ "$1" = update-ref ] && [ "${3:-}" = 'worktree-add: fast-forward' ]; then
    git "$@"
    git update-ref refs/heads/topic HEAD^
    exit 0
fi"#,
    );
    let output = repo.run(&["topic", "--no-setup", "--no-copy"], 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("local branch changed before checkout"),
        "{stderr}"
    );
    assert!(!repo.sandbox.path().join("checked-out").exists());
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD^"])
    );
}

#[cfg(unix)]
#[test]
fn the_main_worktree_can_be_inside_the_destination_through_a_shared_git_directory_symlink() {
    let repo = Repo::new();
    repo.git(&["init", "--separate-git-dir=../metadata"]);
    repo.git(&["worktree", "add", "-b", "other", "../linked"]);
    let parent = repo.sandbox.path().join("main-topic");
    fs::create_dir_all(parent.join("nested")).unwrap();
    let main = parent.join("main");
    let linked = repo.sandbox.path().join("linked");
    std::os::unix::fs::symlink(
        "../main-topic/nested",
        repo.sandbox.path().join("metadata/link"),
    )
    .unwrap();
    repo.git(&[
        "config",
        "--file",
        "../metadata/config",
        "core.worktree",
        "link/../main",
    ]);
    fs::rename(&repo.checkout, &main).unwrap();
    let output = repo
        .cli()
        .current_dir(linked)
        .args(["topic", "--dry-run", "--yes", "--offline"])
        .output()
        .unwrap();
    expect_status(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Refusing to replace the main worktree"),
        "{output:?}"
    );
    assert_eq!(
        fs::read_to_string(main.join("tracked.txt")).unwrap(),
        "committed\n"
    );
}

#[test]
fn separate_metadata_does_not_make_the_primary_checkout_replaceable() {
    let repo = Repo::new();
    repo.git(&["init", "--separate-git-dir=../metadata"]);
    repo.git(&["worktree", "add", "-b", "other", "../linked"]);
    let mut cli = repo.cli();
    let main = repo.sandbox.path().join("linked-topic");
    fs::rename(&repo.checkout, &main).unwrap();
    let output = cli
        .current_dir(repo.sandbox.path().join("linked"))
        .args(["topic", "--dry-run", "--offline"])
        .output()
        .unwrap();
    expect_status(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("main worktree"),
        "{output:?}"
    );
    assert!(main.join(".git").is_file());
}

#[test]
fn a_checkout_in_a_git_registration_protects_both_directories() {
    let repo = Repo::new();
    let LinkedWorktree { checkout, admin } = repo.add_old_worktree_at_topic_destination();
    let nested = admin.join("nested");
    repo.add_worktree("nested", &nested);
    let output = repo.run(&["topic", "--dry-run"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("registration contains a registered worktree"),
        "{output:?}"
    );
    assert!(checkout.join(".git").is_file());
    assert!(nested.join(".git").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn a_changed_destination_branch_protects_the_same_registration() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "$2" = list ]; then
    if [ -e "$HOME/listed" ]; then
        git -C "../sample project-topic" checkout -q -b switched
    else
        touch "$HOME/listed"
    fi
fi"#,
    );
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("registration changed"),
        "{output:?}"
    );
    assert_eq!(
        repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
        "refs/heads/switched"
    );
}

#[cfg(target_os = "linux")]
fn on_topic_tip_verification(repo: &Repo, action: &str) {
    repo.intercept_git(&format!(
        r#"
if [ "$1" = ls-remote ]; then touch "$HOME/queried"; fi
if [ "$*" = "show-ref --verify --hash -- refs/heads/topic" ] && [ -f "$HOME/queried" ]; then
    {action}
fi
"#
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn a_branch_checked_out_during_final_tip_verification_prevents_replacement() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "valuable").unwrap();
    on_topic_tip_verification(
        &repo,
        r#"if [ ! -e ../later ]; then git worktree add -q ../later topic; fi"#,
    );
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("already checked out"),
        "{output:?}"
    );
    assert_eq!(
        repo.git(&["-C", "../later", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"valuable");
}

#[test]
fn a_branch_in_the_main_worktree_does_not_direct_switches_to_the_metadata_parent() {
    let repo = Repo::new();
    let store = repo.sandbox.path().join("metadata-parent");
    fs::create_dir(&store).unwrap();
    repo.git(&["init", "--separate-git-dir=../metadata-parent/.git"]);
    repo.git(&["worktree", "add", "-b", "other", "../linked"]);
    let output = repo
        .cli()
        .current_dir(repo.sandbox.path().join("linked"))
        .args(["main", "--offline", "--dry-run"])
        .output()
        .unwrap();
    expect_status(&output, 1);
    let advice = String::from_utf8_lossy(&output.stderr);
    assert!(
        advice.contains("Branch 'main' is already checked out in the main worktree.\nOpen the main worktree or switch to another branch")
            && !advice.contains("metadata-parent"),
        "{advice}"
    );
}

#[test]
fn separate_metadata_named_dot_git_does_not_hide_the_main_checkout() {
    let repo = Repo::new();
    fs::create_dir(repo.sandbox.path().join("store")).unwrap();
    repo.git(&["init", "--separate-git-dir=../store/.git"]);
    repo.git(&["worktree", "add", "-b", "other", "../linked"]);
    let mut cli = repo.cli();
    let parent = repo.sandbox.path().join("store-topic");
    fs::create_dir(&parent).unwrap();
    let main = parent.join("main");
    fs::rename(&repo.checkout, &main).unwrap();
    let output = cli
        .current_dir(repo.sandbox.path().join("linked"))
        .args(["topic", "--dry-run", "--offline", "--yes"])
        .output()
        .unwrap();
    expect_status(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("main worktree"),
        "{output:?}"
    );
    assert!(main.join(".git").is_file());
}

#[cfg(unix)]
#[test]
fn separate_metadata_still_allows_rollback_of_a_newly_reserved_directory() {
    let repo = Repo::new();
    repo.npm("touch \"$HOME/setup-started\"\nexit 41");
    repo.git(&["init", "--separate-git-dir=../metadata"]);
    repo.git(&["worktree", "add", "-b", "other", "../linked"]);
    let output = repo
        .cli()
        .current_dir(repo.sandbox.path().join("linked"))
        .args(["topic", "--offline", "--no-copy"])
        .output()
        .unwrap();
    expect_status(&output, 1);
    assert!(
        repo.sandbox.path().join("setup-started").exists(),
        "{output:?}"
    );
    repo.assert_no_checkout("linked-topic");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[cfg(unix)]
#[test]
fn an_interrupt_stops_a_prepared_hook_before_the_branch_moves() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "next"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.run_interrupted_ref_hook(
        git_rollback::RefHookPhase::UpdateRef,
        git_rollback::RefHookSignal::Interrupt,
        &["topic", "--no-copy", "--no-setup"],
    );
    assert!(!repo.checkout.join(".git/refs/heads/topic.lock").exists());
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD^"])
    );
}

#[cfg(unix)]
#[test]
fn failed_config_restore_names_the_fields_without_disclosing_their_values() {
    let repo = Repo::new();
    repo.npm(
        r#"touch "../sample project/.git/config.lock"
exit 23"#,
    );
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["config", "branch.topic.remote", "prior-private-value"]);
    let output = repo.run(&["topic", "--no-copy"], 1);
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("Cannot lock")
            && message.contains("branch.topic.remote")
            && message.contains("branch.topic.merge")
            && !message.contains("prior-private-value"),
        "{message}"
    );
}

#[cfg(unix)]
#[test]
fn rollback_never_removes_the_checkout_that_reused_the_public_path() {
    let repo = Repo::new();
    repo.npm("exit 23");
    repo.git(&["branch", "keep"]);
    repo.intercept_git(
        r#"if [ "$1" = worktree ] && [ "$2" = remove ]; then
    dir="../sample project-topic"
    if [ -d "$dir" ]; then git worktree move "$dir" ../moved; fi
    git worktree add -q "$dir" keep
    printf valuable > "$dir/local"
fi"#,
    );
    repo.run(&["topic", "--no-copy"], 1);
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
fn a_stale_gitfile_without_a_registration_can_be_replaced() {
    let repo = Repo::new();
    let dir = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(".git"), "gitdir: ../missing-registration\n").unwrap();
    repo.run(&["topic", "--yes", "--dry-run", "--no-setup"], 0);
    assert!(dir.join(".git").exists());
    #[cfg(target_os = "linux")]
    {
        repo.run(&["topic", "--yes", "--no-setup", "--no-copy"], 0);
        assert_eq!(
            repo.git(&["-C", "../sample project-topic", "symbolic-ref", "HEAD"]),
            "refs/heads/topic"
        );
        assert_eq!(
            fs::read(
                repo.sandbox
                    .path()
                    .join("data/Trash/files/sample project-topic/.git")
            )
            .unwrap(),
            b"gitdir: ../missing-registration\n"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn failed_reservation_abort_after_trash_still_saves_the_registration() {
    let repo = Repo::new();
    let original = repo.add_old_worktree_at_topic_destination();
    let index = fs::read(original.admin.join("index")).unwrap();
    repo.intercept_git(
        r#"
if [ "$1" = update-ref ] && [ "${3:-}" = 'worktree-add: reserve' ]; then
    git "$@"
    exit 1
fi
"#,
    );
    let output = repo.run(&["topic", "--offline", "--yes"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("git update-ref failed")
            && String::from_utf8_lossy(&output.stderr)
                .contains("to trash. Check its Git registration"),
        "{output:?}"
    );
    let saved = repo.trashed_worktree(&original);
    assert!(saved.checkout.join(".git").is_file());
    assert_eq!(
        fs::read(saved.checkout.join("tracked.txt")).unwrap(),
        b"committed\n"
    );
    assert_eq!(fs::read(saved.admin.join("index")).unwrap(), index);
    assert!(!original.admin.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_prepared_replacement_holds_the_fetched_start_until_the_move() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let dest = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&dest).unwrap();
    repo.intercept_git(r#"if [ "$1" = update-ref ] && [ "${3:-}" = 'worktree-add: reserve' ]; then
    touch "$HOME/reserving"
fi
if [ "$1" = worktree ] && [ "$2" = list ] && [ -f "$HOME/reserving" ]; then
    if [ -d "../sample project-topic" ] && [ ! -f "$HOME/before-staging" ]; then
        if git update-ref -d refs/remotes/origin/topic; then
            echo changed > "$HOME/before-staging"
        else
            echo blocked > "$HOME/before-staging"
        fi
    elif [ ! -e "../sample project-topic" ] && [ ! -d "$XDG_DATA_HOME/Trash/files" ] && [ ! -f "$HOME/while-staged" ]; then
        if git update-ref -d refs/remotes/origin/topic; then
            echo changed > "$HOME/while-staged"
        else
            echo blocked > "$HOME/while-staged"
        fi
    fi
fi"#,
    );
    repo.run(&["topic", "--yes", "--no-copy", "--no-setup"], 0);
    assert_eq!(
        fs::read(repo.sandbox.path().join("before-staging")).unwrap(),
        b"blocked\n"
    );
    assert_eq!(
        fs::read(repo.sandbox.path().join("while-staged")).unwrap(),
        b"blocked\n"
    );
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "origin/topic"])
    );
}

#[cfg(unix)]
#[test]
fn termination_while_holding_checkout_locks_releases_them() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.git(&["worktree", "add", "-b", "other", "../other"]);
    repo.git(&["commit", "--allow-empty", "-m", "next"]);
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    let locks = [
        ".git/index.lock",
        ".git/HEAD.lock",
        ".git/worktrees/other/index.lock",
        ".git/worktrees/other/HEAD.lock",
    ];
    let all_held = locks.map(|path| format!("[ -f '{path}' ]")).join(" && ");
    repo.intercept_git(&format!(
        r#"if [ "$1" = worktree ] && [ "$2" = list ] && {all_held}; then
    kill -TERM "$PPID"
fi"#,
    ));
    let output = repo.run(&["topic", "--no-copy", "--no-setup"], 143);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("SIGTERM"),
        "{output:?}"
    );
    let surviving: Vec<_> = locks
        .into_iter()
        .filter(|path| repo.checkout.join(path).try_exists().unwrap())
        .collect();
    assert_eq!(surviving, Vec::<&str>::new());
    assert_eq!(
        repo.git(&["rev-parse", "topic"]),
        repo.git(&["rev-parse", "HEAD^"])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn preview_can_pin_a_destination_without_reading_its_contents() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    let repo = Repo::new();
    let target = repo.sandbox.path().join("sample project-topic");
    fs::write(&target, "keep").unwrap();
    let output = if rustix::process::geteuid().is_root() {
        const NOBODY_ID: u32 = 65534;
        let cli_bin = repo.sandbox.path().join("bin/worktree-add");
        // Copy in a separate process so parallel tests cannot inherit a writable FD and hit ETXTBSY.
        assert!(
            Command::new("cp")
                .arg(env!("CARGO_BIN_EXE_worktree-add"))
                .arg(&cli_bin)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            repo.sandbox.path().join("gitconfig"),
            "[safe]\n\tdirectory = *\n",
        )
        .unwrap();
        assert!(
            Command::new("chmod")
                .args(["-R", "a+rX"])
                .arg(repo.sandbox.path())
                .status()
                .unwrap()
                .success()
        );
        fs::set_permissions(&target, fs::Permissions::from_mode(0o000)).unwrap();
        let probe = Command::new("/bin/sh")
            .args(["-c", r#"exec < "$1""#, "sh"])
            .arg(&target)
            .env("LC_ALL", "C")
            .uid(NOBODY_ID)
            .gid(NOBODY_ID)
            .output()
            .unwrap();
        assert!(
            !probe.status.success()
                && String::from_utf8_lossy(&probe.stderr)
                    .to_ascii_lowercase()
                    .contains("permission denied"),
            "expected PermissionDenied opening mode-000 target as uid {NOBODY_ID}: {probe:?}"
        );
        let output = repo
            .command(cli_bin.to_str().unwrap())
            .uid(NOBODY_ID)
            .gid(NOBODY_ID)
            .args(["topic", "--dry-run", "--yes"])
            .output()
            .unwrap();
        expect_status(&output, 0);
        output
    } else {
        fs::set_permissions(&target, fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(
            fs::File::open(&target)
                .expect_err("destination must be unreadable on this runner")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        repo.run(&["topic", "--dry-run", "--yes"], 0)
    };
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Would move"),
        "{output:?}"
    );
    assert_eq!(
        fs::metadata(target).unwrap().permissions().mode() & 0o777,
        0
    );
}

#[cfg(all(unix, not(target_os = "linux")))]
#[test]
fn an_unreadable_destination_names_the_path() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let target = repo.sandbox.path().join("sample project-topic");
    fs::write(&target, "keep").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(
        fs::File::open(&target)
            .expect_err("destination must be unreadable on this runner")
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let output = repo.run(&["topic", "--dry-run", "--yes"], 1);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Cannot open destination") && error.contains("sample project-topic"),
        "{error}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_new_child_checkout_blocks_replacement_before_staging() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.git(&["branch", "child"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    on_topic_tip_verification(
        &repo,
        r#"
if [ -f .git/index.lock ] && [ ! -e "../sample project-topic/child" ]; then
    git worktree add --no-checkout "../sample project-topic/child" child
fi
"#,
    );
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Checkout registrations changed during the transaction")
            && !error.contains("Restored"),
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
    assert!(!repo.sandbox.path().join("data/Trash/files").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_new_checkout_of_the_requested_branch_blocks_trash_after_staging() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "local").unwrap();
    repo.intercept_git(r#"if [ "$1" = worktree ] && [ "$2" = list ] && [ -f .git/index.lock ] && [ ! -e "../sample project-topic" ] && [ ! -e "../other" ]; then
    git worktree add --no-checkout "../other" topic || exit 1
fi"#,
    );
    let output = repo.run(&["topic", "--yes", "--no-setup"], 1);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("already checked out") && error.contains("Restored"),
        "{error}"
    );
    assert_eq!(
        repo.git(&["-C", "../other", "symbolic-ref", "HEAD"]),
        "refs/heads/topic"
    );
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"local");
    assert!(!repo.sandbox.path().join("data/Trash/files").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_lock_created_after_the_staged_listing_restores_the_original_checkout() {
    let repo = Repo::new();
    let LinkedWorktree { checkout, admin } = repo.add_old_worktree_at_topic_destination();
    let gitfile = fs::read(checkout.join(".git")).unwrap();
    fs::write(checkout.join("keep"), "local").unwrap();
    let output = repo.replace_topic_locking_after_listing(&checkout, LockAfterListing::WhileStaged);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("locked worktree") && error.contains("Restored"),
        "{error}"
    );
    assert!(admin.join("locked").exists());
    assert_eq!(fs::read(checkout.join(".git")).unwrap(), gitfile);
    assert_eq!(fs::read(checkout.join("keep")).unwrap(), b"local");
    assert!(!repo.sandbox.path().join("data/Trash/files").exists());
}

#[test]
fn preview_keeps_missing_promisor_objects_out_of_a_partial_clone() {
    let mut repo = Repo::new();
    repo.git(&[
        "-C",
        "../upstream.git",
        "config",
        "uploadpack.allowFilter",
        "true",
    ]);
    repo.git(&["push", "origin", "main"]);
    repo.git(&[
        "clone",
        "--no-local",
        "--filter=blob:none",
        "-b",
        "main",
        "../upstream.git",
        "../partial",
    ]);
    repo.git(&["commit", "--allow-empty", "-m", "new main"]);
    repo.git(&["push", "origin", "main"]);
    let next = repo.git(&["rev-parse", "HEAD"]);
    repo.checkout = repo.sandbox.path().join("partial");
    assert_eq!(
        repo.git(&["config", "--get", "remote.origin.promisor"]),
        "true"
    );
    let verify_missing = || {
        let objects = repo.git(&[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ]);
        assert!(!objects.lines().any(|id| id == next));
    };
    verify_missing();
    let result = repo.run(&["topic", "--dry-run"], 1);
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    let observed = (
        repo.supports_no_lazy_fetch(),
        diagnostic.contains("Cannot compare 'main' with origin/main without fetching"),
        diagnostic.contains("Cannot preview a partial clone"),
    );
    assert!(
        matches!(observed, (true, true, false) | (false, false, true)),
        "(Git supports --no-lazy-fetch, comparison refusal, older-Git refusal) = {observed:?}\n{diagnostic}"
    );
    verify_missing();
}

#[test]
fn a_linked_checkout_moved_inside_its_registered_location_blocks_replacement() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    let parent = repo.sandbox.path().join("sample project-topic");
    let temp = repo.sandbox.path().join("other");
    fs::rename(&parent, &temp).unwrap();
    fs::create_dir(&parent).unwrap();
    fs::rename(temp, parent.join("child")).unwrap();
    let result = repo.run(&["topic", "--dry-run"], 1);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("Cannot locate the worktree")
            && error.contains("child")
            && error.contains(".git"),
        "{error}"
    );
    assert_eq!(
        repo.git(&[
            "-C",
            "../sample project-topic/child",
            "symbolic-ref",
            "HEAD"
        ]),
        "refs/heads/old"
    );
}

#[test]
fn a_submodule_checkout_moved_out_of_the_destination_blocks_replacement() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "main"]);
    repo.git(&[
        "-C",
        "../upstream.git",
        "symbolic-ref",
        "HEAD",
        "refs/heads/main",
    ]);
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    repo.git(&[
        "-C",
        "../sample project-topic",
        "submodule",
        "add",
        "../upstream.git",
        "child",
    ]);
    repo.git(&[
        "-C",
        "../sample project-topic/child",
        "worktree",
        "add",
        "--detach",
        "../nested",
    ]);
    repo.run(&["topic", "--yes", "--dry-run", "--no-setup"], 0);
    let source = repo.sandbox.path().join("sample project-topic/nested");
    let external = repo.sandbox.path().join("outside");
    fs::rename(source, &external).unwrap();
    let result = repo.run(&["topic", "--yes", "--dry-run"], 1);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("Cannot verify submodule checkout")
            && error.contains("nested")
            && error.contains("Repair")
            && error.contains("checkout must be inside")
            && error.contains("choose a branch name that maps to a different directory"),
        "{error}"
    );
    assert_eq!(repo.git(&["-C", "../outside", "status", "--porcelain"]), "");
}

#[test]
fn replacing_an_empty_directory_cannot_redirect_a_moved_worktrees_index() {
    let repo = Repo::new();
    repo.git(&["worktree", "add", "-b", "old", "../sample project-topic"]);
    let target = repo.sandbox.path().join("sample project-topic");
    fs::write(target.join("tracked.txt"), "saved in old index").unwrap();
    repo.git(&["-C", "../sample project-topic", "add", "tracked.txt"]);
    fs::rename(&target, repo.sandbox.path().join("moved")).unwrap();
    fs::create_dir(&target).unwrap();
    let result = repo.run(&["topic", "--dry-run", "--yes", "--no-setup"], 1);
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("repair its registration"), "{error}");
    assert_eq!(
        repo.git(&["-C", "../moved", "symbolic-ref", "HEAD"]),
        "refs/heads/old"
    );
    assert_eq!(
        repo.git(&["-C", "../moved", "show", ":tracked.txt"]),
        "saved in old index"
    );
    assert_eq!(fs::read_dir(target).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn an_explicitly_disabled_promisor_allows_preview_on_older_git() {
    let repo = Repo::new();
    repo.git(&["branch", "topic"]);
    repo.git(&["config", "remote.origin.promisor", "off"]);
    repo.intercept_git("if [ \"$1\" = --no-lazy-fetch ]; then exit 129; fi");
    repo.run(&["topic", "--offline", "--dry-run"], 0);
    repo.git(&["config", "--add", "remote.origin.promisor", "yes"]);
    repo.git(&["config", "--add", "remote.origin.promisor", "false"]);
    let output = repo.run(&["topic", "--offline", "--dry-run"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Cannot preview a partial clone"),
        "{output:?}"
    );
}

#[test]
fn preview_can_copy_a_file_in_place_of_a_sparse_directory() {
    let repo = Repo::new();
    let sparse = repo.checkout.join("excluded");
    fs::create_dir(&sparse).unwrap();
    fs::write(sparse.join(".gitignore"), "sample\n").unwrap();
    repo.git(&["add", "excluded/.gitignore"]);
    repo.git(&["commit", "-m", "ignore"]);
    repo.git(&["update-index", "--skip-worktree", "excluded/.gitignore"]);
    fs::remove_file(sparse.join(".gitignore")).unwrap();
    fs::remove_dir(&sparse).unwrap();
    fs::write(&sparse, "local").unwrap();
    repo.git(&["branch", "topic"]);
    let output = repo.run(&["topic", "--offline", "--dry-run"], 0);
    let plan = String::from_utf8_lossy(&output.stderr);
    assert!(
        plan.contains("Would copy excluded unless its path conflicts"),
        "{plan}"
    );
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(fs::read(&sparse).unwrap(), b"local");
}

#[test]
fn preview_does_not_download_missing_ignore_blob_with_default_pathspecs() {
    assert_skip_worktree_ignore_blob_not_downloaded(&[]);
}

#[test]
fn preview_does_not_download_missing_ignore_blob_with_literal_pathspecs() {
    assert_skip_worktree_ignore_blob_not_downloaded(&[("GIT_LITERAL_PATHSPECS", "1")]);
}

// Not a partial clone: older Git stops those at the preflight, before the ignore check.
#[cfg(unix)]
#[test]
fn preview_reports_a_missing_ignore_blob_hidden_by_a_symlink() {
    let repo = Repo::new();
    let ignore = repo.checkout.join(".gitignore");
    fs::write(&ignore, "sample\n").unwrap();
    repo.git(&["add", ".gitignore"]);
    repo.git(&["commit", "-m", "ignore"]);
    repo.git(&["update-index", "--skip-worktree", ".gitignore"]);
    repo.git(&["branch", "topic"]);
    fs::remove_file(&ignore).unwrap();
    std::os::unix::fs::symlink("missing", &ignore).unwrap();
    let blob = repo.git(&["rev-parse", "HEAD:.gitignore"]);
    let (directory, file) = blob.split_at(2);
    fs::remove_file(
        repo.checkout
            .join(".git/objects")
            .join(directory)
            .join(file),
    )
    .unwrap();
    fs::write(repo.checkout.join("sample"), "local").unwrap();
    let output = repo.run(&["topic", "--offline", "--dry-run"], 1);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("Cannot preview local files without the indexed .gitignore"),
        "{error}"
    );
}

fn assert_skip_worktree_ignore_blob_not_downloaded(env: &[(&str, &str)]) {
    let mut repo = Repo::new();
    fs::write(repo.checkout.join(".gitignore"), "sample\n").unwrap();
    repo.git(&["add", ".gitignore"]);
    repo.git(&["commit", "-m", "ignore"]);
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    repo.git(&[
        "clone",
        "--no-checkout",
        "--no-local",
        "--filter=blob:none",
        ".",
        "../partial",
    ]);
    repo.checkout = repo.sandbox.path().join("partial");
    repo.git(&["read-tree", "HEAD"]);
    repo.git(&["update-index", "--skip-worktree", ".gitignore"]);
    repo.git(&["branch", "topic"]);
    fs::write(repo.checkout.join("sample"), "local").unwrap();
    let inventory = || {
        repo.git(&[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ])
    };
    let before = inventory();
    let blob = repo.git(&["rev-parse", "HEAD:.gitignore"]);
    assert!(!before.lines().any(|id| id == blob));
    let output = repo
        .cli()
        .envs(env.iter().copied())
        .args(["topic", "--offline", "--dry-run"])
        .output()
        .unwrap();
    expect_status(&output, 1);
    let error = String::from_utf8_lossy(&output.stderr);
    let observed = (
        repo.supports_no_lazy_fetch(),
        error.contains("Cannot preview local files without the indexed .gitignore"),
        error.contains("Cannot preview a partial clone"),
    );
    assert!(
        matches!(observed, (true, true, false) | (false, false, true)),
        "(Git supports --no-lazy-fetch, missing-ignore refusal, older-Git refusal) = {observed:?}\n{error}"
    );
    assert_eq!(inventory(), before);
}
