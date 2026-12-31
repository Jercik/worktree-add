use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use super::{SymbolicHead, commit, local_ref, normalize, optional, origin_ref, ref_commit, run};
use crate::Logger;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum FetchSource {
    Requested(String),
    Separate(String),
}
pub(super) enum Source {
    Local {
        tip: String,
        fast_forward: Option<String>,
    },
    Origin {
        tip: String,
        sources: BTreeSet<FetchSource>,
    },
    Head(Head),
}

#[derive(PartialEq, Eq)]
pub(super) enum Head {
    Attached {
        reference: SymbolicHead,
        start: String,
    },
    Detached(String),
    Unborn(SymbolicHead),
}

impl Head {
    pub(super) fn read(root: &Path) -> Result<Self> {
        match (SymbolicHead::read(root)?, ref_commit(root, "HEAD")?) {
            (Some(reference), Some(start)) => Ok(Self::Attached { reference, start }),
            (None, Some(start)) => Ok(Self::Detached(start)),
            (Some(reference), None) => {
                ensure!(
                    commit(root, "HEAD")?.is_none(),
                    "Cannot create an orphan branch: another reference resolves as HEAD. Rename that reference before retrying."
                );
                Ok(Self::Unborn(reference))
            }
            (None, None) => bail!("Cannot resolve detached HEAD"),
        }
    }

    fn for_checkout(root: &Path) -> Result<Self> {
        let head = Self::read(root)?;
        if matches!(head, Self::Unborn(_)) {
            check_unborn(root)?;
        }
        Ok(head)
    }
}

pub(super) enum TrackingBase<'a> {
    Origin,
    Head(&'a SymbolicHead),
}

