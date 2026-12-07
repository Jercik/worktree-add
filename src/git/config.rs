use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::{command, commit, local_ref, os_string, output_without_cancellation, path_output};

#[derive(Debug)]
pub(super) struct BranchConfig(BTreeMap<String, Vec<OsString>>);

impl BranchConfig {
    pub fn read(root: &Path, branch: &str) -> Result<Self> {
        Self::parse(
            branch,
            &output_without_cancellation(
                command(root).args(["config", "--local", "--null", "--list"]),
            )?,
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
            let config_command = || {
                let mut cmd = command(root);
                cmd.args(["config", "--file"]).arg(&lock);
                cmd
            };
            let current = Self::parse(
                branch,
                &output_without_cancellation(config_command().args(["--null", "--list"]))?,
            )?;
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
                        output_without_cancellation(
                            config_command().arg("--replace-all").arg(key).arg(first),
                        )?;
                    }
                    for value in values {
                        output_without_cancellation(
                            config_command().arg("--add").arg(key).arg(value),
                        )?;
                    }
                } else {
                    output_without_cancellation(config_command().arg("--unset-all").arg(key))?;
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
