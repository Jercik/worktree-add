use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use same_file::Handle;

use super::{
    WorktreePlan, Worktrees,
    registration::{CheckoutLocation, Registration, RemovalRegistration},
};
use crate::check_interrupted;
use crate::failure::with_cleanup;

use super::identity::{PinnedEntry, contains_path};
use anyhow::bail;
impl Worktrees {
    fn replaceable_registration(&self, path: &Path) -> Result<Option<RemovalRegistration>> {
        self.check_primary(path)?;
        self.removable_registration(path)
    }

    fn check_primary(&self, path: &Path) -> Result<()> {
        if self.primary().is_none()
            && crate::files::optional_symlink_metadata_with_context(path)?.is_some()
        {
            bail!(
                "Cannot verify the main worktree; refusing replacement. Changing checkouts can change the destination. Run from the main worktree with --dry-run and check the new path before approving replacement."
            );
        }
        Ok(())
    }

    pub(super) fn verify_rollback_registration(
        &self,
        path: &Path,
        expected: &Registration,
    ) -> Result<()> {
        self.removable_registration(path)?
            .context("Registration disappeared; refusing rollback")?
            .require_rollback(expected)
    }

    fn removable_registration(&self, path: &Path) -> Result<Option<RemovalRegistration>> {
        let current = self.isolated_registration(path)?;
        if let Some(entry) = &current {
            entry.require_checkout(CheckoutLocation::at(path))?;
        }
        Ok(current)
    }

    fn isolated_registration(&self, path: &Path) -> Result<Option<RemovalRegistration>> {
        if let Some(primary) = self.primary() {
            ensure!(
                !contains_path(path, primary)?,
                "Refusing to replace the main worktree"
            );
        }
        ensure!(
            !contains_path(path, self.common())?,
            "Destination contains the shared Git directory '{}'",
            self.common().display()
        );
        self.ensure_isolated(path, &[path])?;
        let registration = self.checked_registration(CheckoutLocation::at(path))?;
        self.check_nested_worktrees(path, registration.as_ref())?;
        if let Some(registration) = &registration {
            registration.ensure_unlocked(path)?;
            for tree in self.paths() {
                ensure!(
                    !contains_path(registration.path(), tree)?,
                    "Git registration contains a registered worktree '{}'",
                    tree.display()
                );
            }
        }
        Ok(registration)
    }

    fn ensure_isolated(&self, original: &Path, paths: &[&Path]) -> Result<()> {
        for entry in self.paths() {
            if entry == original {
                continue;
            }
            for path in paths {
                ensure!(
                    !contains_path(path, entry)?,
                    "Destination contains a registered worktree '{}'",
                    entry.display()
                );
            }
        }
        Ok(())
    }

    fn verify_staged(
        &self,
        location: CheckoutLocation<'_>,
        expected: Option<&RemovalRegistration>,
    ) -> Result<()> {
        let CheckoutLocation {
            original,
            current: staged,
        } = location;
        self.ensure_isolated(original, &[original, staged])?;
        let current = self.checked_registration(location)?;
        self.check_nested_worktrees(staged, current.as_ref())?;
        ensure!(
            current.as_ref() == expected,
            "Destination registration changed while staging it"
        );
        if let Some(registration) = current {
            registration.ensure_unlocked(original)?;
            registration.require_checkout(location)?;
        }
        Ok(())
    }

    fn checked_registration(
        &self,
        location: CheckoutLocation<'_>,
    ) -> Result<Option<RemovalRegistration>> {
        let CheckoutLocation {
            original,
            current: path,
        } = location;
        if self.contains(original) {
            let metadata = crate::files::optional_symlink_metadata(path)
                .with_context(|| {
                    format!("Cannot inspect registered worktree '{}'", path.display())
                })?
                .with_context(|| {
                    location.missing(format!(
                        "Worktree directory '{}' is missing",
                        path.display()
                    ))
                })?;
            ensure!(
                metadata.is_dir() && dunce::canonicalize(path)? == path,
                "Cannot verify registered worktree path '{}'",
                path.display()
            );
            let registration = RemovalRegistration::find_unique_backlink(self.common(), original)?;
            return Ok(Some(registration));
        }
        super::registration::check_unlisted_destination(location, self.common())?;
        Ok(None)
    }
}
pub(super) struct OwnedDirectory<'a> {
    path: &'a Path,
    identity: Handle,
}

