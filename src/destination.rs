use std::fs;
use std::io::{self, IsTerminal};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::{Logger, check_interrupted, git, process};

const INDEX_WARNING: &str =
    "For a linked worktree, save staged changes first: Git may prune its registration and index.";

struct Prompt {
    interactive: bool,
    ci: bool,
    terminal_input: bool,
}

impl Prompt {
    fn refusal(&self, name: &str) -> Option<String> {
        let reason = if self.ci {
            "Interactive prompts are disabled in CI."
        } else if !self.interactive {
            "Refusing to prompt in non-interactive mode. To confirm, run with --interactive from a terminal with stdin attached."
        } else if !self.terminal_input {
            "Cannot prompt because stdin is not a TTY."
        } else {
            return None;
        };
        Some(format!(
            "Directory '{name}' already exists. {reason}\n{INDEX_WARNING}\nRe-run with --yes to move the directory to trash without prompting, or remove it manually."
        ))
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
    let prompt = Prompt {
        interactive,
        ci: std::env::var("CI").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
        terminal_input: io::stdin().is_terminal(),
    };
    if !yes && let Some(message) = prompt.refusal(&name) {
        if log.dry_run {
            log.preview_warning(&message)?;
            return Ok(false);
        }
        bail!("{message}");
    }
    if log.dry_run {
        let action = if yes { "move" } else { "prompt to move" };
        log.preview(format!(
            "Would {action} existing directory '{name}' to trash. {INDEX_WARNING}"
        ))?;
        return Ok(yes);
    }
    if !yes {
        log.write_stderr(format_args!(
            "Directory '{name}' already exists. You can recover files from trash. {INDEX_WARNING}\nMove to trash and recreate? [y/N] "
        )).context("Could not display confirmation")?;
        let answer = process::confirmation_line()?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            crate::logger::write_diagnostic(format_args!("Operation cancelled."));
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
        git::output_without_cancellation(git::command(&plan.root).args(["worktree", "prune"]))
            .with_context(|| format!("Failed to prune stale worktree registration for '{name}'. Run 'git worktree prune' and retry."))?;
    }
    Ok(true)
}
