use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::{bytes, commit, local_ref, os_string, path_output};

#[derive(Debug)]
pub(super) struct BranchConfig(BTreeMap<String, Vec<OsString>>);

impl BranchConfig {
    pub fn read(root: &Path, branch: &str) -> Result<Self> {
        Self::parse(
            branch,
            &bytes(root, &["config", "--local", "--null", "--list"])?,
        )
    }

    fn parse(branch: &str, data: &[u8]) -> Result<Self> {
        let prefix = format!("branch.{branch}.");
        let mut values = BTreeMap::<String, Vec<OsString>>::new();
        for entry in data.split(|&b| b == 0) {
            let mut parts = entry.splitn(2, |&b| b == b'\n');
            let key = parts.next().unwrap_or_default();
            if !matches!(
                key.strip_prefix(prefix.as_bytes()),
                Some(b"remote" | b"merge" | b"rebase")
            ) {
                continue;
            }
            values
                .entry(std::str::from_utf8(key)?.into())
                .or_default()
                .push(os_string(parts.next().unwrap_or(b"true"))?);
        }
        Ok(Self(values))
    }

    pub fn restore(&self, root: &Path, branch: &str, after: &Self) -> Result<()> {
        let changed: BTreeSet<_> = self
            .0
            .keys()
            .chain(after.0.keys())
            .filter(|key| self.0.get(*key) != after.0.get(*key))
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let config = root.join(path_output(root, &["rev-parse", "--git-path", "config"])?);
        let config = if fs::symlink_metadata(&config)?.is_symlink() {
            fs::canonicalize(config)?
        } else {
            config
        };
        let mut lock = config.as_os_str().to_owned();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        // Share Git's writer lock so a concurrent config update cannot be overwritten by the restore.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .with_context(|| format!("Cannot lock {}", config.display()))?;
        let update = (|| {
            fs::copy(&config, &lock)?;
            ensure!(
                commit(root, &local_ref(branch))?.is_none(),
                "Branch '{branch}' was recreated; leaving its configuration unchanged"
            );
            let args = [OsStr::new("config"), "--file".as_ref(), lock.as_os_str()];
            let list = ["--null".as_ref(), "--list".as_ref()];
            let current = Self::parse(branch, &bytes(root, &[args.as_slice(), &list].concat())?)?;
            let mut edited = false;
            for key in changed {
                if current.0.get(key) != after.0.get(key) {
                    continue;
                }
                let previous = self.0.get(key);
                let key = OsStr::new(key);
                if let Some(previous) = previous {
                    let mut values = previous.iter();
                    if let Some(first) = values.next() {
                        bytes(
                            root,
                            &[
                                args.as_slice(),
                                &["--replace-all".as_ref(), key, first.as_os_str()],
                            ]
                            .concat(),
                        )?;
                    }
                    for value in values {
                        bytes(
                            root,
                            &[args.as_slice(), &["--add".as_ref(), key, value.as_os_str()]]
                                .concat(),
                        )?;
                    }
                } else {
                    bytes(
                        root,
                        &[args.as_slice(), &["--unset-all".as_ref(), key]].concat(),
                    )?;
                }
                edited = true;
            }
            if edited {
                fs::rename(&lock, &config)?;
            } else {
                fs::remove_file(&lock)?;
            }
            Ok(())
        })();
        if update.is_err() {
            let _ = fs::remove_file(&lock);
        }
        update
    }
}
