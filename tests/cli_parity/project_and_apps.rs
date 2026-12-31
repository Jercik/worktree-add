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
    'exec next typegen') test -f installed; printf '%s\n' 'generated' > routes.d.ts ;;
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
    'exec next --help') printf '%s\n' '  typegen [directory]'; touch probed-help; exit 1 ;;
    *) exit 2 ;;
esac"#,
    );
    let output = repo.run(&["topic"], 0);
    assert!(String::from_utf8_lossy(&output.stderr).contains(
        "Skipping next typegen: could not confirm support from the installed Next.js CLI."
    ));
    let checkout = repo.sandbox.path().join("sample project-topic");
    assert!(checkout.join("probed-help").is_file());
    assert!(checkout.join("app/layout.ts").is_file());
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
    'Missing --flag') printf '%s\n' 'not installed' >&2; exit 1 ;;
    *) : > "$HOME/unexpected-launch"; exit 1 ;;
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
    assert!(!repo.sandbox.path().join("unexpected-launch").exists());
    assert_eq!(
        fs::read(repo.sandbox.path().join("sample project-topic/editor")).unwrap(),
        b"launched\n"
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn unavailable_executable_and_rejected_control_character_leave_the_checkout_in_place() {
    let repo = Repo::new();
    executable(&repo, "Bad\u{85}", "echo unexpected-launch >&3");
    executable(&repo, "fixture-editor", "echo editor-launched >&3");
    // Detached launchers inherit fd 3, so output() waits for their markers before returning.
    let output = repo
        .command("sh")
        .args([
            "-c",
            r#"exec "$@" 3>&1"#,
            "sh",
            env!("CARGO_BIN_EXE_worktree-add"),
            "topic",
            "--verbose",
            "--app",
            "/nonexistent-example/bin/editor --flag",
            "--app",
            "Bad\u{85}",
            "--app",
            "fixture-editor",
        ])
        .output()
        .unwrap();
    expect_status(&output, 0);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| line == "editor-launched"),
        "{stdout}"
    );
    assert!(!stdout.contains("unexpected-launch"), "{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(r#"Failed to open "/nonexistent-example/bin/editor --flag""#));
    assert!(stderr.contains("application arguments are not supported"));
    assert!(stderr.contains("contains control characters"));
    assert!(stderr.contains(r#"Opening "/nonexistent-example/bin/editor --flag""#));
    assert!(!stderr.contains(r#"Opening "Bad"#));
    assert!(
        repo.sandbox
            .path()
            .join("sample project-topic/tracked.txt")
            .is_file()
    );
}

fn assert_conditional_setup(stderr: &str) {
    assert!(
        stderr.contains(
            "Would install dependencies if the new worktree’s root package.json parses as a JSON object"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("and the detected package manager is supported"),
        "{stderr}"
    );
    assert!(
        stderr.contains("If detection finds no manager, setup defaults to npm"),
        "{stderr}"
    );
    assert!(
        stderr.contains("rush.json or detection reports Rush"),
        "{stderr}"
    );
    assert!(
        stderr.contains("pass --no-setup and run rush install in the new worktree"),
        "{stderr}"
    );
    assert!(stderr.contains("A missing file skips setup"), "{stderr}");
    assert!(
        stderr.contains("A read or parse error stops the run"),
        "{stderr}"
    );
    let (_, typegen) = stderr
        .split_once("Would run next typegen if all checks pass after installation")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(
        typegen.contains("root package.json declares next as a nonempty string in dependencies or devDependencies"),
        "{typegen}"
    );
    assert!(
        typegen.contains("checks devDependencies only if dependencies.next is missing or null"),
        "{typegen}"
    );
    assert!(
        typegen.contains("At least one of these directories exists in the new worktree: app, pages, src/app, src/pages"),
        "{typegen}"
    );
    assert!(
        typegen.contains("installed Next.js CLI help command succeeds and lists typegen"),
        "{typegen}"
    );
}

#[test]
fn preview_describes_conditional_setup_without_a_destination() {
    let repo = Repo::new();
    let output = repo.run(&["topic", "--dry-run"], 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Checkout: new branch topic from HEAD"),
        "{stderr}"
    );
    let sibling = repo
        .sandbox
        .path()
        .canonicalize()
        .unwrap()
        .join("sample project-topic");
    assert!(
        stderr.contains(&format!("Destination: {sibling:?}")),
        "{stderr}"
    );
    assert_conditional_setup(&stderr);
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn replacement_preview_ignores_the_old_destination_when_planning_setup_and_copy() {
    let repo = Repo::new();
    fs::write(repo.checkout.join(".env"), "new").unwrap();
    let old = repo.sandbox.path().join("sample project-topic");
    fs::create_dir(&old).unwrap();
    fs::write(old.join(".env"), "old").unwrap();
    fs::write(old.join("package.json"), r#"{"packageManager":"yarn@4"}"#).unwrap();
    executable(&repo, "yarn", "touch version-probed\nprintf '4.0.0\\n'");
    let output = repo.run(&["topic", "--yes", "--dry-run"], 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Would copy .env unless its path conflicts with the new checkout."));
    assert_conditional_setup(&stderr);
    assert!(!stderr.contains("yarn install"));
    assert!(!old.join("version-probed").exists());
    assert_eq!(fs::read(old.join(".env")).unwrap(), b"old");
}

#[test]
fn reports_and_executes_npm_ci_for_a_locked_npm_project() {
    let repo = Repo::new();
    repo.npm(r#"test "$#" -eq 1 && printf '%s\n' "$1" > install-command"#);
    fs::write(repo.checkout.join("package-lock.json"), "{}").unwrap();
    repo.git(&["add", "package-lock.json"]);
    repo.git(&["commit", "-m", "lock dependencies"]);
    let output = repo.run(&["topic", "--verbose"], 0);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Running npm ci …"));
    assert_eq!(
        fs::read(
            repo.sandbox
                .path()
                .join("sample project-topic/install-command")
        )
        .unwrap(),
        b"ci\n"
    );
}

#[test]
fn an_invalid_manifest_blocks_installation_before_scripts_run() {
    let repo = Repo::new();
    fs::write(repo.checkout.join("package.json"), "{").unwrap();
    fs::write(repo.checkout.join("package-lock.json"), "{}").unwrap();
    repo.git(&["add", "package.json", "package-lock.json"]);
    repo.git(&["commit", "-m", "invalid manifest"]);
    executable(&repo, "npm", r#": > "$HOME/npm-invoked""#);
    let output = repo.run(&["topic"], 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Invalid manifest") && stderr.contains("package.json"),
        "{stderr}"
    );
    assert!(
        !repo
            .sandbox
            .path()
            .join("npm-invoked")
            .try_exists()
            .unwrap()
    );
    repo.assert_no_checkout("sample project-topic");
}

#[test]
fn failed_yarn_version_check_stops_setup_instead_of_guessing_install_flags() {
    let repo = Repo::new();
    fs::write(
        repo.checkout.join("package.json"),
        r#"{"packageManager":"yarn@4"}"#,
    )
    .unwrap();
    repo.git(&["add", "package.json"]);
    repo.git(&["commit", "-m", "use yarn"]);
    executable(
        &repo,
        "yarn",
        r#"if [ "$1" = --version ]; then echo "no version available" >&2; exit 7; fi
: > "$HOME/yarn-invoked""#,
    );
    let output = repo.run(&["topic"], 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("yarn --version failed"), "{stderr}");
    assert!(stderr.contains("no version available"), "{stderr}");
    assert!(
        !repo
            .sandbox
            .path()
            .join("yarn-invoked")
            .try_exists()
            .unwrap()
    );
    repo.assert_no_checkout("sample project-topic");
}
