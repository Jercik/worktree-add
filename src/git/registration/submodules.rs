use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use same_file::Handle;

use super::{CheckoutLocation, Registration, lexical_path, matches_directory, read_path};
use crate::git;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Submodules(Vec<ModuleLink>);

impl Submodules {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn verify(&self, location: CheckoutLocation<'_>) -> Result<()> {
        for link in &self.0 {
            link.verify(location).with_context(|| {
                format!("Cannot verify submodule checkout '{}'. Repair the checkout’s gitfile and registration before retrying. To replace the destination, the checkout must be inside it. If it must stay outside, choose a branch name that maps to a different directory.", link.file.display())
            })?;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ModuleLink {
    backlink: PathBuf,
    file: PathBuf,
    admin: PathBuf,
    identity: Handle,
}

impl ModuleLink {
    fn verify(&self, location: CheckoutLocation<'_>) -> Result<()> {
        let file = location
            .current
            .join(self.file.strip_prefix(location.original)?);
        if !location.is_staged() {
            ensure!(
                dunce::canonicalize(&self.backlink)? == file,
                "Unexpected submodule backlink"
            );
        }
        ensure!(
            dunce::canonicalize(&file)? == file,
            "Unexpected submodule gitfile path"
        );
        let target = read_path(&file, b"gitdir: ")?;
        let parent = self
            .file
            .parent()
            .context("Missing submodule checkout parent")?;
        let mut base = parent;
        let mut suffix = target.as_path();
        if location.is_staged() {
            // Staging removed the original checkout. Resolve leading parent steps
            // there, not relative to the temporary directory.
            while let Ok(rest) = suffix.strip_prefix("..") {
                base = base
                    .parent()
                    .context("Invalid relative submodule gitfile")?;
                suffix = rest;
            }
        }
        ensure!(
            matches_directory(&base.join(suffix), &self.identity)?,
            "Submodule gitfile no longer points to '{}'",
            self.admin.display()
        );
        Ok(())
    }
}

fn module_link(path: &Path, admin: &Path, destination: &Path) -> Result<ModuleLink> {
    let target = lexical_path(path);
    ensure!(
        target.starts_with(destination),
        "Submodule registration serves another checkout at '{}'",
        target.display()
    );
    ensure!(
        target.ends_with(".git"),
        "Expected a submodule gitfile at '{}'",
        target.display()
    );
    Ok(ModuleLink {
        backlink: path.to_owned(),
        file: target,
        admin: admin.to_owned(),
        identity: Handle::from_path(admin)?,
    })
}

fn module_config_args<'a>(file: &'a str, query: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "--git-dir=.",
        "--work-tree=.",
        "config",
        "--file",
        file,
        "--includes",
    ];
    args.extend_from_slice(query);
    args
}

fn check_worktree_override(dir: &Path) -> Result<()> {
    let extra = dir.join("config.worktree");
    if extra.try_exists()? {
        let configured = git::path_output(
            dir,
            &module_config_args(
                "config.worktree",
                &["--default", "", "--get", "core.worktree"],
            ),
        )
        .with_context(|| format!("Cannot inspect '{}'", extra.display()))?;
        ensure!(
            configured.as_os_str().is_empty(),
            "Cannot verify a submodule checkout overridden in '{}'",
            extra.display()
        );
    }
    Ok(())
}

fn primary_module_checkout(dir: &Path) -> Result<Option<PathBuf>> {
    let configured = git::path_output(
        dir,
        &module_config_args(
            "config",
            &["--path", "--default", "", "--get", "core.worktree"],
        ),
    )
    .with_context(|| {
        format!(
            "Cannot verify primary submodule checkout for '{}'",
            dir.display()
        )
    })?;
    check_worktree_override(dir)?;
    if !configured.as_os_str().is_empty() {
        return Ok(Some(dir.join(configured)));
    }

    let bare = git::run(
        dir,
        &module_config_args(
            "config",
            &["--type=bool", "--default=false", "--get", "core.bare"],
        ),
    )?;
    ensure!(
        bare == "true" && !dir.join("config.worktree").try_exists()?,
        "Cannot verify primary submodule checkout for '{}' without core.worktree. If the submodule was deinitialized, save any local work. In the submodule’s immediate parent checkout, run `git submodule update --init -- <path>` with the submodule’s checkout path relative to that parent, then retry. Otherwise use a branch name that maps to a different directory.",
        dir.display()
    );
    Ok(None)
}

pub(super) fn check_modules(modules: &Path, destination: &Path) -> Result<Submodules> {
    let mut links = Vec::new();
    let mut pending = vec![modules.to_owned()];
    while let Some(dir) = pending.pop() {
        let Some(info) = crate::files::optional_symlink_metadata_with_context(&dir)? else {
            continue;
        };
        ensure!(
            info.is_dir(),
            "Cannot verify submodule directory '{}'",
            dir.display()
        );
        let head = dir.join("HEAD");
        let repository = crate::files::optional_symlink_metadata_with_context(&head)?
            .is_some_and(|info| info.is_file() || info.is_symlink());
        if repository {
            if let Some(checkout) = primary_module_checkout(&dir)? {
                links.push(module_link(&checkout.join(".git"), &dir, destination)?);
            }
            pending.push(dir.join("modules"));
            for path in Registration::directories(&dir)? {
                let backlink = read_path(&path.join("gitdir"), b"")?;
                check_worktree_override(&path)?;
                links.push(module_link(&path.join(backlink), &path, destination)?);
                pending.push(path.join("modules"));
            }
        } else {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    pending.push(entry.path())
                }
            }
        }
    }
    links.sort_by(|a, b| a.admin.cmp(&b.admin));
    Ok(Submodules(links))
}

