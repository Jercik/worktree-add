use std::io::{self, IsTerminal};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::{git, process};

const REPLACEMENT_WARNING: &str = "Check for worktrees from other repositories at or inside the destination. They can move to trash even if locked. Back up staged changes outside the destination before replacing a linked worktree. For a worktree of this repository, the tool trashes the registration (including the index) separately. For a worktree of another repository, only the directory moves. Pruning the registration left in that repository discards this worktree’s index, including staged changes.";

fn prompt_refusal(interactive: bool) -> Option<&'static str> {
    let reason = if std::env::var("CI").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        "Interactive prompts are disabled in CI."
    } else if !interactive {
        "Refusing to prompt in non-interactive mode. To confirm, run with --interactive and without --dry-run from a terminal with stdin attached."
    } else if !io::stdin().is_terminal() {
        "Cannot prompt because stdin is not a TTY."
    } else {
        return None;
    };
    Some(reason)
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
    let output = crate::process::protected_output(
        std::process::Command::new("/usr/bin/osascript")
            .args(["-l", "AppleScript", "-e", script])
            .arg(path),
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

pub(super) fn clear(plan: &git::WorktreePlan, yes: bool, interactive: bool) -> Result<bool> {
    let log = plan.logger();
    let destination = plan.destination();
    let Some(replacement) = plan.replacement()? else {
        return Ok(true);
    };
    let warning = if !yes && let Some(reason) = prompt_refusal(interactive) {
        let (precaution, rerun) = if log.dry_run {
            ("", "Re-run without --dry-run and with --yes")
        } else {
            (
                "Different branches can share a destination. Check the path with --dry-run before approving replacement.\n",
                "Re-run with --yes",
            )
        };
        let message = format!(
            "Destination {destination:?} already exists. {precaution}{reason}\n{REPLACEMENT_WARNING}\n{rerun} to move the destination to trash without prompting. If you remove a linked worktree yourself, use `git worktree remove` from its repository."
        );
        if !log.dry_run {
            bail!("{message}");
        }
        log.preview_warning(&message)?;
        String::new()
    } else {
        format!(" {REPLACEMENT_WARNING}")
    };
    if log.dry_run {
        let action = if yes {
            "Would move"
        } else {
            "With approval, would move"
        };
        log.preview(format!(
            "{action} existing destination {destination:?} to trash.{warning}"
        ))?;
        return Ok(true);
    }
    if !yes {
        log.write_stderr(format_args!(
            "Destination {destination:?} already exists. {REPLACEMENT_WARNING}\nMove it to trash and create a worktree at that path? [y/N] "
        ))
        .context("Could not display confirmation")?;
        let answer = process::confirmation_line()?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            crate::logger::write_diagnostic(format_args!("Operation cancelled."));
            return Ok(false);
        }
    }
    log.step(format!(
        "Moving existing destination {destination:?} to trash..."
    ));
    replacement.retire(move_to_trash)?;
    log.success("Destination moved to trash successfully");
    Ok(true)
}
