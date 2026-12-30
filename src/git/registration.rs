use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use same_file::Handle;

use super::discovery::lexical_path;
use super::os_string;
use submodules::{Submodules, check_modules};

mod submodules;

#[derive(PartialEq, Eq)]
pub(super) struct Registration {
    pub path: PathBuf,
    identity: Handle,
    head: std::ffi::OsString,
}

#[derive(PartialEq, Eq)]
pub(super) struct RemovalRegistration {
    entry: Registration,
    modules: Submodules,
}

fn read_path(file: &Path, prefix: &[u8]) -> Result<PathBuf> {
    read_optional_path(file, prefix)?
        .with_context(|| format!("Missing Git file '{}'", file.display()))
}

fn read_optional_path(file: &Path, prefix: &[u8]) -> Result<Option<PathBuf>> {
    let Some(info) = crate::files::optional_symlink_metadata_with_context(file)? else {
        return Ok(None);
    };
    ensure!(info.is_file(), "Not a regular file: {}", file.display());
    let bytes = fs::read(file).with_context(|| format!("Cannot read '{}'", file.display()))?;
    let bytes = bytes
        .strip_prefix(prefix)
        .with_context(|| format!("Invalid Git path in '{}'", file.display()))?;
    let mut name = bytes;
    while let Some((b'\r' | b'\n', rest)) = name.split_last() {
        name = rest;
    }
    let name = os_string(name)?;
    ensure!(
        !name.is_empty() && !bytes.contains(&0),
        "Invalid Git path in '{}'",
        file.display()
    );
    Ok(Some(name.into()))
}

fn matches_directory(path: &Path, identity: &Handle) -> std::io::Result<bool> {
    let info = fs::metadata(path)?;
    if !info.is_dir() {
        return Err(std::io::Error::from(ErrorKind::NotADirectory));
    }
    super::identity::matches_handle(path, &info, identity)
}

#[derive(Clone, Copy)]
pub(super) struct CheckoutLocation<'a> {
    pub original: &'a Path,
    pub current: &'a Path,
}

pub(super) fn checkout_recovery(after_repair: &str) -> String {
    format!(
        "If the checkout moved, use Git 2.29 or newer. From the main worktree or bare repository, run `git worktree repair <new-path>` to repair its registration. {after_repair} If the registration is abandoned, check `git worktree prune --dry-run --verbose`. Match each worktrees/<name> in the preview to its checkout by reading the gitdir file in that entry under the shared Git directory. If the preview omits this worktree, inspect its registration and lock instead of pruning. Run `git worktree prune` and retry only if the preview includes this registration and every listed registration is safe to discard."
    )
}

impl<'a> CheckoutLocation<'a> {
    pub fn at(path: &'a Path) -> Self {
        Self {
            original: path,
            current: path,
        }
    }

    fn is_staged(self) -> bool {
        self.current != self.original
    }

    pub(super) fn missing(self, description: String) -> String {
        if self.is_staged() {
            return format!(
                "{description} while staging destination '{}'",
                self.original.display()
            );
        }
        format!("{description}. {}", checkout_recovery("Then retry."))
    }
}

// After staging, the original directory no longer exists. Resolve a relative
// gitfile path's first parent without asking the filesystem to traverse that gap.
fn linked_directory(
    file: &Path,
    CheckoutLocation { original, current }: CheckoutLocation<'_>,
) -> Result<PathBuf> {
    let link = read_path(file, b"gitdir: ")?;
    if let Ok(relative) = link.strip_prefix("..") {
        return Ok(original
            .parent()
            .context("Missing checkout parent")?
            .join(relative));
    }
    Ok(current.join(link))
}

pub(super) fn check_unlisted_destination(
    location: CheckoutLocation<'_>,
    common: &Path,
) -> Result<()> {
    let file = location.current.join(".git");
    match fs::symlink_metadata(&file) {
        Ok(info) if info.is_file() => {
            let metadata = linked_directory(&file, location)?;
            match matches_directory(&metadata, &Handle::from_path(common)?) {
                Ok(true) => bail!("Refusing to replace the main worktree"),
                Ok(false) => (),
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("Cannot verify Git directory '{}'", metadata.display())
                    });
                }
            }
            for path in Registration::directories(common)? {
                ensure!(
                    !matches_directory(&metadata, &Handle::from_path(&path)?)?,
                    "Unlisted linked worktree '{}' points to '{}'. Repair the registration before replacing it.",
                    location.original.display(),
                    path.display()
                );
            }
            Ok(())
        }
        Ok(info) if info.is_dir() => Ok(()),
        Ok(_) => bail!(
            "Cannot verify worktree registration through '{}'",
            file.display()
        ),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("Cannot inspect '{}'", file.display())),
    }
}

