use super::*;

#[cfg(unix)]
#[test]
fn post_checkout_hooks_can_read_and_modify_checked_out_files() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let hook = repo.checkout.join(".git/hooks/post-checkout");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        "#!/bin/sh\ncat tracked.txt > hook-saw\nprintf 'hook edit\\n' > tracked.txt\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    repo.run(&["topic", "--no-setup"], 0);
    let target = repo.sandbox.path().join("sample project-topic");
    assert_eq!(fs::read(target.join("hook-saw")).unwrap(), b"committed\n");
    assert_eq!(
        fs::read(target.join("tracked.txt")).unwrap(),
        b"hook edit\n"
    );
    assert_eq!(
        fs::read(repo.checkout.join("tracked.txt")).unwrap(),
        b"committed\n"
    );
}

#[cfg(unix)]
#[test]
fn local_files_do_not_follow_destination_symlinks_or_replace_dangling_ones() {
    use std::os::unix::fs::symlink;
    let repo = Repo::new();
    fs::create_dir(repo.sandbox.path().join("outside")).unwrap();
    repo.git(&["switch", "-c", "topic"]);
    symlink("../outside", repo.checkout.join("config")).unwrap();
    symlink("absent", repo.checkout.join("settings")).unwrap();
    repo.git(&["add", "config", "settings"]);
    repo.git(&["commit", "-m", "links on topic"]);
    repo.git(&["switch", "main"]);
    fs::create_dir(repo.checkout.join("config")).unwrap();
    fs::write(repo.checkout.join("config/local"), "local settings").unwrap();
    fs::write(repo.checkout.join("settings"), "other settings").unwrap();
    repo.run(&["topic", "--no-setup"], 0);
    let target = repo.sandbox.path().join("sample project-topic");
    assert_eq!(
        fs::read_link(target.join("settings")).unwrap(),
        Path::new("absent")
    );
    assert_eq!(
        fs::read_link(target.join("config")).unwrap(),
        Path::new("../outside")
    );
    assert!(!target.join("absent").exists());
    assert!(!repo.sandbox.path().join("outside/local").exists());
}