pub(super) enum Expected<'a> {
    Local(String, Option<&'a str>),
    Fetched(String, &'a str),
    Head(&'a Head),
}

impl Expected<'_> {
    pub(super) fn target(&self) -> (&std::ffi::OsStr, Option<&str>) {
        match self {
            Self::Local(name, tip) => (name.as_ref(), *tip),
            Self::Fetched(name, tip) => (name.as_ref(), Some(tip)),
            Self::Head(Head::Attached { reference, start }) => (reference.full_name(), Some(start)),
            Self::Head(Head::Unborn(reference)) => (reference.full_name(), None),
            Self::Head(Head::Detached(start)) => (std::ffi::OsStr::new("HEAD"), Some(start)),
        }
    }

    fn verify(&self, root: &Path, branch: &str) -> Result<()> {
        match self {
            Self::Local(name, tip) => ensure!(
                ref_commit(root, name)?.as_deref() == *tip,
                "Local branch '{branch}' changed after planning. Re-run worktree-add."
            ),
            Self::Fetched(name, tip) => ensure!(
                ref_commit(root, name)?.as_deref() == Some(*tip),
                "Fetched branch 'origin/{branch}' changed after planning. Re-run worktree-add."
            ),
            Self::Head(head) => ensure!(
                *head == &Head::read(root)?,
                "HEAD changed after checking the start point. Re-run worktree-add."
            ),
        }
        Ok(())
    }
}

pub(super) enum Checkout<'a> {
    Local(&'a str),
    FromCommit(&'a str),
    Orphan,
}

impl Source {
    pub(super) fn requires_commit(&self) -> bool {
        match self.checkout() {
            Checkout::Local(_) | Checkout::FromCommit(_) => true,
            Checkout::Orphan => false,
        }
    }

    pub(super) fn fast_forward(&self) -> Option<(&str, &str)> {
        match self {
            Self::Local { tip, fast_forward } => {
                fast_forward.as_deref().map(|to| (tip.as_str(), to))
            }
            Self::Head(_) | Self::Origin { .. } => None,
        }
    }

    pub(super) fn checkout(&self) -> Checkout<'_> {
        match self {
            Self::Local { tip, .. } => Checkout::Local(tip),
            Self::Origin { tip: start, .. }
            | Self::Head(Head::Attached { start, .. } | Head::Detached(start)) => {
                Checkout::FromCommit(start)
            }
            Self::Head(Head::Unborn(_)) => Checkout::Orphan,
        }
    }

    pub(super) fn checkout_description(&self, branch: &str) -> String {
        match self {
            Self::Local { .. } => format!("local branch {branch}"),
            Self::Origin { .. } => format!("new branch {branch} tracking origin/{branch}"),
            Self::Head(Head::Unborn(_)) => format!("new orphan branch {branch} with no commits"),
            Self::Head(Head::Attached { .. } | Head::Detached(_)) => {
                format!("new branch {branch} from HEAD")
            }
        }
    }

    pub fn tracking_base(&self, root: &Path, branch: &str) -> Result<Option<TrackingBase<'_>>> {
        match self {
            Self::Local { .. } => Ok(None),
            Self::Origin { sources, .. } => {
                let current = OriginFetch::read(root, branch)?;
                ensure!(
                    &current.sources == sources,
                    "The fetch mapping changed after source verification"
                );
                current.require_tracking()?;
                Ok(Some(TrackingBase::Origin))
            }
            Self::Head(Head::Attached { reference, .. }) => Ok(Some(TrackingBase::Head(reference))),
            Self::Head(Head::Detached(_) | Head::Unborn(_)) => Ok(None),
        }
    }

    pub fn verify_upstream(&self, dest: &Path, branch: &str) -> Result<()> {
        if matches!(self, Source::Origin { .. }) {
            self.tracking_base(dest, branch)?;
            let reference = local_ref(branch);
            ensure!(
                optional(
                    dest,
                    &["for-each-ref", "--format=%(upstream)", "--", &reference]
                )?
                .as_deref()
                    == Some(origin_ref(branch).as_str()),
                "Expected '{branch}' to track origin/{branch}"
            );
        }

        Ok(())
    }

    pub(super) fn expected(&self, branch: &str) -> impl Iterator<Item = Expected<'_>> {
        let fetched = |tip| Expected::Fetched(origin_ref(branch), tip);
        let (local, dependency) = match self {
            Self::Local { tip, fast_forward } => {
                (Some(tip.as_str()), fast_forward.as_deref().map(fetched))
            }
            Self::Origin { tip, .. } => (None, Some(fetched(tip))),
            Self::Head(head) => (None, Some(Expected::Head(head))),
        };
        std::iter::once(Expected::Local(local_ref(branch), local)).chain(dependency)
    }

    pub fn verify_start(&self, root: &Path, branch: &str) -> Result<()> {
        self.expected(branch)
            .try_for_each(|expected| expected.verify(root, branch))
    }

    fn local_as_is(tip: String) -> Self {
        Self::Local {
            tip,
            fast_forward: None,
        }
    }

    pub fn resolve(
        root: &Path,
        branch: &str,
        offline: bool,
        allow_stale: bool,
        log: &Logger,
    ) -> Result<Self> {
        let local = ref_commit(root, &local_ref(branch))?;
        let remote = match origin_head(root, branch) {
            Ok(remote) => remote,
            Err(error) => {
                crate::check_interrupted()?;
                if let Some(tip) = local {
                    log.warn(format!("Failed to query origin for '{branch}': {error}. Using existing local branch."));
                    return Ok(Self::local_as_is(tip));
                }
                log.warn(format!(
                    "Could not check whether '{branch}' exists on origin: {error}."
                ));
                ensure!(
                    offline,
                    "No local branch '{branch}' exists. Refusing to branch from HEAD because the remote branch may already exist.\nRe-run with --offline to allow creating '{branch}' from HEAD if the origin query still fails."
                );
                return Ok(Self::Head(Head::for_checkout(root)?));
            }
        };
        let Some(advertised) = remote else {
            if let Some(tip) = local {
                return Ok(Self::local_as_is(tip));
            }
            let head = Head::for_checkout(root)?;
            if !allow_stale {
                check_start(root, branch, &head, log)?;
            }
            return Ok(Self::Head(head));
        };
        let fetch = OriginFetch::plan(root, branch)?;
        if local.is_none() {
            fetch.require_tracking()?;
        }
        if log.dry_run {
            log.preview(format!("Would fetch origin/{branch}"))?;
            return Ok(if let Some(tip) = local {
                log.plan_detail(format!("Local '{branch}' may be fast-forwarded after fetch if it is behind origin/{branch}."))?;
                log.plan_detail("Dry run does not check local/remote divergence because it skips fetch; a real run may stop with a divergence error.")?;
                Self::local_as_is(tip)
            } else {
                fetch.origin(advertised)
            });
        }
        let remote = match fetch.execute(log) {
            Ok(tip) => tip,
            Err(FetchError::LocalFallbackForbidden(error)) => return Err(error),
            Err(FetchError::LocalFallbackAllowed(error)) => {
                crate::check_interrupted()?;
                if let Some(tip) = local {
                    log.warn(format!("Failed to fetch origin/{branch}: {error}. Using existing local branch (origin status unknown)."));
                    return Ok(Self::local_as_is(tip));
                }
                bail!(
                    "Failed to fetch origin/{branch}: {error}. Cannot proceed without a local branch.\nCheck your network/credentials and retry."
                );
            }
        };
        let Some(_) = local else {
            return Ok(fetch.origin(remote));
        };
        let local = ref_commit(root, &local_ref(branch))?
            .context("The local branch disappeared during fetch")?;
        if local == remote {
            return Ok(Self::local_as_is(local));
        }
        let (ahead, behind) = match counts(root, &local, &remote) {
            Ok(counts) => counts,
            Err(error) => {
                log.warn(format!("Failed to compare local '{branch}' with origin/{branch}: {error}. Using existing local branch as-is."));
                return Ok(Self::local_as_is(local));
            }
        };
        let fast_forward = match (ahead, behind) {
            (0, 0) => {
                log.warn(format!("Local branch '{branch}' differs from origin/{branch}, but Git reports no ahead/behind differences. Using existing local branch."));
                None
            }
            (0, _) => Some(remote),
            (_, 0) => {
                log.warn(format!("Local branch '{branch}' is ahead of origin/{branch} (ahead by {ahead}); using existing local branch as-is."));
                None
            }
            _ => bail!("{}", diverged(branch, ahead, behind)),
        };
        Ok(Self::Local {
            tip: local,
            fast_forward,
        })
    }
}

