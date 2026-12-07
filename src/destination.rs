use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::{Logger, check_interrupted, git, process};

fn prompt_refusal(name: &str, interactive: bool) -> Option<String> {
    let ci = std::env::var("CI").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let tty = io::stdin().is_terminal();
    if !interactive {
        let hint = if ci { " (CI is enabled)" } else { "" };
        Some(format!(
            "Directory '{name}' already exists{hint}.\nRefusing to prompt in non-interactive mode.\nRe-run with --interactive to confirm, or --yes to move it to trash."
        ))
    } else if !tty && ci {
        Some(format!(
            "Directory '{name}' already exists, and CI mode is enabled.\nInteractive prompts are disabled in CI.\nRe-run with --yes to move the directory to trash, or remove it manually."
        ))
    } else if !tty {
        Some(format!(
            "Directory '{name}' already exists, but stdin is not a TTY.\nRe-run with --yes to move it to trash, or remove it manually."
        ))
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn move_to_trash(path: &Path) -> Result<()> {
    // Use FileManager rather than Finder so a noninteractive run needs no Automation permission.
    let script = r#"use framework "Foundation"
on run argv
    set fileURL to current application's NSURL's fileURLWithPath:(item 1 of argv)
    set fm to current application's NSFileManager's defaultManager()
    set {ok, failure} to fm's trashItemAtURL:fileURL resultingItemURL:(missing value) |error|:(reference)
    if not ok then error (failure's localizedDescription() as text)
end run"#;
    let output = process::output(
        std::process::Command::new("/usr/bin/osascript")
            .args(["-l", "AppleScript", "-e", script])
            .arg(path)
            .stdin(std::process::Stdio::null()),
    )?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim_end());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn move_to_trash(path: &Path) -> Result<()> {
    Ok(trash::delete(path)?)
}

pub(super) fn clear(
    plan: &git::WorktreePlan,
    yes: bool,
    interactive: bool,
    log: &Logger,
) -> Result<bool> {
    let destination = &plan.destination;
    match fs::symlink_metadata(destination) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(true),
        other => other.with_context(|| format!("Cannot inspect '{}'", destination.display()))?,
    };
    let name = destination
        .file_name()
        .context("Destination has no file name")?
        .to_string_lossy();
    if !yes && let Some(message) = prompt_refusal(&name, interactive) {
        if log.dry_run {
            log.warn(format!(
                "Dry run: {}",
                message
                    .replacen("Directory", "directory", 1)
                    .replace('\n', " ")
            ));
            return Ok(false);
        }
        bail!("{message}");
    }
    if log.dry_run {
        let action = if yes { "move" } else { "prompt to move" };
        log.step(format!(
            "Would {action} existing directory '{name}' to trash"
        ));
        return Ok(yes);
    }
    if !yes {
        eprint!(
            "Directory '{name}' already exists. Move to trash and recreate? (You can restore it from your system trash if needed) [y/N] "
        );
        io::stderr().flush()?;
        let answer = process::confirmation_line()?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            eprintln!("Operation cancelled.");
            return Ok(false);
        }
    }
    let registered = git::registered_worktree(&plan.root, destination)?;
    check_interrupted()?;
    log.step(format!("Moving existing directory '{name}' to trash..."));
    move_to_trash(destination).context("Failed to move existing directory to trash")?;
    log.success("Directory moved to trash successfully");
    if registered {
        log.detail(format!("Pruning stale worktree registration for '{name}'."));
        let output = git::command(&plan.root)
            .args(["worktree", "prune"])
            .output()?;
        git::check_output(output, "worktree prune")
            .with_context(|| format!("Failed to prune stale worktree registration for '{name}'. Run 'git worktree prune' and retry."))?;
    }
    Ok(true)
}
