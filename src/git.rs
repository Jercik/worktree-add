mod availability;
mod config;
mod destination_dir;
mod discovery;
mod guarded_refs;
mod identity;
mod lock;
mod registration;
mod replacement;
mod source;
mod transaction;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail, ensure};

use crate::Logger;
use discovery::Worktrees;
use registration::Registration;
use source::Source;

pub struct WorktreePlan<'log> {
    log: &'log Logger,
    root: PathBuf,
    destination: PathBuf,
    branch: String,
    source: Source,
    tracking: config::PendingTracking,
    existing: Option<replacement::ExistingDestination>,
}

impl<'log> WorktreePlan<'log> {
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn destination(&self) -> &Path {
        &self.destination
    }
    pub fn logger(&self) -> &Logger {
        self.log
    }

    pub fn prepare(
        cwd: &Path,
        raw_branch: &str,
        offline: bool,
        allow_stale: bool,
        log: &'log Logger,
    ) -> Result<Self> {
        let (root, branch) = checked_branch(cwd, raw_branch)?;
        if log.dry_run && has_promisor(&root)? {
            run(&root, &["--no-lazy-fetch","--version"]).context("Cannot preview a partial clone without Git support for --no-lazy-fetch. Update Git and retry.")?;
        }
        // Pin the destination before a remote lookup can give another process time to replace it.
        let (destination, existing) = replacement::inspect_destination(&root, branch)?;
        let source = Source::resolve(&root, branch, offline, allow_stale, log)?;
        let plan = Self {
            tracking: config::PendingTracking::capture(&root, branch, &source)?,
            log,
            root,
            branch: branch.into(),
            destination,
            existing,
            source,
        };
        plan.check_ref_storage()?;
        Ok(plan)
    }
}

fn has_promisor(root: &Path) -> Result<bool> {
    if optional(
        root,
        &[
            "config",
            "--name-only",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.partialclonefilter)$",
        ],
    )?
    .is_some()
    {
        return Ok(true);
    }
    let Some(entries) = optional(
        root,
        &[
            "config",
            "--null",
            "--bool",
            "--get-regexp",
            r"^remote\..*\.promisor$",
        ],
    )?
    else {
        return Ok(false);
    };
    // Git keeps a promisor added by an earlier true entry even if a later entry says false.
    for entry in entries.split_terminator('\0') {
        match entry.rsplit_once('\n') {
            Some((_, "true")) => return Ok(true),
            Some((_, "false")) => {}
            _ => bail!("Cannot determine whether a Git remote supplies missing objects."),
        }
    }
    Ok(false)
}

fn checked_branch<'a>(cwd: &Path, raw_branch: &'a str) -> Result<(PathBuf, &'a str)> {
    let branch = normalize(raw_branch);
    ensure!(
        !branch.is_empty(),
        "Branch name is empty.\nExamples: `feature/foo`, `origin/feature/foo`, `refs/heads/feature/foo`.\nNote: `origin/` without a branch name is not valid."
    );
    let root = path_output(cwd, &["rev-parse", "--show-toplevel"])?;
    let checked = run(&root, &["check-ref-format", "--branch", branch])?;
    ensure!(checked == branch, "Invalid branch name: {branch}");
    Ok((root, branch))
}

fn normalize(input: &str) -> &str {
    let name = input.trim_ascii();
    [
        "refs/heads/",
        "refs/remotes/origin/",
        "remotes/origin/",
        "origin/",
    ]
    .iter()
    .find_map(|prefix| name.strip_prefix(prefix))
    .unwrap_or(name)
}

pub fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    cmd
}

pub(crate) fn command_without_lazy_fetch(cwd: &Path) -> Command {
    let mut git = command(cwd);
    git.env("GIT_NO_LAZY_FETCH", "1");
    git
}

fn check_output(output: Output, operation: &str) -> Result<Vec<u8>> {
    if !output.status.success() {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        bail!(
            "git {operation} failed ({}): {}",
            output.status,
            diagnostic.trim_end()
        );
    }
    Ok(output.stdout)
}

fn arguments(command: &Command) -> String {
    command
        .get_args()
        .map(OsStr::to_string_lossy)
        .collect::<Vec<_>>()
        .join(" ")
}

fn operation(command: &Command) -> String {
    let mut args = command.get_args();
    let name = loop {
        match args.next() {
            Some(arg) if arg == "-c" => {
                args.next();
            }
            Some(arg) if arg.as_encoded_bytes().starts_with(b"--git-dir=") => continue,
            Some(arg) => break arg.to_string_lossy(),
            None => break "command".into(),
        }
    };
    if matches!(name.as_ref(), "worktree" | "hook")
        && let Some(subcommand) = args.next()
    {
        return format!("{name} {}", subcommand.to_string_lossy());
    }
    name.into_owned()
}

fn checked_command(command: &Command, output: Result<Output>) -> Result<Vec<u8>> {
    check_output(output.context("Could not run git")?, &operation(command))
}

pub(crate) fn interruptible_output(command: &mut Command) -> Result<Vec<u8>> {
    let result = crate::process::output(command);
    checked_command(command, result)
}