fn counts(root: &Path, local: &str, remote: &str) -> Result<(u64, u64)> {
    let output = run(
        root,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{local}...{remote}"),
        ],
    )?;
    let (ahead, behind) = output
        .split_once('\t')
        .context("Invalid git rev-list counts")?;
    Ok((ahead.parse()?, behind.parse()?))
}

fn check_unborn(root: &Path) -> Result<()> {
    let version = run(root, &["--version"])?;
    let mut parts = version
        .strip_prefix("git version ")
        .context("Unknown git version")?
        .split('.');
    let major = parts
        .next()
        .context("Missing git major version")?
        .parse::<u32>()?;
    let minor = parts
        .next()
        .context("Missing git minor version")?
        .parse::<u32>()?;
    ensure!(
        (major, minor) >= (2, 42),
        "Creating a worktree from a current branch with no commits needs Git 2.42 or newer (found {major}.{minor})."
    );
    Ok(())
}

fn check_start(root: &Path, new_branch: &str, head: &Head, log: &Logger) -> Result<()> {
    let (head_ref, local) = match head {
        Head::Detached(_) => {
            return log.plan_detail("HEAD is detached; not checking whether it is behind origin.");
        }
        Head::Attached { reference, start } => (reference, Some(start)),
        Head::Unborn(reference) => (reference, None),
    };
    let branch = head_ref.local_branch()?;
    let Some(mut remote) = origin_head(root, branch)
        .with_context(|| format!("Failed to check whether '{branch}' is behind origin/{branch}"))?
    else {
        return Ok(());
    };
    let (state, remedy) = match local {
        Some(local) => {
            if local == &remote {
                return Ok(());
            }
            if commit(root, &remote)?.is_none() {
                ensure!(
                    !log.dry_run,
                    "Cannot compare '{branch}' with origin/{branch} without fetching its commit. A dry run does not fetch.\nUpdate '{branch}' from origin/{branch}, then retry. To create '{new_branch}' from the current HEAD anyway, pass --allow-stale."
                );
                remote =
                    OriginFetch::plan(root, branch)?
                        .execute(log)
                        .map_err(|error| match error {
                            FetchError::LocalFallbackAllowed(error)
                            | FetchError::LocalFallbackForbidden(error) => error,
                        })?;
            }
            let (ahead, behind) = counts(root, local, &remote)?;
            if behind == 0 {
                return Ok(());
            }
            let behind = commits(behind);
            if ahead == 0 {
                (
                    format!("Local '{branch}' is {behind} behind origin/{branch}."),
                    format!(
                        "Fetch the latest origin/{branch} from origin, fast-forward '{branch}' to it, then retry."
                    ),
                )
            } else {
                (
                    format!(
                        "Local '{branch}' is {behind} behind origin/{branch} and has {} that origin/{branch} lacks.",
                        commits(ahead)
                    ),
                    format!(
                        "Fetch the latest origin/{branch} from origin. Rebase '{branch}' onto it or merge it into '{branch}', then retry."
                    ),
                )
            }
        }
        None => (
            format!("Local '{branch}' is behind origin/{branch}."),
            format!("Update '{branch}' from origin/{branch} first, then retry."),
        ),
    };
    bail!(
        "{state}\nRefusing to create '{new_branch}' from an outdated HEAD.\n{remedy}\nTo create the branch from the current HEAD anyway, pass --allow-stale."
    )
}

