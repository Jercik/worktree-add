use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::{
    check_output, command, local_ref, os_string, output_without_cancellation, path_output, raw,
};

pub(super) struct Worktrees {
    primary: PathBuf,
    entries: Vec<(PathBuf, Option<Vec<u8>>)>,
}

impl Worktrees {
    pub fn read(root: &Path) -> Result<Self> {
        let common =
            lexical_path(&root.join(path_output(root, &["rev-parse", "--git-common-dir"])?));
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
        let list = raw(root, &["worktree", "list", "--porcelain", "-z"])?;
        // Git before 2.36 supports porcelain but not its NUL-delimited form.
        let (output, delimiter) = if list.status.code() == Some(129) {
            (
                output_without_cancellation(command(root).args([
                    "worktree",
                    "list",
                    "--porcelain",
                ]))?,
                b'\n',
            )
        } else {
            (check_output(list, "worktree list")?, 0)
        };
        let mut entries: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
        for field in output.split(|&b| b == delimiter) {
            if let Some(path) = field.strip_prefix(b"worktree ") {
                entries.push((PathBuf::from(os_string(path)?), None));
            } else if let Some(branch) = field.strip_prefix(b"branch ") {
                entries
                    .last_mut()
                    .context("git listed a branch without its worktree path")?
                    .1 = Some(branch.to_vec());
            }
        }
        let (first, _) = entries
            .first_mut()
            .context("git did not list the main worktree")?;
        let primary = if !configured.as_os_str().is_empty() {
            lexical_path(&common.join(configured))
        } else if *first == common {
            root.to_owned()
        } else {
            first.clone()
        };
        if *first == common {
            *first = primary.clone();
        }
        Ok(Self { primary, entries })
    }

    pub fn checked_out(&self, branch: &str) -> Option<&Path> {
        let branch = local_ref(branch);
        self.entries
            .iter()
            .find(|(_, b)| b.as_deref() == Some(branch.as_bytes()))
            .map(|(p, _)| p.as_path())
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.entries.iter().any(|(p, _)| p == path)
    }

    pub fn ensure_available(&self, branch: &str) -> Result<()> {
        if let Some(path) = self.checked_out(branch) {
            bail!(
                "Branch '{branch}' is already checked out in: {}\nYou cannot add another worktree for the same branch.\nOpen that worktree instead or remove it before retrying.\nIf that path no longer exists, run `git worktree prune` and retry.",
                path.display()
            );
        }
        Ok(())
    }

    pub fn destination(&self, root: &Path, branch: &str) -> Result<PathBuf> {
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
                .file_name()
                .context("The main worktree has no directory name")?,
        );
        name.push("-");
        name.push(safe_segment(branch));
        let destination = top
            .parent()
            .context("Cannot create a sibling of the filesystem root")?
            .join(name);
        let mut holds_source = root.starts_with(&destination);
        match fs::symlink_metadata(&destination) {
            Ok(info) if info.is_dir() => {
                let destination_handle = same_file::Handle::from_path(&destination)?;
                for ancestor in root.ancestors() {
                    if same_file::Handle::from_path(ancestor)? == destination_handle {
                        holds_source = true;
                        break;
                    }
                }
            }
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => (),
        }
        ensure!(
            !holds_source,
            "Destination '{}' holds the checkout you are running from.\nRefusing to replace it for branch '{branch}', which would discard that checkout.\nUse a branch name that maps to a different directory, or move this checkout first.",
            destination.display()
        );
        Ok(destination)
    }
}

fn lexical_path(path: &Path) -> PathBuf {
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
    for c in branch.trim().chars() {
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
