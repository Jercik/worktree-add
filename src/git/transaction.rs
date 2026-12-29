use super::replacement::OwnedDirectory;
use anyhow::{Context, Result, ensure};
use std::path::Path;

use super::config::TrackingChange;
use super::{
    Registration, WorktreePlan, Worktrees, command, interruptible_output, local_ref,
    protected_git_output, ref_commit, source::Checkout,
};
use crate::check_interrupted;
#[cfg(target_os = "macos")]
use crate::files::tracked;

struct CreatedBranch<'a> {
    start: &'a str,
    tracking: Option<TrackingChange<'a>>,
}

use crate::Step;

fn run_steps<'s>(
    steps: impl Iterator<Item = Step<'s>>,
    verify: impl Fn() -> Result<()>,
) -> Result<()> {
    for step in steps {
        check_interrupted()?;
        step()?;
        verify()?;
    }
    check_interrupted()
}

struct CheckoutTransaction<'a> {
    plan: &'a WorktreePlan<'a>,
    directory: OwnedDirectory<'a>,
    created_branch: Option<CreatedBranch<'a>>,
    registration: Option<Registration>,
}

impl WorktreePlan<'_> {
    pub fn create<'s>(&self, steps: impl Iterator<Item = Step<'s>>) -> Result<()> {
        let log = self.log;
        let branch = &self.branch;
        let root = &self.root;
        let dest = &self.destination;
        check_interrupted()?;
        if log.dry_run {
            let source = self.source.checkout_description(branch);
            log.preview(format!("Checkout: {source}. Destination: {dest:?}"))?;
            return run_steps(steps, || Ok(()));
        }
        let worktrees = Worktrees::available(root, branch)?;
        ensure!(
            !worktrees.contains(dest),
            "Destination '{}' is already registered as a Git worktree",
            dest.display()
        );
        let mut transaction = CheckoutTransaction {
            plan: self,
            directory: OwnedDirectory::create(dest)?,
            created_branch: None,
            registration: None,
        };
        let result = transaction.run(steps);
        if result.is_err() {
            transaction.roll_back();
        }
        result
    }
}

