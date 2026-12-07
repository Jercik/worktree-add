use super::*;

fn next_project() -> Repo {
    let repo = Repo::new();
    fs::write(
        repo.checkout.join("package.json"),
        r#"{"packageManager":"pnpm@10","dependencies":{"next":"16"}}"#,
    )
    .unwrap();
    fs::create_dir(repo.checkout.join("app")).unwrap();
    fs::write(repo.checkout.join("app/layout.ts"), "").unwrap();
    repo.git(&["add", "package.json", "app/layout.ts"]);
    repo.git(&["commit", "-m", "add routes"]);
    repo
}

#[test]
fn runs_supported_next_typegen_after_frozen_install_in_the_destination() {
    let repo = next_project();
    executable(
        &repo,
        "pnpm",
        r#"
case "$*" in
    'install --frozen-lockfile') touch installed ;;
    'exec next --help') test -f installed; printf '%s\n' '  typegen [directory]' ;;
    'exec next typegen') printf '%s\n' 'generated' > routes.d.ts ;;
    *) exit 2 ;;
esac"#,
    );
    repo.run(&["topic"], 0);
    assert_eq!(
        fs::read(repo.sandbox.path().join("sample project-topic/routes.d.ts")).unwrap(),
        b"generated\n",
    );
    assert!(!repo.checkout.join("routes.d.ts").exists());
}

#[test]
fn failed_help_probe_warns_without_undoing_the_checkout() {
    let repo = next_project();
    executable(
        &repo,
        "pnpm",
        r#"
case "$*" in
    'install --frozen-lockfile') exit 0 ;;
    'exec next --help') printf '%s\n' '  typegen [directory]'; exit 1 ;;
    *) exit 2 ;;
esac"#,
    );
    let output = repo.run(&["topic"], 0);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Skipping next typegen"));
    assert!(
        repo.sandbox
            .path()
            .join("sample project-topic/app/layout.ts")
            .is_file()
    );
}

#[test]
fn failing_typegen_fails_setup_and_rolls_back() {
    let repo = next_project();
    executable(
        &repo,
        "pnpm",
        r#"
case "$*" in
    'install --frozen-lockfile') exit 0 ;;
    'exec next --help') printf '%s\n' '  typegen [directory]' ;;
    'exec next typegen') exit 7 ;;
    *) exit 2 ;;
esac"#,
    );
    let output = repo.run(&["topic"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains(r#"Command "pnpm exec next typegen" exited with code 7."#)
    );
    repo.assert_no_checkout("sample project-topic");
}

#[cfg(target_os = "macos")]
#[test]
fn opens_the_directory_with_the_default_handler() {
    let repo = Repo::new();
    executable(
        &repo,
        "open",
        r#"test "$#" -eq 1 && printf '%s\n' 'default' > "$1/handler""#,
    );
    repo.run(&["topic", "--open"], 0);
    assert_eq!(
        fs::read(repo.sandbox.path().join("sample project-topic/handler")).unwrap(),
        b"default\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn named_app_launches_are_literal_and_a_failed_one_does_not_stop_the_rest() {
    let repo = Repo::new();
    executable(
        &repo,
        "open",
        r#"
test "$#" -eq 3
test "$1" = '-a'
case "$2" in
    'Example Editor') printf '%s\n' 'launched' > "$3/editor" ;;
    *) printf '%s\n' 'not installed' >&2; exit 1 ;;
esac"#,
    );
    let output = repo
        .cli()
        .env("WORKTREE_ADD_APP", "ignored")
        .args([
            "topic",
            "--open",
            "--app",
            "Missing --flag",
            "--app",
            "Bad\u{85}",
            "--app",
            "Example Editor",
        ])
        .output()
        .unwrap();
    expect_status(&output, 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(r#"Failed to open "Missing --flag": not installed."#));
    assert!(stderr.contains("application arguments are not supported"));
    assert!(stderr.contains("contains control characters"));
    assert_eq!(
        fs::read(repo.sandbox.path().join("sample project-topic/editor")).unwrap(),
        b"launched\n"
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn unavailable_executable_and_rejected_control_character_leave_the_checkout_in_place() {
    let repo = Repo::new();
    let output = repo.run(
        &[
            "topic",
            "--app",
            "/nonexistent-example/bin/editor --flag",
            "--app",
            "Bad\u{85}",
        ],
        0,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(r#"Failed to open "/nonexistent-example/bin/editor --flag""#));
    assert!(stderr.contains("application arguments are not supported"));
    assert!(stderr.contains("contains control characters"));
    assert!(
        repo.sandbox
            .path()
            .join("sample project-topic/tracked.txt")
            .is_file()
    );
}
