use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::{
    Source, SymbolicHead, WorktreePlan, command, commit, local_ref, optional, origin_ref,
    os_string, output_without_cancellation, path_output,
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

const REMOTE: &str = "remote";
const MERGE: &str = "merge";
const REBASE: &str = "rebase";

type Values = BTreeMap<&'static str, Vec<OsString>>;

pub(super) struct TrackingPlan(Values);

pub(super) struct PendingTracking<'a> {
    plan: &'a WorktreePlan,
    before: Values,
    expected: TrackingPlan,
}

pub(super) struct TrackingChange<'a> {
    plan: &'a WorktreePlan,
    before: Values,
    confirmed: TrackingPlan,
}

impl<'a> PendingTracking<'a> {
    pub fn capture(plan: &'a WorktreePlan) -> Result<Self> {
        let expected = TrackingPlan::predict(&plan.root, &plan.branch, &plan.source)?;
        let before = expected.read(&plan.root, &plan.branch)?;
        Ok(Self {
            plan,
            before,
            expected,
        })
    }

    pub fn confirm(self) -> Result<TrackingChange<'a>> {
        let mut expected = self.expected;
        if !expected.0.is_empty() {
            let observed = expected.read(&self.plan.root, &self.plan.branch)?;
            expected
                .0
                .retain(|key, values| observed.get(key) == Some(values));
        }
        Ok(TrackingChange {
            plan: self.plan,
            before: self.before,
            confirmed: expected,
        })
    }
}

impl TrackingPlan {
    fn read(&self, root: &Path, branch: &str) -> Result<Values> {
        self.parse(
            branch,
            &output_without_cancellation(
                command(root).args(["config", "--local", "--null", "--list"]),
            )?,
        )
    }

    pub fn predict(root: &Path, branch: &str, source: &Source) -> Result<Self> {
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
                let Some(head) = SymbolicHead::read(root)? else {
                    return Ok(Self(writes));
                };
                if mode == "always" {
                    (OsString::from("."), vec![OsString::from(head.0)], "local")
                } else {
                    let parent = head.local_branch()?;
                    let inherited = parse(
                        [REMOTE, MERGE],
                        parent,
                        &output_without_cancellation(
                            command(root).args(["config", "--null", "--list"]),
                        )?,
                    )?;
                    let Some(remote) = inherited.get(REMOTE).and_then(|v| v.last()) else {
                        return Ok(Self(writes));
                    };
                    let Some(merges) = inherited.get(MERGE) else {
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
            writes.insert(REBASE, vec![OsString::from("true")]);
        }
        writes.insert(REMOTE, vec![remote]);
        writes.insert(MERGE, merges);
        Ok(Self(writes))
    }
    fn parse(&self, branch: &str, data: &[u8]) -> Result<Values> {
        parse(self.0.keys().copied(), branch, data)
    }
}

fn parse(
    fields: impl IntoIterator<Item = &'static str> + Clone,
    branch: &str,
    data: &[u8],
) -> Result<Values> {
    let prefix = format!("branch.{branch}.");
    let mut values = Values::new();
    for entry in data.split(|&b| b == 0) {
        let mut parts = entry.splitn(2, |&b| b == b'\n');
        let key = parts.next().unwrap_or_default();
        let Some(suffix) = key.strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        let Some(field) = fields
            .clone()
            .into_iter()
            .find(|field| field.as_bytes() == suffix)
        else {
            continue;
        };
        values
            .entry(field)
            .or_default()
            .push(os_string(parts.next().unwrap_or(b"true"))?);
    }
    Ok(values)
}

impl TrackingChange<'_> {
    pub fn restore(&self) -> Result<()> {
        let root = &self.plan.root;
        let branch = &self.plan.branch;
        self.restore_values(root, branch).with_context(|| format!("Failed to restore the config of branch '{branch}'. Its tracking values before this run: {:?}", self.before))
    }

    fn restore_values(&self, root: &Path, branch: &str) -> Result<()> {
        let changed: Vec<_> = self
            .confirmed
            .0
            .iter()
            .filter(|(field, values)| self.before.get(*field) != Some(*values))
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
            let current = self.confirmed.parse(
                branch,
                &output_without_cancellation(config_command().args(["--null", "--list"]))?,
            )?;
            let mut edited = false;
            for (field, values) in changed {
                if current.get(field) != Some(values) {
                    continue;
                }
                let previous = self.before.get(field);
                let key = &format!("branch.{branch}.{field}");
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
