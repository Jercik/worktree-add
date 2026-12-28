use anyhow::{Context, Result, ensure};
use same_file::Handle;
use std::{
    fs,
    io::{self, ErrorKind},
    path::Path,
};
pub(super) fn matches_handle(
    path: &Path,
    metadata: &std::fs::Metadata,
    handle: &same_file::Handle,
) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        let held = handle.as_file().metadata()?;
        Ok((metadata.dev(), metadata.ino()) == (held.dev(), held.ino()))
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        Ok(same_file::Handle::from_path(path)? == *handle)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct PinnedEntry(Handle);

impl PinnedEntry {
    pub(super) fn capture(path: &Path) -> Result<Option<Self>> {
        match fs::symlink_metadata(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            other => Ok(Some(Self::read(
                path,
                &other.with_context(|| format!("Cannot inspect '{}'", path.display()))?,
            )?)),
        }
    }

    #[cfg(unix)]
    pub(super) fn read(path: &Path, info: &fs::Metadata) -> Result<Self> {
        use rustix::fs::OFlags;
        #[cfg(target_os = "linux")]
        let flags = OFlags::PATH | OFlags::NOFOLLOW;
        #[cfg(not(target_os = "linux"))]
        let flags = {
            #[cfg(target_os = "macos")]
            if info.is_symlink() {
                return Self::pin(path, info, OFlags::SYMLINK | OFlags::NONBLOCK);
            }
            ensure!(
                info.is_dir() || info.is_file(),
                "Cannot pin special destination '{}'",
                path.display()
            );
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK
        };
        Self::pin(path, info, flags)
    }

    #[cfg(unix)]
    fn pin(path: &Path, info: &fs::Metadata, flags: rustix::fs::OFlags) -> Result<Self> {
        use rustix::fs::{Mode, OFlags, open};
        use std::os::unix::fs::MetadataExt;
        let file = fs::File::from(
            open(path, flags | OFlags::CLOEXEC, Mode::empty()).with_context(|| {
                format!(
                    "Cannot open destination '{}' for identification",
                    path.display()
                )
            })?,
        );
        let pinned = file.metadata()?;
        ensure!(
            pinned.dev() == info.dev() && pinned.ino() == info.ino(),
            "Destination '{}' changed while opening it",
            path.display()
        );
        Ok(Self(Handle::from_file(file)?))
    }

    #[cfg(not(unix))]
    pub(super) fn read(path: &Path, info: &fs::Metadata) -> Result<Self> {
        ensure!(!info.is_symlink(), "Cannot verify a symlink destination");
        Ok(Self(Handle::from_path(path).with_context(|| {
            format!(
                "Cannot open destination '{}' for identification",
                path.display()
            )
        })?))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn replacing_a_dangling_symlink_does_not_reuse_the_approved_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tree");
    std::os::unix::fs::symlink("missing", &path).unwrap();
    let approved = PinnedEntry::capture(&path).unwrap().unwrap();
    fs::remove_file(&path).unwrap();
    assert!(approved.0.as_file().metadata().unwrap().is_symlink());
    std::os::unix::fs::symlink("other", &path).unwrap();
    assert!(PinnedEntry::capture(&path).unwrap() != Some(approved));
}

#[cfg(unix)]
fn follow_directory(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn follow_directory(path: &Path) -> std::io::Result<same_file::Handle> {
    same_file::Handle::from_path(path)
}

pub(super) fn contains_path(destination: &Path, candidate: &Path) -> Result<bool> {
    if candidate.starts_with(destination) {
        return Ok(true);
    }
    match fs::symlink_metadata(destination) {
        Ok(info) if info.is_dir() => (),
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    let resolved = dunce::canonicalize(destination)?;
    let identity = follow_directory(destination)?;
    for ancestor in candidate.ancestors() {
        match follow_directory(ancestor) {
            Ok(other) if other == identity => return Ok(true),
            Ok(_) => {
                if dunce::canonicalize(ancestor)?.starts_with(&resolved) {
                    return Ok(true);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot identify '{}'", ancestor.display()));
            }
        }
    }
    Ok(false)
}

#[cfg(unix)]
#[test]
fn directory_aliases_protect_registered_children_even_when_missing() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("topic");
    fs::create_dir(&target).unwrap();
    let alias = root.path().join("Topic-alias");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    assert!(contains_path(&target, &alias).unwrap());
    assert!(contains_path(&target, &alias.join("missing")).unwrap());
    let nested = target.join("nested");
    fs::create_dir(&nested).unwrap();
    let child_alias = root.path().join("child");
    std::os::unix::fs::symlink(nested, &child_alias).unwrap();
    assert!(contains_path(&target, &child_alias.join("missing")).unwrap());
}

#[cfg(unix)]
#[test]
fn a_search_only_ancestor_does_not_prevent_sibling_replacement() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("shared");
    let child = parent.join("repo");
    let target = parent.join("topic");
    fs::create_dir_all(&child).unwrap();
    fs::create_dir(&target).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o111)).unwrap();
    let contains = contains_path(&target, &child);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!contains.unwrap());
}
