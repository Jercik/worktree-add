use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::{
    Source, command, commit, local_ref, optional, origin_ref, os_string,
    output_without_cancellation, path_output,
};

fn origin_merge_ref(root: &Path, branch: &str) -> Result<String> {
    let destination = origin_ref(branch);
    let specs = optional(
        root,
        &["config", "--null", "--get-all", "remote.origin.fetch"],
    )?
    .context("Missing remote.origin.fetch; cannot configure upstream tracking")?;
    for spec in specs.split_terminator('\0') {
        let Some((source, target)) = spec.strip_prefix('+').unwrap_or(spec).split_once(':') else {
            continue;
        };
        if target == destination {
            return Ok(source.to_owned());
        }
        if let Some((prefix, suffix)) = target.split_once('*')
            && let Some(part) = destination
                .strip_prefix(prefix)
                .and_then(|tail| tail.strip_suffix(suffix))
            && source.contains('*')
        {
            return Ok(source.replacen('*', part, 1));
        }
    }
    bail!(
        "remote.origin.fetch does not map a branch to {destination}; cannot configure upstream tracking"
    )
}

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

    pub fn expected_tracking(root: &Path, branch: &str, source: &Source) -> Result<Self> {
        let mut writes = BTreeMap::new();
        let (remote, merges, scope) = match source {
            Source::Local { .. } => return Ok(Self(writes)),
            Source::Origin => (
                OsString::from("origin"),
                vec![origin_merge_ref(root, branch)?.into()],
                "remote",
            ),
            Source::Head => {
                let mode = optional(root, &["config", "--get", "branch.autoSetupMerge"])?;
                let Some(mode @ ("always" | "inherit")) = mode.as_deref() else {
                    return Ok(Self(writes));
                };
                let Some(head) = optional(root, &["symbolic-ref", "--quiet", "HEAD"])? else {
                    return Ok(Self(writes));
                };
                if mode == "always" {
                    (OsString::from("."), vec![OsString::from(head)], "local")
                } else {
                    let parent = head
                        .strip_prefix("refs/heads/")
                        .context("HEAD does not point to a local branch")?;
                    let inherited = Self::parse(
                        parent,
                        &output_without_cancellation(
                            command(root).args(["config", "--null", "--list"]),
                        )?,
                    )?;
                    let Some(remote) = inherited
                        .0
                        .get(&format!("branch.{parent}.remote"))
                        .and_then(|v| v.last())
                    else {
                        return Ok(Self(writes));
                    };
                    let Some(merges) = inherited.0.get(&format!("branch.{parent}.merge")) else {
                        return Ok(Self(writes));
                    };
                    (remote.clone(), merges.clone(), "remote")
                }
            }
        };
        let rebase = optional(root, &["config", "--get", "branch.autoSetupRebase"])?;
        if rebase
            .as_deref()
            .is_some_and(|mode| mode == "always" || mode == scope)
        {
            ensure!(
                merges.len() == 1,
                "Cannot configure automatic rebase for multiple upstream branches"
            );
            writes.insert(
                format!("branch.{branch}.rebase"),
                vec![OsString::from("true")],
            );
        }
        writes.insert(format!("branch.{branch}.remote"), vec![remote]);
        writes.insert(format!("branch.{branch}.merge"), merges);
        Ok(Self(writes))
    }

    pub fn confirmed(mut self, root: &Path, branch: &str) -> Result<Self> {
        if !self.0.is_empty() {
            let observed = Self::read(root, branch)?;
            self.0
                .retain(|key, values| observed.0.get(key) == Some(values));
        }
        Ok(self)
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
        let changed: Vec<_> = after
            .0
            .keys()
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
        let Err(error) = update else {
            return Ok(());
        };
        match fs::remove_file(&lock) {
            Err(cleanup) if cleanup.kind() != ErrorKind::NotFound => {
                bail!("{error:#}; could not remove {}: {cleanup}", lock.display())
            }
            _ => Err(error),
        }
    }
}
