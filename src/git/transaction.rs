use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;

use anyhow::{Context, Result, bail, ensure};
use same_file::Handle;

use super::config::BranchConfig;
use super::{
    Source, WorktreePlan, Worktrees, command, commit, interruptible_output, local_ref, origin_ref,
    output_without_cancellation, run,
};
#[cfg(target_os = "macos")]
use crate::files::tracked;
use crate::{Logger, check_interrupted};

struct CreatedBranch {
    start: String,
    before: BranchConfig,
    after: Option<BranchConfig>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Checkout {
    Existing,
    Unborn,
}

impl WorktreePlan {
    pub fn create(&self, log: &Logger, after_checkout: impl FnOnce() -> Result<()>) -> Result<()> {
        let branch = &self.branch;
        let root = &self.root;
        let dest = &self.destination;
        check_interrupted()?;
        if log.dry_run {
            let destination = dest.display();
            let equivalent = match self.source {
                Source::Local { .. } => format!("git worktree add -- {destination} {branch}"),
                Source::Origin => {
                    format!("git worktree add --track -b {branch} -- {destination} origin/{branch}")
                }
                Source::Head => format!("git worktree add -b {branch} -- {destination}"),
            };
            log.preview(format!("Equivalent checkout: {equivalent}"))?;
            return after_checkout();
        }
        let worktrees = Worktrees::read(root)?;
        worktrees.ensure_available(branch)?;
        ensure!(
            !worktrees.contains(dest),
            "Destination '{}' is already registered as a Git worktree",
            dest.display()
        );
        fs::create_dir(dest)
            .with_context(|| format!("Cannot reserve worktree directory '{}'", dest.display()))?;

        let reserved = Handle::from_path(dest)
            .with_context(|| format!("Cannot identify reserved directory '{}'", dest.display()))?;
        let mut created_branch = None;
        let mut checkout_attempted = false;
        let result = (|| {
            let checkout = self.prepare_branch(&mut created_branch, log)?;
            check_interrupted()?;
            checkout_attempted = true;
            self.add_worktree(checkout, log)?;
            check_interrupted()?;
            after_checkout()?;
            check_interrupted()
        })();
        if result.is_err() {
            log.warn(format!(
                "Cleaning up worktree at {dest:?} {}.",
                if crate::interrupted() {
                    "after interruption"
                } else {
                    "due to failure"
                }
            ));
            if let Err(error) = self.remove_reserved(&reserved, checkout_attempted) {
                log.warn(format!(
                    "Failed to clean up worktree at {dest:?}: {error:#}"
                ));
            }
            if let Some(created) = created_branch
                && let Err(error) = self.delete_created_branch(&created, log)
            {
                log.warn(format!("Failed to clean up branch '{branch}': {error:#}"));
            }
        }
        result
    }

    fn add_worktree(&self, checkout: Checkout, log: &Logger) -> Result<()> {
        let root = &self.root;
        let dest = &self.destination;
        let branch = self.branch.as_str();
        let mut add = command(root);
        add.args(["worktree", "add"]);
        #[cfg(target_os = "macos")]
        let seed = checkout == Checkout::Existing && tracked::can_seed_checkout(root);
        #[cfg(target_os = "macos")]
        if seed {
            add.arg("--no-checkout");
        }
        if checkout == Checkout::Unborn {
            add.args(["-b", branch]);
        }
        add.arg("--").arg(dest);
        if checkout == Checkout::Existing {
            add.arg(branch);
        }
        log.step(format!("git {}", super::arguments(&add)));
        interruptible_output(&mut add)?;

        #[cfg(target_os = "macos")]
        if seed {
            crate::check_interrupted()?;
            let count = tracked::seed(root, dest, log)?;
            crate::check_interrupted()?;
            // --merge leaves a shared file alone if it was edited after publication.
            let mode = if count == 0 { "--hard" } else { "--merge" };
            interruptible_output(command(dest).args([
                "reset",
                mode,
                "--no-recurse-submodules",
                "HEAD",
            ]))?;
            log.detail(format!("Tracked files sharing disk space: {count}."));
        }
        Ok(())
    }