impl<'a> OwnedDirectory<'a> {
    pub fn create(path: &'a Path) -> Result<Self> {
        fs::create_dir(path)
            .with_context(|| format!("Cannot reserve worktree directory '{}'", path.display()))?;
        let identity = Handle::from_path(path).with_context(|| {
            format!(
                "Cannot identify reserved directory '{}'; leaving it untouched",
                path.display()
            )
        })?;
        Ok(Self { path, identity })
    }

    pub fn stage_checkout(
        &self,
        root: &Path,
        remove: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        with_staging(self.path, |staged| {
            ensure!(
                self.present_at(self.path)?,
                "Reserved directory disappeared"
            );
            super::protected_git_output(
                super::command(root)
                    .args(["worktree", "move", "--"])
                    .arg(self.path)
                    .arg(staged),
            )?;
            remove(staged)
        })
    }

    pub fn present_at(&self, path: &Path) -> Result<bool> {
        let Some(info) = crate::files::optional_symlink_metadata_with_context(path)? else {
            return Ok(false);
        };
        ensure!(
            info.is_dir() && Handle::from_path(path)? == self.identity,
            "Destination was replaced; leaving its new contents untouched"
        );
        Ok(true)
    }

    pub fn verify_empty(&self) -> Result<()> {
        ensure!(
            self.present_at(self.path)? && fs::read_dir(self.path)?.next().is_none(),
            "Reserved directory is missing or no longer empty"
        );
        Ok(())
    }

    pub fn release(self) -> Result<()> {
        self.present_at(self.path)
            .and_then(|present| {
                if present {
                    fs::remove_dir(self.path)?;
                }
                Ok(())
            })
            .with_context(|| {
                format!(
                    "Cannot release reserved directory '{}'",
                    self.path.display()
                )
            })
    }
}

pub(super) struct ExistingDestination {
    identity: PinnedEntry,
    registration: Option<RemovalRegistration>,
}

pub(super) fn inspect_destination(
    root: &Path,
    branch: &str,
) -> Result<(PathBuf, Option<ExistingDestination>)> {
    let worktrees = Worktrees::available(root, branch)?;
    let path = worktrees.destination(branch)?;
    let identity = PinnedEntry::capture(&path)?;
    let registration = worktrees.replaceable_registration(&path)?;
    ensure!(
        identity.is_some() || registration.is_none(),
        "Destination disappeared during registration lookup"
    );
    Ok((
        path,
        identity.map(|identity| ExistingDestination {
            identity,
            registration,
        }),
    ))
}

pub struct Replacement<'a> {
    plan: &'a WorktreePlan<'a>,
    existing: &'a ExistingDestination,
}

impl WorktreePlan<'_> {
    pub fn replacement(&self) -> Result<Option<Replacement<'_>>> {
        ensure!(
            PinnedEntry::capture(&self.destination)?.as_ref()
                == self.existing.as_ref().map(|existing| &existing.identity),
            "Destination changed; refusing replacement"
        );
        Ok(self.existing.as_ref().map(|existing| Replacement {
            plan: self,
            existing,
        }))
    }
}