// Git's worktree listing reads the backlink too. Only the checkout's
// gitfile can distinguish a live location from one left behind by a move.
fn located(worktrees: &super::Worktrees, registration: &Path) -> Result<bool> {
    let Some(link) = read_optional_path(&registration.join("gitdir"), b"")? else {
        return Ok(false);
    };
    let file = lexical_path(&registration.join(link));
    let Some(root) = file
        .parent()
        .filter(|root| file.ends_with(".git") && worktrees.contains(root))
    else {
        return Ok(false);
    };
    let Some(forward) = read_optional_path(&file, b"gitdir: ")? else {
        return Ok(false);
    };
    match matches_directory(&root.join(forward), &Handle::from_path(registration)?) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        result => Ok(result?),
    }
}

fn exclude_nested_gitfiles(root: &Path, registration: &Path) -> Result<()> {
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory)
            .with_context(|| format!("Cannot inspect '{}'", directory.display()))?;
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                let child = entry.path();
                let file = child.join(".git");
                ensure!(
                    crate::files::optional_symlink_metadata_with_context(&file)?
                        .is_none_or(|info| info.is_dir()),
                    "Cannot locate the worktree registered at '{}'. Repair its gitdir link before removing a directory containing '{}'.",
                    registration.display(),
                    file.display()
                );
                pending.push(child);
            }
        }
    }
    Ok(())
}

impl super::Worktrees {
    pub(super) fn check_nested_worktrees(
        &self,
        destination: &Path,
        current: Option<&RemovalRegistration>,
    ) -> Result<()> {
        if !crate::files::optional_symlink_metadata_with_context(destination)?
            .is_some_and(|info| info.is_dir())
        {
            return Ok(());
        }
        for path in Registration::directories(self.common())? {
            if current.is_some_and(|entry| entry.path() == path) || located(self, &path)? {
                continue;
            }
            exclude_nested_gitfiles(destination, &path)?;
            if let Some(entry) = current {
                exclude_nested_gitfiles(entry.path(), &path)?;
            }
            break;
        }
        Ok(())
    }
}

impl Registration {
    pub fn directories(common: &Path) -> Result<Vec<PathBuf>> {
        let entries = dunce::canonicalize(common)?.join("worktrees");
        let Some(info) = crate::files::optional_symlink_metadata_with_context(&entries)? else {
            return Ok(Vec::new());
        };
        ensure!(info.is_dir(), "Not a directory: {}", entries.display());
        let mut paths = Vec::new();
        for entry in fs::read_dir(entries)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_file() {
                continue;
            }
            ensure!(
                kind.is_dir(),
                "Unexpected entry in Git worktree registrations: {}",
                entry.path().display()
            );
            paths.push(entry.path());
        }
        paths.sort();
        Ok(paths)
    }

    fn capture(path: PathBuf) -> Result<Self> {
        let identity = Handle::from_path(&path)?;
        let head = match super::SymbolicHead::at_registration(&path)? {
            Some(head) => head.into_full_name(),
            None => super::run(
                &path,
                &["--git-dir=.", "rev-parse", "--verify", "HEAD^{commit}"],
            )?
            .into(),
        };
        ensure!(!head.is_empty(), "Missing HEAD at '{}'", path.display());
        Ok(Self {
            path,
            identity,
            head,
        })
    }

    pub fn read_checkout_link(common: &Path, destination: &Path) -> Result<Self> {
        let target = destination.join(".git");
        let link = destination.join(read_path(&target, b"gitdir: ")?);
        let path = dunce::canonicalize(&link)?;
        ensure!(
            Self::directories(common)?.contains(&path) && fs::symlink_metadata(&link)?.is_dir(),
            "Invalid worktree registration '{}'",
            link.display()
        );
        let backlink = read_path(&path.join("gitdir"), b"")?;
        ensure!(
            dunce::canonicalize(path.join(backlink))? == target,
            "Registration does not point back to '{}'",
            destination.display()
        );
        Self::capture(path)
    }
}

impl RemovalRegistration {
    pub fn path(&self) -> &Path {
        &self.entry.path
    }

    pub fn require_rollback(&self, expected: &Registration) -> Result<()> {
        ensure!(
            &self.entry == expected,
            "Registration changed; refusing rollback"
        );
        ensure!(
            self.modules.is_empty(),
            "Refusing to remove a checkout with initialized submodules. Inspect the checkout and preserve any local submodule changes."
        );
        Ok(())
    }