    fn prepare_branch(
        &self,
        created: &mut Option<CreatedBranch>,
        log: &Logger,
    ) -> Result<Checkout> {
        let root = &self.root;
        let branch = &self.branch;
        let reference = local_ref(branch);
        let upstream = match &self.source {
            Source::Local { fast_forward } => {
                if let Some((from, to)) = fast_forward {
                    log.detail(format!("Fast-forwarding '{branch}' from {from} to {to}."));
                    log.step(format!(
                        "Fast-forwarding local '{branch}' to origin/{branch} …"
                    ));
                    interruptible_output(command(root).args([
                        "update-ref", "-m", "worktree-add: fast-forward", &reference, to, from,
                    ])).with_context(|| format!("Failed to fast-forward '{branch}' to origin/{branch}. If '{branch}' changed while worktree-add was running, re-run it."))?;
                }
                ensure!(
                    commit(root, &reference)?.is_some(),
                    "The existing local branch disappeared before checkout"
                );
                return Ok(Checkout::Existing);
            }
            Source::Origin => origin_ref(branch),
            Source::Head => String::from("HEAD"),
        };
        let Some(start) = commit(root, &upstream)? else {
            ensure!(
                matches!(self.source, Source::Head),
                "Fetched branch '{upstream}' no longer exists"
            );
            return Ok(Checkout::Unborn);
        };
        let expected = BranchConfig::expected_tracking(root, branch, &self.source)?;
        let before = BranchConfig::read(root, branch)?;
        let branch_command = |args: &[&str]| {
            log.step(format!("git {}", args.join(" ")));
            output_without_cancellation(command(root).args(args)).map(|_| ())
        };
        if matches!(self.source, Source::Origin) {
            // Separate ref creation from upstream configuration, which can fail after Git writes the ref.
            branch_command(&["branch", "--no-track", "--", branch, &start])?;
        } else {
            branch_command(&["branch", "--", branch, &upstream])?;
        }
        let created = created.insert(CreatedBranch {
            start,
            before,
            after: None,
        });
        let tracking = if matches!(self.source, Source::Origin) {
            branch_command(&[
                "branch",
                &format!("--set-upstream-to={upstream}"),
                "--",
                branch,
            ])
        } else {
            Ok(())
        };
        created.after = Some(expected.confirmed(root, branch)?);
        tracking?;
        Ok(Checkout::Existing)
    }

    fn remove_reserved(&self, reserved: &Handle, checkout_attempted: bool) -> Result<()> {
        let dest = &self.destination;
        match fs::symlink_metadata(dest) {
            Ok(info) => ensure!(
                info.is_dir() && &Handle::from_path(dest)? == reserved,
                "Destination was replaced; leaving its new contents untouched"
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        if checkout_attempted && Worktrees::read(&self.root)?.contains(dest) {
            output_without_cancellation(command(&self.root).args([
                OsStr::new("worktree"),
                "remove".as_ref(),
                "--force".as_ref(),
                "--".as_ref(),
                dest.as_os_str(),
            ]))?;
        } else if let Err(error) = fs::remove_dir(dest)
            && error.kind() != ErrorKind::NotFound
        {
            bail!(
                "Cannot remove reserved directory '{}': {error}",
                dest.display()
            );
        }
        Ok(())
    }

    fn delete_created_branch(&self, created: &CreatedBranch, log: &Logger) -> Result<()> {
        let branch = &self.branch;
        let reference = local_ref(branch);
        let Some(current) = commit(&self.root, &reference)? else {
            return Ok(());
        };
        if let Some(path) = Worktrees::read(&self.root)?.checked_out(branch) {
            log.warn(format!(
                "Keeping branch '{branch}' because it is checked out at {path:?}."
            ));
        } else if current != created.start {
            log.warn(format!("Keeping branch '{branch}' because it no longer points at the commit this run created it at."));
        } else {
            run(
                &self.root,
                &["update-ref", "--no-deref", "-d", &reference, &created.start],
            )?;
            log.warn(format!(
                "Deleted branch '{branch}', which this run created."
            ));
            let after = created.after.as_ref().context(
                "Could not verify branch configuration after creation; leaving it untouched",
            )?;
            let before = &created.before;
            if let Err(error) = before.restore(&self.root, branch, after) {
                bail!(
                    "Failed to restore the config of branch '{branch}': {error:#}. Its tracking values before this run: {before:?}"
                );
            }
        }
        Ok(())
    }
}