pub(crate) fn protected_git_output(command: &mut Command) -> Result<Vec<u8>> {
    let result = crate::process::protected_output(command);
    checked_command(command, result)
}

fn raw<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<Output> {
    crate::process::protected_output(command_without_lazy_fetch(cwd).args(args))
        .context("Could not run git")
}

pub(crate) fn run(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = protected_git_output(command_without_lazy_fetch(cwd).args(args))?;
    Ok(String::from_utf8(output)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

fn optional_bytes(git: &mut Command) -> Result<Option<Vec<u8>>> {
    let output = crate::process::protected_output(git).context("Could not run git")?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    check_output(output, &operation(git)).map(Some)
}

fn optional(cwd: &Path, args: &[&str]) -> Result<Option<String>> {
    let Some(bytes) = optional_bytes(command_without_lazy_fetch(cwd).args(args))? else {
        return Ok(None);
    };
    Ok(Some(
        String::from_utf8(bytes)?
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
    ))
}

fn ref_commit(cwd: &Path, name: &str) -> Result<Option<String>> {
    if optional(cwd, &["show-ref", "--verify", "--quiet", "--", name])?.is_none() {
        return Ok(None);
    }
    let tip = run(cwd, &["show-ref", "--verify", "--hash", "--", name])?;
    ensure!(
        run(cwd, &["cat-file", "-t", &tip])? == "commit",
        "Reference '{name}' does not point to a commit"
    );
    Ok(Some(tip))
}

fn commit(cwd: &Path, rev: &str) -> Result<Option<String>> {
    optional(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
}

fn os_string(bytes: &[u8]) -> Result<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(OsStr::from_bytes(bytes).to_owned())
    }
    #[cfg(not(unix))]
    {
        Ok(std::str::from_utf8(bytes)?.into())
    }
}

pub(crate) fn path_output<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<PathBuf> {
    let output = protected_git_output(command_without_lazy_fetch(cwd).args(args))?;
    Ok(git_line(&output)?.into())
}

fn git_line(bytes: &[u8]) -> Result<OsString> {
    let path = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    #[cfg(windows)]
    let path = path.strip_suffix(b"\r").unwrap_or(path);
    os_string(path)
}

fn network(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    crate::check_interrupted()?;
    let output = interruptible_output(command(cwd).args(args));
    crate::check_interrupted()?;
    output
}

fn origin_ref(branch: &str) -> String {
    format!("refs/remotes/origin/{branch}")
}
fn local_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

#[derive(PartialEq, Eq)]
struct SymbolicHead(OsString);

impl SymbolicHead {
    fn read(root: &Path) -> Result<Option<Self>> {
        Self::query(&mut command(root))
    }

    fn at_registration(path: &Path) -> Result<Option<Self>> {
        Self::query(command(path).arg("--git-dir=."))
    }

    fn query(git: &mut Command) -> Result<Option<Self>> {
        optional_bytes(git.args(["symbolic-ref", "--quiet", "HEAD"]))?
            .as_deref()
            .map(Self::parse)
            .transpose()
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        let name = git_line(bytes)?;
        ensure!(
            bytes.ends_with(b"\n")
                && !name.is_empty()
                && !name.as_encoded_bytes().iter().any(u8::is_ascii_control),
            "Expected one complete symbolic HEAD name"
        );
        Ok(Self(name))
    }

    fn full_name(&self) -> &OsStr {
        &self.0
    }

    fn into_full_name(self) -> OsString {
        self.0
    }

    fn local_branch(&self) -> Result<&str> {
        self.full_name()
            .to_str()
            .context("The current branch name is not UTF-8")?
            .strip_prefix("refs/heads/")
            .context("HEAD does not point to a local branch")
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
    let bytes = network(root, &["ls-remote", "--heads", "origin", &reference])?;
    for record in advertised_refs(&bytes) {
        let (oid, name) = record?;
        // ls-remote patterns match refname suffixes, even if they start with refs/heads/.
        if name == reference.as_bytes() {
            return Ok(Some(oid.to_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbolic_heads_require_one_complete_nonempty_name() {
        for bytes in [
            b"\n".as_slice(),
            b"refs/heads/topic",
            b"refs/heads/topic\nextra\n",
            b"refs/heads/to\0pic\n",
        ] {
            assert!(SymbolicHead::parse(bytes).is_err(), "{bytes:?}");
        }
        assert_eq!(
            SymbolicHead::parse(b"refs/heads/topic\n")
                .unwrap()
                .full_name(),
            "refs/heads/topic"
        );
    }

    #[test]
    fn cancellation_policy_does_not_change_the_git_failure_message() {
        let cwd = tempfile::tempdir().unwrap();
        let mut git = command(cwd.path());
        git.args(["-c", "core.hooksPath=unused", "update-index", "--refresh"]);
        let interruptible = interruptible_output(&mut git).unwrap_err().to_string();
        let uninterrupted = protected_git_output(&mut git).unwrap_err().to_string();
        assert_eq!(interruptible, uninterrupted);
        assert!(uninterrupted.starts_with("git update-index failed ("));
    }
}