impl Replacement<'_> {
    pub fn retire(self, trash: impl Fn(&Path) -> Result<()>) -> Result<()> {
        let plan = self.plan;
        let log = plan.log;
        ensure!(!log.dry_run, "A preview cannot retire a destination");
        let path = &plan.destination;
        plan.check_tracking_unchanged()?;
        let verify = |current: &Worktrees| -> Result<()> {
            ensure!(
                current.replaceable_registration(path)? == self.existing.registration,
                "Destination registration changed; refusing replacement"
            );
            self.verify(path)
        };
        verify(&Worktrees::read(&plan.root)?)?;
        plan.source.verify_start(&plan.root, &plan.branch)?;
        let mut moved = false;
        let result = super::guarded_refs::with_locks(
            &plan.root,
            &plan.branch,
            &plan.source,
            |locks| {
                plan.check_tracking_unchanged()?;
                locks.check_with(verify)?;
                self.move_approved(|staged| {
                    locks.check_with(|latest| {
                        let location = CheckoutLocation { original: path, current: staged };
                        latest.verify_staged(location, self.existing.registration.as_ref())?;
                        self.verify(staged)
                    })?;
                    crate::check_interrupted()?;
                    trash(staged)?;
                    moved = true;
                    log.warn(format!("Moved {path:?} to trash from {staged:?}. Recover files in a separate directory, not over the new checkout. Don’t run Git in the saved directory: its .git file can point to the new checkout’s index. Copy only the files you need, excluding .git."));
                    Ok(())
                })
            },
        );
        if moved && self.existing.registration.is_some() {
            let recovery = || {
                format!(
                    "Moved '{}' to trash. Check its Git registration before restoring or replacing the directory.",
                    path.display()
                )
            };
            return with_cleanup(result, self.retire_registration(trash), None)
                .with_context(recovery);
        }
        result
    }

    fn retire_registration(&self, trash: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let path = &self.plan.destination;
        const RETIRE_FAILURE: &str = "Could not retire worktree registration";
        let reservation = OwnedDirectory::create(path).context(RETIRE_FAILURE)?;
        let retire = || -> Result<()> {
            let worktrees = Worktrees::read(&self.plan.root)?;
            worktrees.check_primary(path)?;
            let Some(current) = worktrees.isolated_registration(path)? else {
                return Ok(());
            };
            ensure!(
                Some(&current) == self.existing.registration.as_ref(),
                "Destination registration changed after the move; keeping it"
            );
            reservation.verify_empty()?;
            trash(current.path()).with_context(|| {
                format!(
                    "Cannot move Git registration '{}' to trash",
                    current.path().display()
                )
            })
        };
        with_cleanup(
            retire().context(RETIRE_FAILURE),
            reservation.release(),
            None,
        )
    }

    fn move_approved(&self, trash: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let path = &self.plan.destination;
        with_staging(path, |staged| {
            self.verify(path)?;
            check_interrupted()?;
            fs::rename(path, staged).context("Cannot stage the existing destination for trash")?;
            let result = self.verify(staged).and_then(|()| {
                trash(staged).context("Failed to move existing destination to trash")
            });
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if let Err(error) = result {
                use rustix::fs::{CWD, RenameFlags, renameat_with};
                return Err(
                    match renameat_with(CWD, staged, CWD, path, RenameFlags::NOREPLACE) {
                        Ok(()) => error.context(format!("Restored '{}'", path.display())),
                        Err(reason) => crate::failure::combine(
                            error,
                            reason.into(),
                            format!("Could not restore '{}'", path.display()),
                        ),
                    },
                );
            }
            result
        })
    }

    fn verify(&self, path: &Path) -> Result<()> {
        ensure!(
            self.existing.identity == PinnedEntry::read(path, &fs::symlink_metadata(path)?)?,
            "Destination changed; refusing replacement"
        );
        Ok(())
    }
}

