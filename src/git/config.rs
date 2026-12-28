use super::lock::ConfigWriter;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::{
    Source, WorktreePlan, command, local_ref, optional, os_string, path_output,
    protected_git_output, ref_commit, source::TrackingBase,
};

const REMOTE: &str = "remote";
const MERGE: &str = "merge";
const REBASE: &str = "rebase";

type Values = BTreeMap<&'static str, Vec<OsString>>;

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
struct TrackingPlan(Values);

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
pub(super) struct PendingTracking {
    before: Values,
    expected: TrackingPlan,
}

pub(super) struct TrackingChange<'a> {
    plan: &'a WorktreePlan<'a>,
    restorable: TrackingPlan,
}

impl WorktreePlan<'_> {
    pub(super) fn check_tracking_unchanged(&self) -> Result<()> {
        ensure!(
            self.tracking == PendingTracking::capture(&self.root, &self.branch, &self.source)?,
            "Tracking settings for '{}' changed after planning. Re-run worktree-add.",
            self.branch
        );
        Ok(())
    }

    pub(super) fn publish_tracking<'a>(
        &'a self,
        start: &str,
        rollback: &mut Option<TrackingChange<'a>>,
    ) -> Result<()> {
        ensure!(
            rollback.is_none(),
            "Tracking rollback is already registered"
        );
        self.tracking
            .expected
            .write(self, start, &self.tracking.before)?;
        rollback
            .insert(TrackingChange {
                plan: self,
                restorable: self.tracking.expected.clone(),
            })
            .check_published_values()
    }
}

impl PendingTracking {
    pub fn capture(root: &Path, branch: &str, source: &Source) -> Result<Self> {
        let plan = TrackingPlan::predict(root, branch, source)?;
        if plan.is_empty() {
            return Ok(Self {
                expected: plan,
                before: Values::new(),
            });
        }
        let config = config_path(root)?;
        let lock = ConfigWriter::lock_path(&config);
        match fs::symlink_metadata(&lock) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect {}", lock.display()));
            }
            Ok(_) => anyhow::bail!(
                "Cannot lock {}: {} already exists",
                config.display(),
                lock.display()
            ),
        }
        let local = plan.local(root, branch)?;
        ensure!(
            local == plan.effective(root, branch)?,
            "Tracking settings for '{branch}' come from outside the repository config. Run `git config --show-origin --list` and check these settings before retrying: {}.",
            plan.keys(branch)
        );
        Ok(Self {
            expected: plan,
            before: local,
        })
    }
}

impl TrackingPlan {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn upstream(&self) -> Self {
        let mut fields = self.0.clone();
        fields.remove(REBASE);
        Self(fields)
    }

    fn write(&self, plan: &WorktreePlan, start: &str, before: &Values) -> Result<()> {
        if !self.is_empty() {
            edit_config(&plan.root, &plan.branch, |draft| {
                ensure!(
                    ref_commit(&plan.root, &local_ref(&plan.branch))?.as_deref() == Some(start),
                    "Branch '{}' changed before setting up tracking",
                    plan.branch
                );
                let current = draft.read(self)?;
                ensure!(
                    &current == before,
                    "Tracking settings for '{}' changed; leaving them untouched",
                    plan.branch
                );
                for (field, values) in &self.0 {
                    draft.set(field, Some(values))?;
                }
                Ok(true)
            })?;
        }

        Ok(())
    }

    fn verify(&self, dest: &Path, branch: &str) -> Result<()> {
        ensure!(
            self.is_empty() || self.effective(dest, branch)? == self.0,
            "Effective tracking settings for '{branch}' differ from the planned configuration"
        );

        Ok(())
    }

    fn restore_values(&self, root: &Path, branch: &str, before: &Values) -> Result<()> {
        let changed: Vec<_> = self
            .0
            .iter()
            .filter(|(field, values)| before.get(*field) != Some(*values))
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        edit_config(root, branch, |draft| {
            ensure!(
                ref_commit(root, &local_ref(branch))?.is_none(),
                "Branch '{branch}' was recreated; leaving its configuration unchanged"
            );
            let current = draft.read(self)?;
            let mut edited = false;
            for (field, values) in changed {
                if current.get(field) != Some(values) {
                    continue;
                }
                draft.set(field, before.get(field))?;
                edited = true;
            }
            Ok(edited)
        })
    }

    fn local(&self, root: &Path, branch: &str) -> Result<Values> {
        self.parse(
            branch,
            &protected_git_output(command(root).args(["config", "--local", "--null", "--list"]))?,
        )
    }