impl CheckoutTransaction<'_> {
    fn run<'s>(&mut self, steps: impl Iterator<Item = Step<'s>>) -> Result<()> {
        self.prepare_branch()?;
        check_interrupted()?;
        self.directory.verify_empty()?;
        self.add_worktree()?;
        let verify = || {
            self.verify_checkout(&self.plan.destination)?;
            if let Some(tracking) = self
                .created_branch
                .as_ref()
                .and_then(|branch| branch.tracking.as_ref())
            {
                tracking.verify()?;
            }
            Ok(())
        };
        verify()?;
        run_steps(steps, verify)
    }

    fn roll_back(mut self) {
        let plan = self.plan;
        let log = plan.log;
        let dest = &plan.destination;
        let branch = &plan.branch;
        log.warn(format!(
            "Cleaning up worktree at {dest:?} {}.",
            if crate::interrupted() {
                "after interruption"
            } else {
                "due to failure"
            }
        ));
        let branch_created = self.created_branch.take();
        if let Err(error) = self.remove_reserved() {
            log.warn(format!(
                "Failed to clean up worktree for destination {dest:?}: {error:#}. Inspect the reported paths and `git worktree list`. Another checkout may now occupy the destination. Remove only a checkout you can identify as this run’s, after saving work in it and its submodules."
            ));
        }
        if let Some(created) = branch_created
            && let Err(error) = created.delete_if_unchanged(plan)
        {
            log.warn(format!("Failed to clean up branch '{branch}': {error:#}"));
        }
    }

    fn add_worktree(&mut self) -> Result<()> {
        let log = self.plan.log;
        let root = &self.plan.root;
        let dest = &self.plan.destination;
        let branch = self.plan.branch.as_str();
        let mut add = command(root);
        add.args(["worktree", "add"]);
        let requires_commit = self.plan.source.requires_commit();
        #[cfg(target_os = "macos")]
        let seeding = if requires_commit {
            tracked::prepare(&mut add, root)
        } else {
            None
        };
        if requires_commit {
            add.arg("--").arg(dest).arg(branch);
        } else {
            add.args(["--orphan", "-b", branch, "--"]).arg(dest);
        }
        log.step(format!("git {}", super::arguments(&add)));
        interruptible_output(&mut add)?;

        let (_, new_registration) = self.checkout_registration(dest)?;
        self.registration = Some(new_registration);
        check_interrupted()?;
        #[cfg(target_os = "macos")]
        if let Some(seeding) = seeding {
            seeding.populate(dest, log, || self.verify_checkout(dest).map(drop))?;
        }
        Ok(())
    }

    fn prepare_branch(&mut self) -> Result<()> {
        let plan = self.plan;
        let log = plan.log;
        let root = &plan.root;
        let branch = &plan.branch;
        let reference = local_ref(branch);
        plan.source.verify_start(root, branch)?;
        let start = match plan.source.checkout() {
            Checkout::Local {
                tip: from,
                fast_forward,
            } => {
                if let Some(to) = fast_forward {
                    log.detail(format!("Fast-forwarding '{branch}' from {from} to {to}."));
                    log.step(format!(
                        "Fast-forwarding local '{branch}' to origin/{branch} …"
                    ));
                    super::guarded_refs::Change::FastForward { from, to }
                        .apply(root, branch)
                        .with_context(|| format!("Failed to fast-forward '{branch}' to origin/{branch}. If '{branch}' changed while worktree-add was running, re-run it."))?;
                }
                ensure!(
                    ref_commit(root, &reference)?.as_deref() == Some(fast_forward.unwrap_or(from)),
                    "The existing local branch changed before checkout"
                );
                return Ok(());
            }
            Checkout::FromCommit(start) => start,
            Checkout::Orphan => return Ok(()),
        };
        plan.check_tracking_unchanged()?;
        let args = ["branch", "--no-track", "--", branch, start];
        log.step(format!("git {}", args.join(" ")));
        plan.source.verify_start(root, branch)?;
        let creation =
            crate::process::run_diagnostic(command(root).args(args)).and_then(|status| {
                ensure!(status.success(), "git branch failed ({status})");
                Ok(())
            });
        if let Err(error) = creation {
            if !matches!(ref_commit(root, &reference), Ok(None)) {
                log.warn(format!("Could not confirm creation of branch '{branch}'. Leaving it untouched. Inspect `git branch --list` before retrying."));
            }
            return Err(error);
        }
        let created = self.created_branch.insert(CreatedBranch {
            start,
            tracking: None,
        });
        plan.publish_tracking(start, &mut created.tracking)?;
        ensure!(
            ref_commit(root, &reference)?.as_deref() == Some(start),
            "Branch '{branch}' no longer matches the planned start point; refusing checkout"
        );
        Ok(())
    }

    fn checkout_registration(&self, dest: &Path) -> Result<(Worktrees, Registration)> {
        let worktrees = Worktrees::read(&self.plan.root)?;
        ensure!(
            self.directory.present_at(dest)?,
            "Reserved directory disappeared"
        );
        ensure!(
            worktrees.checked_out(&self.plan.branch) == Some(dest),
            "Expected branch '{}' at '{}'; leaving the checkout untouched",
            self.plan.branch,
            dest.display()
        );
        if self.plan.source.requires_commit() {
            ensure!(
                ref_commit(&self.plan.root, &local_ref(&self.plan.branch))?.is_some(),
                "Branch '{}' no longer points to a commit; leaving the checkout at '{}' untouched",
                self.plan.branch,
                dest.display()
            );
        }
        let registration = Registration::read_checkout_link(worktrees.common(), dest)?;
        Ok((worktrees, registration))
    }

    fn verify_checkout(&self, dest: &Path) -> Result<Worktrees> {
        let (worktrees, current) = self.checkout_registration(dest)?;
        ensure!(
            self.registration.as_ref() == Some(&current),
            "Checkout registration changed; leaving it untouched"
        );
        Ok(worktrees)
    }

    fn remove_reserved(self) -> Result<()> {
        let dest = &self.plan.destination;
        if let Some(registration) = &self.registration {
            let verify = |candidate: &Path| -> Result<()> {
                let worktrees = self.verify_checkout(candidate)?;
                worktrees
                    .removable_registration(candidate)?
                    .context("Registration disappeared; refusing rollback")?
                    .require_rollback(registration)?;
                ensure!(
                    self.directory.present_at(candidate)?,
                    "Reserved directory disappeared"
                );
                Ok(())
            };
            verify(dest)?;
            self.directory.stage_checkout(&self.plan.root, |staged| {
                verify(staged)?;
                protected_git_output(
                    command(&self.plan.root)
                        .args(["worktree", "remove", "--force", "--"])
                        .arg(staged),
                )?;
                Ok(())
            })?;
        } else {
            ensure!(
                !Worktrees::read(&self.plan.root)?.contains(dest),
                "Cannot confirm this run created the checkout; inspect `git worktree list` and the destination before retrying"
            );
            self.directory.release()?;
        }
        Ok(())
    }
}
impl CreatedBranch<'_> {
    fn delete_if_unchanged(&self, plan: &WorktreePlan) -> Result<()> {
        let log = plan.log;
        let branch = &plan.branch;
        let reference = local_ref(branch);
        let Some(current) = ref_commit(&plan.root, &reference)? else {
            return Ok(());
        };
        if current != self.start {
            log.warn(format!(
                "Keeping branch '{branch}' because its tip differs from its starting commit."
            ));
        } else {
            super::guarded_refs::Change::Delete { start: self.start }.apply(&plan.root, branch)?;
            log.warn(format!(
                "Deleted branch '{branch}', which this run created."
            ));
            if let Some(tracking) = &self.tracking {
                tracking.restore()?;
            }
        }
        Ok(())
    }
}