fn with_staging(path: &Path, action: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".worktree-add-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let parent = path.parent().context("Destination has no parent")?;
    let name = path.file_name().context("Destination has no file name")?;
    let staging = builder.tempdir_in(parent)?.keep();
    let staged = staging.join(name);
    with_cleanup(
        action(&staged),
        fs::remove_dir(&staging).with_context(|| {
            format!(
                "Inspect '{}' for recovery; could not remove the staging directory",
                staged.display()
            )
        }),
        None,
    )
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn failed_trash_restores_the_original_only_into_a_vacant_location() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("tree")).unwrap();
    let plan = WorktreePlan {
        log: &crate::Logger::new(false, false),
        root: dir.path().into(),
        destination: dir.path().join("tree"),
        branch: "topic".into(),
        tracking: Default::default(),
        existing: Some(ExistingDestination {
            registration: None,
            identity: PinnedEntry::capture(&dir.path().join("tree"))
                .unwrap()
                .unwrap(),
        }),
        source: super::Source::Origin {
            tip: "unused".into(),
            sources: [super::source::FetchSource::Requested(
                "refs/heads/topic".into(),
            )]
            .into(),
        },
    };
    fs::write(plan.destination.join("keep"), "valuable").unwrap();
    let replacement = plan.replacement().unwrap().unwrap();
    let failure = replacement
        .move_approved(|_| anyhow::bail!("unavailable"))
        .unwrap_err();
    assert!(format!("{failure:#}").contains("unavailable"));
    replacement.verify(&plan.destination).unwrap();
    assert_eq!(
        fs::read(plan.destination.join("keep")).unwrap(),
        b"valuable"
    );
    let failure = replacement
        .move_approved(|item| {
            fs::create_dir(item.parent().unwrap().parent().unwrap().join("tree"))?;
            anyhow::bail!("unavailable");
        })
        .unwrap_err();
    assert!(fs::read_dir(&plan.destination).unwrap().next().is_none());
    let saved = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path().join("tree"))
        .find(|path| path.exists())
        .unwrap();
    let diagnostic = format!("{failure:#}");
    assert!(diagnostic.contains("unavailable"));
    assert!(diagnostic.contains(&format!(
        "Could not restore '{}'",
        plan.destination.display()
    )));
    assert!(diagnostic.contains(&format!("Inspect '{}' for recovery", saved.display())));
    assert!(!diagnostic.contains("Staging cleanup failed"));
    replacement.verify(&saved).unwrap();
    assert_eq!(fs::read(saved.join("keep")).unwrap(), b"valuable");
}

#[cfg(test)]
fn registered_destination() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("repo");
    fs::create_dir(&root).unwrap();
    super::run(&root, &["init", "-b", "main", "--template="]).unwrap();
    super::run(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    )
    .unwrap();
    super::run(&root, &["worktree", "add", "-b", "old", "../repo-topic"]).unwrap();
    (dir, root)
}

#[test]
fn a_missing_staged_checkout_does_not_suggest_pruning() {
    let (dir, root) = registered_destination();
    let original = dunce::canonicalize(dir.path().join("repo-topic")).unwrap();
    let staged = dir.path().join("staging/repo-topic");
    let trees = Worktrees::read(&root).unwrap();
    let error = trees
        .checked_registration(CheckoutLocation {
            original: &original,
            current: &staged,
        })
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        format!(
            "Worktree directory '{}' is missing while staging destination '{}'",
            staged.display(),
            original.display()
        )
    );
}

#[test]
fn a_release_failure_does_not_blame_a_successful_registration_move() {
    let (dir, root) = registered_destination();
    let log = crate::Logger::new(false, false);
    super::run(&root, &["remote", "add", "origin", "."]).unwrap();
    let plan = WorktreePlan::prepare(&root, "topic", false, true, &log).unwrap();
    let saved = dir.path().join("saved-registration");
    let error = plan
        .replacement()
        .unwrap()
        .unwrap()
        .retire(|path| {
            if path.join(".git").is_file() {
                fs::rename(path, dir.path().join("saved-tree"))?;
            } else {
                fs::rename(path, &saved)?;
                fs::write(plan.destination.join("new-file"), "keep")?;
            }
            Ok(())
        })
        .unwrap_err();
    assert!(saved.join("gitdir").is_file());
    assert_eq!(
        fs::read(plan.destination.join("new-file")).unwrap(),
        b"keep"
    );
    let diagnostic = format!("{error:#}");
    assert!(
        diagnostic.contains("Cannot release reserved directory"),
        "{diagnostic}"
    );
    assert!(
        !diagnostic.contains("Could not retire worktree registration"),
        "{diagnostic}"
    );
}
