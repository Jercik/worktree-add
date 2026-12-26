use std::env;
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, Output};
use tempfile::TempDir;

struct Repo {
    sandbox: TempDir,
    checkout: PathBuf,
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

    fn git(&self, args: &[&str]) -> String {
        let output = self.command("git").args(args).output().unwrap();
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
    use std::os::unix::fs::PermissionsExt;
    let path = repo.sandbox.path().join("bin").join(name);
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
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
    assert!(String::from_utf8_lossy(&repeated.stderr).contains("already checked out"));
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
            .contains("Skipping vendor/nested (nested git repository).")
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
fn preview_shows_remote_tracking_and_local_copies_without_fetching_or_creating() {
    let repo = Repo::new();
    repo.git(&["push", "origin", "HEAD:refs/heads/topic"]);
    repo.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
    fs::write(repo.checkout.join(".env"), "local").unwrap();

    let output = repo.run(&["--dry-run", "--", "remotes/origin/topic"], 0);
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Would fetch origin/topic"));
    assert!(stderr.contains("Checkout: new branch topic tracking origin/topic"));
    assert!(stderr.contains("Would copy .env"));
    assert_eq!(repo.git(&["branch", "-a", "--list", "*topic"]), "");
    repo.assert_no_checkout("sample project-topic");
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
    repo.assert_no_checkout("sample project-topic");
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
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = repo.cli().arg("topic").stderr(writer).output().unwrap();
    expect_status(&output, 1);
    assert!(repo.sandbox.path().join("setup-started").is_file());
    repo.assert_no_checkout("sample project-topic");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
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
fn a_linked_checkout_cannot_be_replaced_by_a_different_branch_with_the_same_directory_name() {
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
                .is_some_and(|(warning, _)| warning.contains("save staged changes")),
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
    assert!(String::from_utf8_lossy(&refused.stderr).contains("non-interactive"));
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