#[test]
fn sparse_checkout_keeps_excluded_paths_absent() {
    let repo = Repo::new();
    fs::create_dir(repo.checkout.join("included")).unwrap();
    fs::write(repo.checkout.join("included/note"), "included\n").unwrap();
    fs::create_dir(repo.checkout.join("excluded")).unwrap();
    fs::write(repo.checkout.join("excluded/note"), "excluded\n").unwrap();
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "sparse paths"]);
    repo.git(&["sparse-checkout", "set", "included"]);
    repo.run(&["topic", "--no-setup", "--no-copy"], 0);
    let target = repo.sandbox.path().join("sample project-topic");
    assert_eq!(
        fs::read(target.join("included/note")).unwrap(),
        b"included\n"
    );
    assert!(!target.join("excluded").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn invalid_local_names_are_reported_together_but_skipped_directories_are_exempt() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new();
    fs::create_dir(repo.checkout.join("node_modules")).unwrap();
    fs::write(
        repo.checkout
            .join("node_modules")
            .join(OsStr::from_bytes(b"\xff")),
        "",
    )
    .unwrap();
    fs::create_dir(repo.checkout.join(OsStr::from_bytes(b"\xfe"))).unwrap();
    fs::write(
        repo.checkout.join(OsStr::from_bytes(b"\xfe/.git")),
        "gitdir: broken\n",
    )
    .unwrap();
    fs::write(repo.checkout.join(OsStr::from_bytes(b"\xfe/config")), "").unwrap();
    fs::write(repo.checkout.join(OsStr::from_bytes(b"a\xff")), "local").unwrap();
    fs::write(repo.checkout.join(OsStr::from_bytes(b"b\xfe")), "local").unwrap();
    let output = repo.run(&["topic", "--dry-run"], 1);
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(
        errors.contains(r#"Skipping "\376" (nested git repository)."#),
        "{errors}"
    );
    assert!(errors.contains(r#"Cannot copy local files whose names are not valid UTF-8: "a\377", "b\376". Rename them, or re-run with --no-copy."#), "{errors}");
}

#[cfg(target_os = "macos")]
#[test]
fn checkout_shares_clean_apfs_data_but_obeys_git_content_and_metadata_rules() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    fs::create_dir(repo.checkout.join("src")).unwrap();
    fs::write(repo.checkout.join("src/clean"), "unchanged\n").unwrap();
    fs::write(repo.checkout.join("tool"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(
        repo.checkout.join("tool"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::write(repo.checkout.join("translated"), "stored\n").unwrap();
    fs::write(repo.checkout.join("crlf"), "line\n").unwrap();
    fs::write(repo.checkout.join("metadata"), "metadata\n").unwrap();
    fs::write(
        repo.checkout.join(".gitattributes"),
        "translated filter=fixture\ncrlf text eol=crlf\n",
    )
    .unwrap();
    repo.git(&["config", "filter.fixture.smudge", "sed s/stored/checkout/"]);
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "checkout fixture"]);
    fs::write(repo.checkout.join("tracked.txt"), "local edits\n").unwrap();
    fs::write(repo.checkout.join(".env"), "local file\n").unwrap();
    fs::set_permissions(
        repo.checkout.join("tool"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let xattr = Command::new("/usr/bin/xattr")
        .args(["-w", "example.attribute", "extra"])
        .arg(repo.checkout.join("metadata"))
        .output()
        .unwrap();
    expect_status(&xattr, 0);

    repo.run(&["topic", "--no-setup"], 0);
    let target = repo.sandbox.path().join("sample project-topic");
    assert_eq!(
        fs::read(target.join("tracked.txt")).unwrap(),
        b"committed\n"
    );
    assert_eq!(fs::read(target.join("translated")).unwrap(), b"checkout\n");
    assert_eq!(fs::read(target.join("crlf")).unwrap(), b"line\r\n");
    assert_eq!(fs::read(target.join("metadata")).unwrap(), b"metadata\n");
    assert_eq!(
        fs::metadata(target.join("tool"))
            .unwrap()
            .permissions()
            .mode()
            & 0o100,
        0o100
    );
    let xattr = Command::new("/usr/bin/xattr")
        .args(["-p", "example.attribute"])
        .arg(target.join("metadata"))
        .output()
        .unwrap();
    expect_status(&xattr, 1);

    // Older Git cannot prove the hook list is empty, so tracked files use ordinary checkout.
    let hook_list = repo
        .command("git")
        .args(["hook", "list", "post-checkout"])
        .output()
        .unwrap();
    if hook_list.status.code() != Some(1) {
        eprintln!("Skipping block-sharing check: git hook list is unavailable");
        return;
    }
    let ids = Command::new("/usr/bin/swift")
        .args(["-e", r#"
import Foundation
let files = try CommandLine.arguments.dropFirst().map {
    try URL(fileURLWithPath: $0).resourceValues(forKeys: [.volumeSupportsFileCloningKey, .fileContentIdentifierKey])
}
func shared(_ a: Int, _ b: Int) -> Bool {
    files[a].fileContentIdentifier != nil && files[a].fileContentIdentifier == files[b].fileContentIdentifier
}
if files[0].volumeSupportsFileCloning == false { print("unsupported") }
else { print(shared(0, 1), shared(2, 3)) }
"#])
        .arg(repo.checkout.join("src/clean")).arg(target.join("src/clean"))
        .arg(repo.checkout.join(".env")).arg(target.join(".env")).output().unwrap();
    expect_status(&ids, 0);
    let shared = String::from_utf8(ids.stdout).unwrap();
    if shared.trim() != "unsupported" {
        assert_eq!(shared.trim(), "true true");
    }
    fs::write(target.join("src/clean"), "separate\n").unwrap();
    fs::write(target.join(".env"), "separate\n").unwrap();
    assert_eq!(
        fs::read(repo.checkout.join("src/clean")).unwrap(),
        b"unchanged\n"
    );
    assert_eq!(
        fs::read(repo.checkout.join(".env")).unwrap(),
        b"local file\n"
    );
}
