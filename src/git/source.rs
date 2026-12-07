use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use super::{commit, fetch, local_ref, normalize, optional, origin_head, origin_ref, run};
use crate::Logger;

pub(super) enum Source {
    Local {
        fast_forward: Option<(String, String)>,
    },
    Origin,
    Head,
}

impl Source {
    pub fn resolve(
        root: &Path,
        branch: &str,
        offline: bool,
        allow_stale: bool,
        log: &Logger,
    ) -> Result<Self> {
        let local = commit(root, &local_ref(branch))?;
        let remote = match origin_head(root, branch) {
            Ok(remote) => remote,
            Err(error) => {
                crate::check_interrupted()?;
                if local.is_some() {
                    log.warn(format!("Failed to query origin for '{branch}': {error}. Using existing local branch."));
                    return Ok(Self::Local { fast_forward: None });
                }
                log.warn(format!(
                    "Failed to reach origin to check whether '{branch}' exists: {error}."
                ));
                ensure!(
                    offline,
                    "Could not reach origin to check whether '{branch}' exists, and the branch does not exist locally.\nRefusing to create a new branch from HEAD in this ambiguous state.\nRe-run with --offline to force creating a new local '{branch}' from the current HEAD."
                );
                check_unborn(root)?;
                return Ok(Self::Head);
            }
        };
        if remote.is_none() {
            if local.is_some() {
                return Ok(Self::Local { fast_forward: None });
            }
            check_unborn(root)?;
            if !allow_stale {
                check_start(root, branch, log)?;
            }
            return Ok(Self::Head);
        }
        if log.dry_run {
            log.step(format!("Would fetch origin/{branch}"));
            return Ok(if local.is_some() {
                log.detail(format!("Dry run: local '{branch}' may be fast-forwarded after fetch if it is behind origin/{branch}."));
                log.detail("Dry run does not check local/remote divergence because it skips fetch; a real run may stop with a divergence error.");
                Self::Local { fast_forward: None }
            } else {
                Self::Origin
            });
        }
        if let Err(error) = fetch(root, branch, log) {
            crate::check_interrupted()?;
            if local.is_some() {
                log.warn(format!("Failed to fetch origin/{branch}: {error}. Using existing local branch (origin status unknown)."));
                return Ok(Self::Local { fast_forward: None });
            }
            bail!(
                "Failed to fetch origin/{branch}: {error}. Cannot proceed without a local branch.\nCheck your network/credentials and retry."
            );
        }
        let Some(_) = local else {
            return Ok(Self::Origin);
        };
        let local = commit(root, &local_ref(branch))?
            .context("The local branch disappeared during fetch")?;
        let remote = commit(root, &origin_ref(branch))?
            .context("The fetched remote-tracking ref is missing")?;
        if local == remote {
            return Ok(Self::Local { fast_forward: None });
        }
        let (ahead, behind) = match counts(root, &local, &remote) {
            Ok(counts) => counts,
            Err(error) => {
                log.warn(format!("Failed to compare local '{branch}' with origin/{branch}: {error}. Using existing local branch as-is."));
                return Ok(Self::Local { fast_forward: None });
            }
        };
        let fast_forward = match (ahead, behind) {
            (0, 0) => {
                log.warn(format!("Local branch '{branch}' differs from origin/{branch}, but Git reports no ahead/behind differences. Using existing local branch."));
                None
            }
            (0, _) => Some((local, remote)),
            (_, 0) => {
                log.warn(format!("Local branch '{branch}' is ahead of origin/{branch} (ahead by {ahead}); using existing local branch as-is."));
                None
            }
            _ => bail!("{}", diverged(branch, ahead, behind)),
        };
        Ok(Self::Local { fast_forward })
    }
}

fn counts(root: &Path, local: &str, remote: &str) -> Result<(u64, u64)> {
    let output = run(
        root,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{local}...{remote}"),
        ],
    )?;
    let (ahead, behind) = output
        .split_once('\t')
        .context("Invalid git rev-list counts")?;
    Ok((ahead.parse()?, behind.parse()?))
}

