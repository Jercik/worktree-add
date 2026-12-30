use super::identity::contains_path;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::{check_output, local_ref, os_string, path_output, protected_git_output, raw};

struct Worktree {
    path: PathBuf,
    branch: Option<Vec<u8>>,
}

pub(super) struct Worktrees {
    root: PathBuf,
    common: PathBuf,
    primary: Option<PathBuf>,
    entries: Vec<Worktree>,
}

impl Worktrees {
    pub fn read(root: &Path) -> Result<Self> {
        let common =
            dunce::canonicalize(root.join(path_output(root, &["rev-parse", "--git-common-dir"])?))
                .context("Cannot locate the shared Git directory")?;
        let config_path = common.join("config");
        let configured = path_output(
            root,
            &[
                OsStr::new("config"),
                "--file".as_ref(),
                config_path.as_os_str(),
                "--default".as_ref(),
                "".as_ref(),
                "--get".as_ref(),
                "core.worktree".as_ref(),
            ],
        )?;
        let current =
            dunce::canonicalize(root.join(path_output(root, &["rev-parse", "--git-dir"])?))
                .context("Cannot locate the current Git directory")?;
        let list = raw(root, &["worktree", "list", "--porcelain", "-z"])?;
        // Git before 2.36 supports porcelain but not its NUL-delimited form.
        let (output, delimiter) = if list.status.code() == Some(129) {
            for path in [root, &common, Path::new(&configured)] {
                ensure!(
                    !path.as_os_str().as_encoded_bytes().contains(&b'\n'),
                    "This Git cannot list a worktree path containing a newline. Use Git 2.36 or newer."
                );
            }
            (
                protected_git_output(super::command_without_lazy_fetch(root).args([
                    "worktree",
                    "list",
                    "--porcelain",
                ]))?,
                b'\n',
            )
        } else {
            (check_output(list, "worktree list")?, 0)
        };
        let mut entries: Vec<Worktree> = Vec::new();
        let mut bare = false;
        for field in output.split(|&b| b == delimiter) {
            if let Some(path) = field.strip_prefix(b"worktree ") {
                entries.push(Worktree {
                    path: PathBuf::from(os_string(path)?),
                    branch: None,
                });
            } else if field == b"bare" && entries.len() == 1 {
                bare = true;
            } else if let Some(branch) = field.strip_prefix(b"branch ") {
                entries
                    .last_mut()
                    .context("git listed a branch without its worktree path")?
                    .branch = Some(branch.to_vec());
            }
        }
        let first = &mut entries
            .first_mut()
            .context("git did not list the main worktree")?
            .path;
        let primary = if !configured.as_os_str().is_empty() {
            let path = common.join(configured);
            let primary = dunce::canonicalize(&path).with_context(|| {
                format!(
                    "Cannot verify the main worktree at '{}' configured by core.worktree",
                    path.display()
                )
            })?;
            ensure!(
                primary.metadata()?.is_dir(),
                "The main worktree at '{}' is not a directory",
                primary.display()
            );
            Some(primary)
        } else if bare {
            Some(first.clone())
        } else if current == common {
            Some(root.to_owned())
        } else {
            None
        };
        if *first == common
            && let Some(primary) = &primary
        {
            *first = primary.clone();
        }
        Ok(Self {
            root: root.to_owned(),
            common,
            primary,
            entries,
        })
    }

    pub fn checked_out(&self, branch: &str) -> Option<&Path> {
        let branch = local_ref(branch);
        self.entries
            .iter()
            .find(|tree| tree.branch.as_deref() == Some(branch.as_bytes()))
            .map(|tree| tree.path.as_path())
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.entries.iter().any(|tree| tree.path == path)
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.entries.iter().map(|tree| tree.path.as_path())
    }
    fn listed_main(&self) -> Option<&Path> {
        self.entries.first().map(|tree| tree.path.as_path())
    }

    pub fn primary(&self) -> Option<&Path> {
        self.primary.as_deref()
    }

    pub fn available(root: &Path, branch: &str) -> Result<Self> {
        let namespace = super::availability::Namespace::checked(root, branch)?;
        let current = Self::read(root)?;
        current.ensure_available(&namespace)?;
        Ok(current)
    }
    pub fn common(&self) -> &Path {
        &self.common
    }
    pub fn ensure_available(&self, namespace: &super::availability::Namespace<'_>) -> Result<()> {
        let branch = namespace.branch;
        if let Some(path) = self.checked_out(branch) {
            if Some(path) == self.listed_main() {
                bail!(
                    "Branch '{branch}' is already checked out in the main worktree.\nYou cannot add another worktree for the same branch. Open the main worktree or switch to another branch there before retrying."
                );
            }
            let conflict = format!(
                "Branch '{branch}' is already checked out in: {}\nYou cannot add another worktree for the same branch.",
                path.display()
            );
            bail!(
                "{conflict}\nOpen that worktree instead, switch branches there or remove the linked worktree before retrying.\n{}",
                super::registration::checkout_recovery(
                    "Then open or remove it at its new location. Repair alone does not free the branch."
                )
            );
        }
        for tree in &self.entries {
            if let Some(name) = tree.branch.as_deref() {
                namespace.check_reservation(name, &tree.path)?;
            }
        }
        super::availability::check_reservations(&self.common, namespace)
    }

    pub fn destination(&self, branch: &str) -> Result<PathBuf> {
        let root = self.root.as_path();
        let mut top = root.to_owned();
        for depth in 0..=10 {
            let outer = path_output(&top, &["rev-parse", "--show-superproject-working-tree"])?;
            if outer.as_os_str().is_empty() {
                break;
            }
            ensure!(
                depth < 10,
                "Expected at most 10 nested superprojects while resolving the topmost superproject"
            );
            top = outer;
        }
        let mut name = OsString::from(
            self.primary
                .as_deref()
                .or_else(|| self.listed_main())
                .filter(|p| *p != self.common)
                .unwrap_or(root)
                .file_name()
                .context("The main worktree has no directory name")?,
        );
        name.push("-");
        name.push(safe_segment(branch));
        let destination = top
            .parent()
            .context("Cannot create a sibling of the filesystem root")?
            .join(name);
        ensure!(
            !contains_path(&destination, root)?,
            "Destination '{}' holds the checkout you are running from.\nRefusing to replace it for branch '{branch}', which would discard that checkout.\nUse a branch name that maps to a different directory, or move this checkout first.",
            destination.display()
        );
        Ok(destination)
    }
}

pub(super) fn lexical_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        if component == Component::ParentDir {
            result.pop();
        } else if component != Component::CurDir {
            result.push(component);
        }
    }
    result
}

fn safe_segment(branch: &str) -> String {
    let mut out = String::new();
    for c in branch.chars() {
        let c = if c.is_whitespace() || "\\/:*?\"<>|".contains(c) {
            '-'
        } else {
            c
        };
        if c != '-' || !out.ends_with('-') {
            out.push(c);
        }
    }
    out.trim_end_matches('.').into()
}