fn commits(n: u64) -> String {
    format!("{n} commit{}", if n == 1 { "" } else { "s" })
}

fn diverged(branch: &str, ahead: u64, behind: u64) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\"'\"'"));
    let arg = if normalize(branch) == branch {
        branch.to_owned()
    } else {
        local_ref(branch)
    };
    format!(
        "Local branch '{branch}' and origin/{branch} have diverged (ahead by {ahead} and behind by {behind}).\n\
        This can mean either a stale local branch-name collision or legitimate local commits plus new remote commits.\n\
        Refusing to reuse the local branch automatically.\n\
        Note: commands below use POSIX shell quoting. On Windows cmd.exe/PowerShell, adapt quoting for your shell.\n\
        If you want to keep local commits, replace './new-worktree' with an unused destination and use your local branch directly:\n  git worktree add -- './new-worktree' {}\n  \
        # or merge/rebase '{branch}' with origin/{branch}, then retry.\n\
        To work on the remote branch, run:\n  \
        # if '<branch>-old' already exists, pick a different archive name.\n  git branch -m -- {} {}\n  \
        # Instead of renaming, force-delete only if you can discard the local-only commits.\n  # git branch -D -- {}\n  worktree-add -- {}",
        quote(branch),
        quote(branch),
        quote(&format!("{branch}-old")),
        quote(branch),
        quote(&arg)
    )
}

fn map_ref<'a>(pattern: &str, name: &'a str) -> Option<&'a str> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        name.strip_prefix(prefix)?.strip_suffix(suffix)
    } else {
        (name == pattern).then_some("")
    }
}

fn branch_match<'a>(pattern: &str, reference: &'a str) -> Option<&'a str> {
    map_ref(pattern, reference).or_else(|| {
        (reference.strip_prefix("refs/") == Some(pattern)
            || reference.strip_prefix("refs/heads/") == Some(pattern))
        .then_some("")
    })
}

// Fetch expands remotes/... to refs/remotes/...; %(upstream) preserves the spelling.
fn remote_destination(name: &str) -> &str {
    name.strip_prefix("refs/")
        .filter(|short| short.starts_with("remotes/"))
        .unwrap_or(name)
}

enum FetchError {
    LocalFallbackAllowed(anyhow::Error),
    LocalFallbackForbidden(anyhow::Error),
}

enum Upstream {
    Unmapped,
    EmptyDestination,
    Ref(String),
}

