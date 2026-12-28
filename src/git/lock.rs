use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, ensure};

pub(super) struct CheckoutLock {
    path: PathBuf,
    file: Rc<same_file::Handle>,
}

impl CheckoutLock {
    pub fn take(path: PathBuf) -> Result<Self> {
        Ok(Self {
            file: Rc::new(create_lock(&path)?),
            path,
        })
    }
}

fn create_lock(path: &Path) -> Result<same_file::Handle> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let lock = options
        .open(path)
        .with_context(|| format!("Cannot lock: {}", path.display()))?;
    Ok(same_file::Handle::from_file(lock)?)
}

impl CheckoutLock {
    pub fn link_lock(&self, path: PathBuf) -> Result<Self> {
        // Checkout locks stay empty, so they can be hard links to one file.
        // One open handle identifies them all and keeps that inode from being reused.
        match fs::hard_link(&self.path, &path) {
            Ok(()) => {
                let lock = Self {
                    path,
                    file: Rc::clone(&self.file),
                };
                lock.verify()?;
                Ok(lock)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(error).with_context(|| format!("Cannot lock: {}", path.display()))
            }
            Err(_) => Self::take(path),
        }
    }

    pub fn verify(&self) -> Result<()> {
        verify(&self.path, &self.file)
    }
}

fn verify(path: &Path, file: &same_file::Handle) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    ensure!(
        info.is_file() && super::identity::matches_handle(path, &info, file)?,
        "Git lock changed at '{}'",
        path.display()
    );
    Ok(())
}

pub(super) struct ConfigWriter<'a> {
    target: &'a Path,
    path: PathBuf,
    file: same_file::Handle,
    committed: bool,
}

impl<'a> ConfigWriter<'a> {
    pub fn lock_path(target: &Path) -> PathBuf {
        let mut path = target.as_os_str().to_owned();
        path.push(".lock");
        path.into()
    }

    pub fn take(target: &'a Path) -> Result<Self> {
        let path = Self::lock_path(target);
        Ok(Self {
            target,
            file: create_lock(&path)?,
            path,
            committed: false,
        })
    }

    pub fn commit(mut self, replacement: tempfile::TempPath) -> Result<()> {
        verify(&self.path, &self.file)?;
        let mut contents = fs::File::open(&replacement)?;
        let file = self.file.as_file_mut();
        std::io::copy(&mut contents, file)?;
        file.set_permissions(contents.metadata()?.permissions())?;
        drop(contents);
        replacement.close()?;
        verify(&self.path, &self.file)?;
        fs::rename(&self.path, self.target)
            .with_context(|| format!("Cannot publish {}", self.target.display()))?;
        self.committed = true;
        Ok(())
    }
}

fn release(path: &Path, file: &same_file::Handle) {
    if let Err(error) = verify(path, file).and_then(|()| Ok(fs::remove_file(path)?)) {
        crate::logger::write_diagnostic(format_args!(
            "Cannot release Git lock '{}': {error:#}",
            path.display()
        ));
    }
}

impl Drop for ConfigWriter<'_> {
    fn drop(&mut self) {
        if !self.committed {
            release(&self.path, &self.file);
        }
    }
}

impl Drop for CheckoutLock {
    fn drop(&mut self) {
        release(&self.path, &self.file);
    }
}

#[test]
fn a_replaced_lock_is_neither_published_nor_removed() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("config.lock");
    let config = dir.path().join("config");
    let writer = ConfigWriter::take(&config).unwrap();
    let draft = tempfile::NamedTempFile::new_in(dir.path())
        .unwrap()
        .into_temp_path();
    fs::write(&config, "original").unwrap();
    fs::write(&draft, "edit").unwrap();
    fs::rename(&lock, dir.path().join("saved")).unwrap();
    fs::write(&lock, "competitor").unwrap();
    assert!(writer.commit(draft).is_err());
    assert_eq!(fs::read_to_string(&config).unwrap(), "original");
    assert_eq!(fs::read_to_string(&lock).unwrap(), "competitor");
}

#[cfg(unix)]
#[test]
fn config_contents_stay_private_until_the_final_mode_is_applied() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.lock");
    let config = dir.path().join("config");
    let writer = ConfigWriter::take(&config).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    let draft = tempfile::NamedTempFile::new_in(dir.path())
        .unwrap()
        .into_temp_path();
    fs::write(&draft, "edit").unwrap();
    fs::set_permissions(&draft, fs::Permissions::from_mode(0o640)).unwrap();
    writer.commit(draft).unwrap();
    assert_eq!(
        fs::metadata(config).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[cfg(unix)]
#[test]
fn checkout_reservations_share_a_handle_but_release_only_their_own_names() {
    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("index.lock");
    let head = dir.path().join("HEAD.lock");
    let first = CheckoutLock::take(index.clone()).unwrap();
    let second = first.link_lock(head.clone()).unwrap();
    assert!(Rc::ptr_eq(&first.file, &second.file));
    fs::remove_file(&head).unwrap();
    fs::write(&head, "other").unwrap();
    assert!(second.verify().is_err());
    first.verify().unwrap();
    drop((first, second));
    assert!(!index.exists());
    assert_eq!(fs::read(head).unwrap(), b"other");
}

#[cfg(unix)]
#[test]
fn write_only_checkout_locks_release_both_names() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("index.lock");
    let head = dir.path().join("HEAD.lock");
    let first = CheckoutLock::take(index.clone()).unwrap();
    fs::set_permissions(&index, fs::Permissions::from_mode(0o200)).unwrap();
    let second = first.link_lock(head.clone()).unwrap();
    drop((first, second));
    assert!(!index.exists());
    assert!(!head.exists());
}