#[test]
fn module_namespaces_and_linked_checkouts_cannot_hide_external_dependencies() {
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    let destination = root.join("tree");
    fs::create_dir(&destination).unwrap();
    let modules = root.join("modules");
    let child = modules.join("HEAD/foo");
    let linked = child.join("worktrees/linked");
    let nested = linked.join("modules/grandchild");
    fs::create_dir_all(&nested).unwrap();
    let configure = |admin: &Path, name: &str| {
        fs::write(admin.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        git::run(
            admin,
            &[
                "config",
                "--file",
                "config",
                "core.worktree",
                root.join(name).to_str().unwrap(),
            ],
        )
        .unwrap();
    };
    fs::write(
        linked.join("gitdir"),
        root.join("tree/linked/.git").to_str().unwrap(),
    )
    .unwrap();
    configure(&child, "outside");
    let external = || {
        assert!(
            check_modules(&modules, &destination)
                .unwrap_err()
                .to_string()
                .contains("outside")
        )
    };
    external();
    #[cfg(unix)]
    {
        let head = child.join("HEAD");
        fs::remove_file(&head).unwrap();
        std::os::unix::fs::symlink("refs/heads/main", &head).unwrap();
        external();
        fs::create_dir_all(child.join("refs/heads")).unwrap();
        fs::write(child.join("refs/heads/main"), "a".repeat(40)).unwrap();
        external();
        fs::remove_file(&head).unwrap();
    }
    configure(&child, "tree/child");
    configure(&nested, "tree/linked/grandchild");
    fs::write(child.join("worktrees/.DS_Store"), b"metadata").unwrap();
    check_modules(&modules, &destination).unwrap();
    fs::write(child.join("config"), "[core]\nbare = false\n").unwrap();
    assert!(
        check_modules(&modules, &destination)
            .unwrap_err()
            .to_string()
            .contains("git submodule update --init")
    );
    fs::write(child.join("config"), "[core]\nbare = true\n").unwrap();
    check_modules(&modules, &destination).unwrap();
    let other = nested.join("worktrees/other");
    fs::create_dir_all(&other).unwrap();
    fs::write(
        other.join("gitdir"),
        root.join("outside/.git").to_str().unwrap(),
    )
    .unwrap();
    external();
}

#[test]
fn staged_submodule_gitfiles_must_still_name_the_approved_registration() {
    let root = tempfile::tempdir().unwrap();
    let path = dunce::canonicalize(root.path()).unwrap();
    let original = path.join("destination");
    let staged = path.join("private/staged");
    let linked = path.join("modules/child/worktrees/nested");
    fs::create_dir_all(&linked).unwrap();
    fs::create_dir_all(original.join("nested")).unwrap();
    fs::create_dir(path.join("private")).unwrap();
    let backlink = linked.join("../../../../destination/nested/.git");
    let link = module_link(&backlink, &linked, &original).unwrap();
    fs::write(
        original.join("nested/.git"),
        "gitdir: ../../modules/child/worktrees/nested\n",
    )
    .unwrap();
    link.verify(CheckoutLocation::at(&original))
        .expect("original submodule link must resolve");
    fs::rename(&original, &staged).unwrap();
    let location = CheckoutLocation {
        original: &original,
        current: &staged,
    };
    link.verify(location)
        .expect("staged submodule link must resolve");
    let file = staged.join("nested/.git");
    fs::write(&file, "gitdir: ../../modules/child\n").unwrap();
    assert!(
        link.verify(location)
            .unwrap_err()
            .to_string()
            .contains("no longer points")
    );
    fs::remove_file(file).unwrap();
    assert!(link.verify(location).is_err());
}