impl Upstream {
    fn missing_mapping(self, root: &Path, branch: &str) -> anyhow::Error {
        let problem = format!(
            "remote.origin.fetch does not map {} to {}; cannot fetch and compare origin/{branch}",
            local_ref(branch),
            origin_ref(branch)
        );
        let gap = match self {
            Self::EmptyDestination => MappingGap::EmptyDestination,
            Self::Unmapped | Self::Ref(_) => match push_mirror(root) {
                Ok(mirror) => MappingGap::Absent { mirror },
                Err(error) => return error.context(problem),
            },
        };
        anyhow::anyhow!("{problem}. {}", gap.advice(branch))
    }
}

enum MappingGap {
    EmptyDestination,
    Absent { mirror: bool },
}

fn push_mirror(root: &Path) -> Result<bool> {
    let Some(value) = optional(root, &["config", "--bool", "--get", "remote.origin.mirror"])?
    else {
        return Ok(false);
    };
    value
        .parse()
        .context("Cannot read remote.origin.mirror as a boolean")
}

impl MappingGap {
    fn advice(self, branch: &str) -> String {
        let expected = local_ref(branch);
        let destination = origin_ref(branch);
        let explicit_mapping = || format!("+{expected}:{destination}");
        let warning = || {
            format!(
                "a later push to origin can publish {destination}. For a push mirror, add this mapping only if you intend to publish that ref."
            )
        };
        match self {
            Self::EmptyDestination => {
                let mapping = explicit_mapping().replace('"', "\\\"");
                format!(
                    "If remote.origin.mirror is enabled, {} Run `git config --show-origin --get-all remote.origin.fetch` to find the first entry matching {expected} with an empty destination. In the file that defines it, put this line in the [remote \"origin\"] section before that entry so Git can resolve the upstream:\n    fetch = \"{mapping}\"",
                    warning()
                )
            }
            Self::Absent { mirror: true } => format!(
                "remote.origin.mirror is enabled, so {} Replace <mapping> with {}. Quote the whole mapping so your shell passes it as one literal argument. Then run `git config --local --add remote.origin.fetch <mapping>`.",
                warning(),
                explicit_mapping()
            ),
            Self::Absent { mirror: false } => format!(
                "To add the mapping, replace <branch> with {branch}. Quote the name so your shell passes it as one literal argument. Then run `git remote set-branches --add origin <branch>`."
            ),
        }
    }
}

#[test]
fn the_inserted_fetch_line_quotes_config_comments_and_embedded_quotes() {
    let advice = MappingGap::EmptyDestination.advice("topic#1\"x");
    assert_eq!(
        advice.lines().last(),
        Some(r#"    fetch = "+refs/heads/topic#1\"x:refs/remotes/origin/topic#1\"x""#)
    );
}

#[test]
fn a_failed_mirror_lookup_keeps_the_missing_mapping_and_the_cause() {
    let directory = tempfile::tempdir().unwrap();
    let error = Upstream::Unmapped.missing_mapping(&directory.path().join("missing"), "topic");
    assert_eq!(
        error.to_string(),
        "remote.origin.fetch does not map refs/heads/topic to refs/remotes/origin/topic; cannot fetch and compare origin/topic"
    );
    assert_eq!(
        error.chain().nth(1).unwrap().to_string(),
        "Could not run git"
    );
}

struct OriginFetch<'a> {
    root: &'a Path,
    branch: &'a str,
    sources: BTreeSet<FetchSource>,
    destination: String,
    upstream: Upstream,
}

impl<'a> OriginFetch<'a> {
    fn plan(root: &'a Path, branch: &'a str) -> Result<Self> {
        let plan = Self::read(root, branch)?;
        let expected = local_ref(branch);
        for source in &plan.sources {
            match source {
                FetchSource::Requested(name) if name == &expected => (),
                FetchSource::Requested(name) => verify_short_source(root, name, &expected)?,
                FetchSource::Separate(name) => require_distinct_source(root, name, &expected)?,
            }
        }
        Ok(plan)
    }

    fn origin(self, tip: String) -> Source {
        Source::Origin {
            tip,
            sources: self.sources,
        }
    }