    fn effective(&self, root: &Path, branch: &str) -> Result<Values> {
        self.parse(
            branch,
            &protected_git_output(command(root).args(["config", "--null", "--list"]))?,
        )
    }

    fn predict(root: &Path, branch: &str, source: &Source) -> Result<Self> {
        let mut writes = BTreeMap::new();
        let (remote, merges, scope) = match source.tracking_base(root, branch)? {
            None => return Ok(Self(writes)),
            Some(TrackingBase::Origin) => (
                OsString::from("origin"),
                vec![local_ref(branch).into()],
                "remote",
            ),
            Some(TrackingBase::Head(head)) => {
                let mode = optional(root, &["config", "--get", "branch.autoSetupMerge"])?;
                let Some(mode @ ("always" | "inherit")) = mode.as_deref() else {
                    return Ok(Self(writes));
                };
                if mode == "always" {
                    (OsString::from("."), vec![head.0.clone()], "local")
                } else {
                    let parent = head.local_branch()?;
                    let inherited = parse(
                        [REMOTE, MERGE],
                        parent,
                        &protected_git_output(command(root).args(["config", "--null", "--list"]))?,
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
    fn keys(&self, branch: &str) -> String {
        self.0
            .keys()
            .map(|field| format!("branch.{branch}.{field}"))
            .collect::<Vec<_>>()
            .join(", ")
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
            .push(os_string(parts.next().with_context(|| {
                format!(
                    "branch.{branch}.{field} has no value. Set an explicit value before retrying."
                )
            })?)?);
    }
    Ok(values)
}

impl TrackingChange<'_> {
    fn check_published_values(&mut self) -> Result<()> {
        if !self.restorable.is_empty() {
            let observed = self.restorable.local(&self.plan.root,&self.plan.branch)
                .context("Tracking settings were written but could not be verified; inspect the branch configuration before retrying")?;
            self.restorable
                .0
                .retain(|key, values| observed.get(key) == Some(values));
        }
        Ok(())
    }

    pub fn verify(&self) -> Result<()> {
        let branch = &self.plan.branch;
        let dest = &self.plan.destination;
        self.plan
            .tracking
            .expected
            .upstream()
            .verify(dest, branch)?;
        self.plan.source.verify_upstream(dest, branch)?;
        Ok(())
    }

    pub fn restore(&self) -> Result<()> {
        let root = &self.plan.root;
        let branch = &self.plan.branch;
        self.restorable
            .restore_values(root, branch, &self.plan.tracking.before)
            .with_context(|| {
                let keys = self.restorable.keys(branch);
                format!("Failed to restore tracking settings: {keys}")
            })
    }
}

struct Draft<'a> {
    root: &'a Path,
    path: &'a Path,
    branch: &'a str,
}

impl Draft<'_> {
    fn command(&self) -> std::process::Command {
        let mut cmd = command(self.root);
        cmd.args(["config", "--file"]).arg(self.path);
        cmd
    }
    fn read(&self, plan: &TrackingPlan) -> Result<Values> {
        plan.parse(
            self.branch,
            &protected_git_output(self.command().args(["--null", "--list"]))?,
        )
    }
    fn set(&self, field: &str, values: Option<&Vec<OsString>>) -> Result<()> {
        let key = &format!("branch.{}.{field}", self.branch);
        if let Some((first, rest)) = values.and_then(|v| v.split_first()) {
            protected_git_output(self.command().arg("--replace-all").arg(key).arg(first))?;
            for value in rest {
                protected_git_output(self.command().arg("--add").arg(key).arg(value))?;
            }
        } else {
            protected_git_output(self.command().arg("--unset-all").arg(key))?;
        }
        Ok(())
    }
}
fn config_path(root: &Path) -> Result<PathBuf> {
    let config = root.join(path_output(root, &["rev-parse", "--git-path", "config"])?);
    let config = if fs::symlink_metadata(&config)?.is_symlink() {
        fs::canonicalize(config)?
    } else {
        config
    };
    Ok(config)
}

fn edit_config(
    root: &Path,
    branch: &str,
    edit: impl FnOnce(&Draft<'_>) -> Result<bool>,
) -> Result<()> {
    let config = config_path(root)?;
    let writer = ConfigWriter::take(&config)?;
    // git config replaces its --file path by rename. Keep the writer lock on its original inode.
    let draft =
        tempfile::NamedTempFile::new_in(config.parent().context("Missing config directory")?)?
            .into_temp_path();
    fs::copy(&config, &draft)?;
    if edit(&Draft {
        root,
        path: &draft,
        branch,
    })? {
        writer.commit(draft)?;
    } else {
        draft.close()?;
    }
    Ok(())
}