    pub fn find_unique_backlink(common: &Path, destination: &Path) -> Result<Self> {
        let target = destination.join(".git");
        let mut matched = None;
        for path in Registration::directories(common)? {
            let Some(backlink) = read_optional_path(&path.join("gitdir"), b"")? else {
                continue;
            };
            if lexical_path(&path.join(backlink)) == target {
                ensure!(
                    matched.is_none(),
                    "Multiple Git registrations for '{}'",
                    destination.display()
                );
                matched = Some(path);
            }
        }
        let path = matched.with_context(|| {
            format!(
                "No matching Git registration for '{}'",
                destination.display()
            )
        })?;
        let entry = Registration::capture(path)?;
        let modules = check_modules(&entry.path.join("modules"), destination)?;
        Ok(Self { entry, modules })
    }

    pub(super) fn require_checkout(&self, location: CheckoutLocation<'_>) -> Result<()> {
        let target = location.current.join(".git");
        match crate::files::optional_symlink_metadata_with_context(&target)? {
            Some(info) => {
                ensure!(
                    info.is_file(),
                    "Expected a linked worktree at '{}'",
                    location.original.display()
                );
                let name = linked_directory(&target, location)?;
                ensure!(
                    matches_directory(&name, &self.entry.identity).with_context(|| format!(
                        "Cannot open registration '{}' named by '{}'",
                        name.display(),
                        target.display()
                    ))?,
                    "Worktree '{}' points to a different registration",
                    location.original.display()
                );
            }
            None => {
                exclude_nested_gitfiles(location.current, self.path())?;
                exclude_nested_gitfiles(self.path(), self.path())?;
                bail!(location.missing(format!(
                    "Missing linked worktree file '{}'",
                    target.display()
                )));
            }
        }
        self.modules.verify(location)
    }

    pub fn ensure_unlocked(&self, destination: &Path) -> Result<()> {
        let lock = self.path().join("locked");
        ensure!(
            crate::files::optional_symlink_metadata_with_context(&lock)?.is_none(),
            "Refusing to replace locked worktree '{}'",
            destination.display()
        );
        Ok(())
    }
}

#[test]
fn relative_registration_links_must_agree_and_identify_just_one_entry() {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    let path = root.join("tree");
    let entry = root.join("common/worktrees/old");
    fs::create_dir_all(&entry).unwrap();
    fs::create_dir(&path).unwrap();
    super::run(&entry, &["init", "--bare", "--template="]).unwrap();
    fs::write(entry.join("HEAD"), "ref: refs/heads/old\n").unwrap();
    fs::write(entry.join("gitdir"), "../../../tree/.git\n").unwrap();
    fs::write(path.join(".git"), "gitdir: ../common/worktrees/old\n").unwrap();
    let common = root.join("common");
    let checked = |checkout: &Path| -> Result<PathBuf> {
        let registration = RemovalRegistration::find_unique_backlink(&common, &path)?;
        registration.require_checkout(CheckoutLocation {
            original: &path,
            current: checkout,
        })?;
        Ok(registration.entry.path)
    };
    assert_eq!(checked(&path).unwrap(), entry);
    let extra = root.join("common/worktrees/extra");
    fs::create_dir(&extra).unwrap();
    fs::write(extra.join("gitdir"), "../../../tree/.git\n").unwrap();
    assert!(
        matches!(checked(&path), Err(error) if error.to_string().contains("Multiple Git registrations"))
    );
    fs::write(extra.join("gitdir"), "../../../other/.git\n").unwrap();
    let staged = root.join("staging/tree");
    fs::create_dir(root.join("staging")).unwrap();
    fs::rename(&path, &staged).unwrap();
    assert_eq!(checked(&staged).unwrap(), entry);
    fs::write(staged.join(".git"), "gitdir: ../common/worktrees/extra\n").unwrap();
    assert!(
        matches!(checked(&staged), Err(error) if error.to_string().contains("different registration"))
    );
    fs::remove_file(staged.join(".git")).unwrap();
    assert_eq!(
        checked(&staged).unwrap_err().to_string(),
        format!(
            "Missing linked worktree file '{}' while staging destination '{}'",
            staged.join(".git").display(),
            path.display()
        )
    );
}

#[test]
fn reftable_branch_switches_change_the_registration_identity() {
    let temp = tempfile::tempdir().unwrap();
    let dir = dunce::canonicalize(temp.path()).unwrap();
    let init = super::raw(
        &dir,
        &["init", "--bare", "--template=", "--ref-format=reftable"],
    )
    .unwrap();
    if init.status.code() == Some(129) {
        return;
    }
    super::check_output(init, "init").unwrap();
    super::run(&dir, &["symbolic-ref", "HEAD", "refs/heads/old"]).unwrap();
    let old = Registration::capture(dir.clone()).unwrap();
    super::run(&dir, &["symbolic-ref", "HEAD", "refs/heads/switched"]).unwrap();
    assert!(old != Registration::capture(dir).unwrap());
}