    fn read(root: &'a Path, branch: &'a str) -> Result<Self> {
        let destination = origin_ref(branch);
        reject_symbolic_destination(root, &destination)?;
        let expected = local_ref(branch);
        let specs = optional(
            root,
            &["config", "--null", "--get-all", "remote.origin.fetch"],
        )?;
        let mut sources = BTreeSet::new();
        let mut upstream = Upstream::Unmapped;
        for spec in specs.iter().flat_map(|value| value.split_terminator('\0')) {
            if let Some(excluded) = spec.strip_prefix('^') {
                ensure!(
                    map_ref(excluded, &expected).is_none(),
                    "remote.origin.fetch excludes {expected}"
                );
                continue;
            }
            let Some((source, target)) = spec.strip_prefix('+').unwrap_or(spec).split_once(':')
            else {
                continue;
            };
            if let Some(part) = branch_match(source, &expected) {
                let expanded = target.replacen('*', part, 1);
                if matches!(upstream, Upstream::Unmapped) && map_ref(source, &expected).is_some() {
                    upstream = if expanded.is_empty() {
                        Upstream::EmptyDestination
                    } else {
                        Upstream::Ref(expanded.clone())
                    };
                }
                if target.is_empty() {
                    continue;
                }
                if remote_destination(&expanded) != remote_destination(&destination) {
                    if source.starts_with("refs/") && map_ref(source, &expected).is_none() {
                        sources.insert(FetchSource::Separate(source.to_owned()));
                        continue;
                    }
                    bail!(
                        "remote.origin.fetch maps {expected} to a different destination; expected {destination}"
                    );
                }
            }
            for name in [destination.as_str(), remote_destination(&destination)] {
                if let Some(part) = map_ref(target, name) {
                    ensure!(
                        branch_match(source, &expected) == Some(part),
                        "remote.origin.fetch maps a different source to {destination}; expected {expected}"
                    );
                    sources.insert(FetchSource::Requested(source.replacen('*', part, 1)));
                }
            }
        }
        if !sources
            .iter()
            .any(|source| matches!(source, FetchSource::Requested(_)))
        {
            return Err(upstream.missing_mapping(root, branch));
        }
        Ok(Self {
            root,
            branch,
            sources,
            destination,
            upstream,
        })
    }

    fn require_tracking(&self) -> Result<()> {
        let expected = local_ref(self.branch);
        let destination = &self.destination;
        let qualify = "Keep any wildcard and use fully qualified names on both sides.";
        match &self.upstream {
            Upstream::Ref(name) if name == destination => Ok(()),
            Upstream::EmptyDestination => bail!(
                "remote.origin.fetch has an empty destination for {expected}. Move the tracking mapping before the first matching entry with an empty destination so Git can resolve the upstream. {qualify}"
            ),
            Upstream::Unmapped | Upstream::Ref(_) => bail!(
                "Cannot set up tracking for '{}'. Edit the existing remote.origin.fetch mapping. {qualify} For this branch the mapping should expand to {expected}:{destination}. A short source can break git push and a short destination can make git status report a missing upstream.",
                self.branch
            ),
        }
    }

    fn execute(&self, log: &crate::Logger) -> Result<String, FetchError> {
        log.step(format!("Fetching origin/{} …", self.branch));
        let before =
            ref_commit(self.root, &self.destination).map_err(FetchError::LocalFallbackForbidden)?;
        // Git can expand even refs/heads/topic to refs/heads/refs/heads/topic.
        // Fetch objects only. Never publish a tip on the strength of that match.
        super::network(
            self.root,
            &[
                "fetch",
                "--refmap=",
                "--no-tags",
                "origin",
                "--",
                &local_ref(self.branch),
            ],
        )
        .map_err(FetchError::LocalFallbackAllowed)?;
        self.publish_verified_tip(before.as_deref())
            .map_err(FetchError::LocalFallbackForbidden)
    }

