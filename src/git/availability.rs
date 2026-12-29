use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{Registration, local_ref, optional, protected_git_output};

pub(super) struct Namespace<'a> {
    pub branch: &'a str,
    reference: String,
    ignore_case: bool,
}

impl<'a> Namespace<'a> {
    pub fn checked(root: &Path, branch: &'a str) -> Result<Self> {
        let reference = local_ref(branch);
        let mut prefix = Some(branch);
        while let Some(name) = prefix {
            ensure!(
                name.ends_with('.')
                    || optional(root, &["symbolic-ref", "--quiet", &local_ref(name)])?.is_none(),
                "Refusing symbolic local branch '{name}'"
            );
            prefix = name.rsplit_once('/').map(|(parent, _)| parent);
        }
        let ignore_case = super::run(
            root,
            &[
                "config",
                "--type=bool",
                "--default=false",
                "--get",
                "core.ignoreCase",
            ],
        )? == "true";
        let refs = protected_git_output(super::command_without_lazy_fetch(root).args([
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
        ]))?;
        let namespace = Self {
            branch,
            reference,
            ignore_case,
        };
        let mut exact = false;
        for name in refs.split(|&byte| byte == b'\n') {
            exact |= name == namespace.reference.as_bytes();
            ensure!(
                !namespace.conflicts(name),
                "Branch '{branch}' conflicts with existing local ref '{}'",
                String::from_utf8_lossy(name)
            );
        }
        let directory = root.join(super::path_output(
            root,
            &["rev-parse", "--git-path", &namespace.reference],
        )?);
        check_loose_reference(&directory, branch, exact)?;
        Ok(namespace)
    }
    fn matches(&self, name: &[u8], expected: &[u8]) -> bool {
        if name == expected {
            return true;
        }
        if !self.ignore_case {
            return false;
        }
        match (std::str::from_utf8(name), std::str::from_utf8(expected)) {
            (Ok(left), Ok(right)) => caseless::canonical_caseless_match_str(left, right),
            _ => name.eq_ignore_ascii_case(expected),
        }
    }

    fn conflicts(&self, left: &[u8]) -> bool {
        if left == self.reference.as_bytes() {
            return false;
        }
        left.split(|&byte| byte == b'/')
            .zip(self.reference.as_bytes().split(|&byte| byte == b'/'))
            .all(|(a, b)| self.matches(a, b))
    }

    pub fn check_reservation(&self, name: &[u8], path: &Path) -> Result<()> {
        ensure!(
            !self.conflicts(name),
            "Branch '{}' conflicts with the branch name '{}' reserved by worktree '{}'",
            self.branch,
            String::from_utf8_lossy(name.strip_prefix(b"refs/heads/").unwrap_or(name)),
            path.display()
        );
        Ok(())
    }
}

// for-each-ref omits symbolic refs whose targets do not exist.
fn check_loose_reference(directory: &Path, branch: &str, exact: bool) -> Result<()> {
    match fs::symlink_metadata(directory) {
        Ok(info) if info.is_dir() => {}
        Ok(info) if exact && info.is_file() => return Ok(()),
        Ok(_) => anyhow::bail!(
            "Branch '{branch}' conflicts with a local ref at '{}'",
            directory.display()
        ),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect '{}'", directory.display()));
        }
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".") || name.as_encoded_bytes().ends_with(b".lock")
        {
            continue;
        }
        let path = entry.path();
        ensure!(
            entry.file_type()?.is_dir(),
            "Branch '{branch}' conflicts with a local ref at '{}'",
            path.display()
        );
        check_loose_reference(&path, branch, false)?;
    }
    Ok(())
}

pub(super) fn check_reservations(common: &Path, namespace: &Namespace<'_>) -> Result<()> {
    check_operations(common, namespace)?;
    for directory in Registration::directories(common)? {
        check_operations(&directory, namespace)?;
        let head = directory.join("HEAD");
        if !head.try_exists()? {
            continue;
        }
        let Some(reference) = super::SymbolicHead::at_registration(&directory)? else {
            continue;
        };
        let name = reference.0.as_encoded_bytes();
        ensure!(
            name != namespace.reference.as_bytes(),
            "Branch '{}' is already checked out according to '{}'. Check the registration and repair its gitdir link before retrying.",
            namespace.branch,
            head.display()
        );
        namespace.check_reservation(name, &directory)?;
    }
    Ok(())
}

fn check_operations(admin: &Path, namespace: &Namespace<'_>) -> Result<()> {
    let branch = namespace.branch;
    for name in [
        "rebase-merge/head-name",
        "rebase-apply/head-name",
        "rebase-merge/update-refs",
        "BISECT_START",
    ] {
        let path = admin.join(name);
        let diagnostic = || format!("Cannot check '{}'", path.display());
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            result => ensure!(
                result.with_context(diagnostic)?.is_file(),
                "Not a regular file: {}",
                path.display()
            ),
        }
        let contents = fs::read(&path).with_context(diagnostic)?;
        let bisect = name == "BISECT_START";
        let reserved = contents.split(|&b| b == b'\n').any(|line| {
            let line = line.trim_ascii_end();
            if bisect {
                namespace.matches(line, namespace.branch.as_bytes())
            } else {
                namespace.matches(line, namespace.reference.as_bytes())
            }
        });
        ensure!(
            !reserved,
            "Branch '{branch}' is reserved by an unfinished {} (see '{}'). In the affected worktree, {} Then retry.",
            if bisect { "bisect" } else { "rebase" },
            path.display(),
            if bisect {
                "run `git bisect reset` when you’re ready to end the bisect."
            } else {
                "finish or abort the rebase."
            }
        );
    }
    Ok(())
}