fn check_unborn(root: &Path) -> Result<()> {
    if commit(root, "HEAD")?.is_some() {
        return Ok(());
    }
    let version = run(root, &["--version"])?;
    let mut parts = version
        .strip_prefix("git version ")
        .context("Unknown git version")?
        .split('.');
    let major = parts
        .next()
        .context("Missing git major version")?
        .parse::<u32>()?;
    let minor = parts
        .next()
        .context("Missing git minor version")?
        .parse::<u32>()?;
    ensure!(
        (major, minor) >= (2, 42),
        "Creating a worktree in a repository with no commits needs git 2.42 or newer (found {major}.{minor})."
    );
    Ok(())
}

fn check_start(root: &Path, new_branch: &str, log: &Logger) -> Result<()> {
    let Some(head_ref) = optional(root, &["symbolic-ref", "--quiet", "HEAD"])? else {
        log.detail("HEAD is detached; not checking whether it is behind origin.");
        return Ok(());
    };
    let branch = head_ref
        .strip_prefix("refs/heads/")
        .context("HEAD does not point to a local branch")?;
    let Some(remote) = origin_head(root, branch)
        .with_context(|| format!("Failed to check whether '{branch}' is behind origin/{branch}"))?
    else {
        return Ok(());
    };
    let local = commit(root, "HEAD")?;
    if local.as_deref() == Some(&remote) {
        return Ok(());
    }
    if local.is_some() && commit(root, &remote)?.is_none() {
        ensure!(
            !log.dry_run,
            "Cannot compare '{branch}' with origin/{branch} without fetching its commit. A dry run does not fetch.\nUpdate '{branch}' from origin/{branch}, then retry. To create '{new_branch}' from the current HEAD anyway, pass --allow-stale."
        );
        fetch(root, branch, log)?;
    }
    let (state, remedy) = match local {
        Some(local) => {
            let (ahead, behind) = counts(root, &local, &remote)?;
            if behind == 0 {
                return Ok(());
            }
            let behind = commits(behind);
            if ahead == 0 {
                (
                    format!("Local '{branch}' is {behind} behind origin/{branch}."),
                    format!(
                        "Update '{branch}' first (for example with 'git pull --ff-only'), then retry."
                    ),
                )
            } else {
                (
                    format!(
                        "Local '{branch}' is {behind} behind origin/{branch} and has {} that origin/{branch} lacks.",
                        commits(ahead)
                    ),
                    format!(
                        "Rebase or merge '{branch}' onto origin/{branch} first (for example with 'git pull --rebase'), then retry."
                    ),
                )
            }
        }
        None => (
            format!("Local '{branch}' is behind origin/{branch}."),
            format!("Update '{branch}' from origin/{branch} first, then retry."),
        ),
    };
    bail!(
        "{state}\nRefusing to create '{new_branch}' from an outdated HEAD.\n{remedy}\nTo create the branch from the current HEAD anyway, pass --allow-stale."
    )
}

fn commits(n: u64) -> String {
    format!("{n} commit{}", if n == 1 { "" } else { "s" })
}

fn diverged(branch: &str, ahead: u64, behind: u64) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\"'\"'"));
    let arg = if normalize(branch) == branch {
        branch.to_owned()
    } else {
        local_ref(branch)
    };
    format!(
        "Local branch '{branch}' and origin/{branch} have diverged (ahead by {ahead} and behind by {behind}).\n\
        This can mean either a stale local branch-name collision or legitimate local commits plus new remote commits.\n\
        Refusing to reuse the local branch automatically.\n\
        Note: commands below use POSIX shell quoting. On Windows cmd.exe/PowerShell, adapt quoting for your shell.\n\
        If you want to keep local commits, use your local branch directly:\n  git worktree add -- <path> {}\n  \
        # or merge/rebase '{branch}' with origin/{branch}, then retry.\n\
        To work on the remote branch, run:\n  git fetch origin --prune\n  \
        # if '<branch>-old' already exists, pick a different archive name.\n  git branch -m -- {} {}\n  \
        # or delete the stale local branch instead:\n  # git branch -D -- {}\n  worktree-add -- {}",
        quote(branch),
        quote(branch),
        quote(&format!("{branch}-old")),
        quote(branch),
        quote(&arg)
    )
}