    fn publish_verified_tip(&self, before: Option<&str>) -> Result<String> {
        let branch = self.branch;
        let tip = origin_head(self.root, branch)
            .with_context(|| format!("Cannot verify origin/{branch} after fetching"))?
            .with_context(|| format!("Origin no longer advertises {}", local_ref(branch)))?;
        ensure!(
            commit(self.root, &tip)?.as_ref() == Some(&tip),
            "Cannot verify commit {tip} for origin/{branch} after fetching. The branch may have changed; retry."
        );
        reject_symbolic_destination(self.root, &self.destination)?;
        crate::check_interrupted()?;
        if before != Some(tip.as_str()) {
            super::interruptible_output(super::command(self.root).args([
                "update-ref",
                "--no-deref",
                "-m",
                "worktree-add: fetch",
                &self.destination,
                &tip,
                before.unwrap_or(""),
            ]))
            .with_context(|| format!("Cannot update {} after fetching", self.destination))?;
            crate::check_interrupted()?;
        }
        ensure!(
            ref_commit(self.root, &self.destination)?.as_ref() == Some(&tip),
            "Remote-tracking ref {} is missing or changed after fetching",
            self.destination
        );
        Ok(tip)
    }
}

fn advertised_refs(bytes: &[u8]) -> impl Iterator<Item = Result<(&str, &[u8])>> {
    bytes
        .split(|&byte| byte == b'\n')
        .filter(|record| !record.is_empty())
        .map(|record| {
            let record = record.strip_suffix(b"\r").unwrap_or(record);
            let mut fields = record.splitn(2, |&byte| byte == b'\t');
            let oid = fields.next().unwrap_or_default();
            let name = fields
                .next()
                .filter(|name| !name.is_empty())
                .context("Invalid git ls-remote response")?;
            ensure!(
                !oid.is_empty() && oid.iter().all(u8::is_ascii_hexdigit),
                "Invalid git ls-remote object ID for {}",
                String::from_utf8_lossy(name)
            );
            Ok((std::str::from_utf8(oid)?, name))
        })
}

fn origin_head(root: &Path, branch: &str) -> Result<Option<String>> {
    let reference = local_ref(branch);
    let bytes = super::network(root, &["ls-remote", "--heads", "origin", &reference])?;
    for record in advertised_refs(&bytes) {
        let (oid, name) = record?;
        // ls-remote patterns match refname suffixes, even if they start with refs/heads/.
        if name == reference.as_bytes() {
            return Ok(Some(oid.to_owned()));
        }
    }
    Ok(None)
}

fn reject_symbolic_destination(root: &Path, destination: &str) -> Result<()> {
    ensure!(
        optional(root, &["symbolic-ref", "--quiet", destination])?.is_none(),
        "Refusing symbolic fetch destination '{destination}'"
    );
    Ok(())
}

// Even a full source may expand to a doubled branch name if its exact ref is missing.
fn require_distinct_source(root: &Path, source: &str, expected: &str) -> Result<()> {
    let advertised = super::network(root, &["ls-remote", "--refs", "--", "origin", source])?;
    for record in advertised_refs(&advertised) {
        if record?.1 == source.as_bytes() {
            return Ok(());
        }
    }
    bail!(
        "Origin does not advertise {source}; remote.origin.fetch may map {expected} to a different destination"
    )
}
fn verify_short_source(root: &Path, source: &str, expected: &str) -> Result<()> {
    let remote_head = format!("refs/remotes/{source}/HEAD");
    let advertised = super::network(root, &["ls-remote", "--", "origin", source, &remote_head])?;
    let alternatives = [
        source.to_owned(),
        format!("refs/{source}"),
        format!("refs/tags/{source}"),
        format!("refs/heads/{source}"),
        format!("refs/remotes/{source}"),
        remote_head,
    ];
    let mut found = false;
    for record in advertised_refs(&advertised) {
        let (_, reference) = record?;
        if reference == expected.as_bytes() {
            found = true;
        } else {
            ensure!(
                !alternatives.iter().any(|name| reference == name.as_bytes()),
                "Ambiguous short fetch source '{source}'; use {expected} in remote.origin.fetch"
            );
        }
    }
    ensure!(found, "Origin no longer advertises {expected}");
    Ok(())
}
