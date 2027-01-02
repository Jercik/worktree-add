use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use same_file::Handle;

use crate::failure::with_cleanup;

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
            self.verify_present_at(self.path)?;
            super::protected_git_output(
                super::command(root)
                    .args(["worktree", "move", "--"])
                    .arg(self.path)
                    .arg(staged),
            )?;
            remove(staged)
        })
    }

    fn present_at(&self, path: &Path) -> Result<bool> {
        let Some(info) = crate::files::optional_symlink_metadata_with_context(path)? else {
            return Ok(false);
        };
        ensure!(
            info.is_dir() && Handle::from_path(path)? == self.identity,
            "Destination was replaced; leaving its new contents untouched"
        );
        Ok(true)
    }

    pub fn verify_present_at(&self, path: &Path) -> Result<()> {
        ensure!(self.present_at(path)?, "Reserved directory disappeared");
        Ok(())
    }

    pub fn verify_empty(&self) -> Result<()> {
        self.verify_present_at(self.path)?;
        ensure!(
            fs::read_dir(self.path)?.next().is_none(),
            "Reserved directory is no longer empty"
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

pub(super) fn with_staging(path: &Path, action: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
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
