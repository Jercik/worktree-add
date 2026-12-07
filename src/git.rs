mod config;
mod discovery;
mod source;
mod transaction;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::Logger;
use discovery::Worktrees;
use source::Source;

pub struct WorktreePlan {
    pub root: PathBuf,
    pub destination: PathBuf,
    pub branch: String,
    source: Source,
}

impl WorktreePlan {
    pub fn prepare(
        cwd: &Path,
        raw_branch: &str,
        offline: bool,
        allow_stale: bool,
        log: &Logger,
    ) -> Result<Self> {
        let branch = normalize(raw_branch);
        ensure!(
            !branch.is_empty(),
            "Branch name is empty.\nExamples: `feature/foo`, `origin/feature/foo`, `refs/heads/feature/foo`.\nNote: `origin/` without a branch name is not valid."
        );
        let root = path_output(cwd, &["rev-parse", "--show-toplevel"])?;
        let checked = run(&root, &["check-ref-format", "--branch", branch])?;
        ensure!(checked == branch, "Invalid branch name: {branch}");
        let worktrees = Worktrees::read(&root)?;
        worktrees.ensure_available(branch)?;
        let destination = worktrees.destination(&root, branch)?;
        let source = Source::resolve(&root, branch, offline, allow_stale, log)?;
        Ok(Self {
            root,
            branch: branch.into(),
            destination,
            source,
        })
    }
}

pub fn registered_worktree(root: &Path, path: &Path) -> Result<bool> {
    Ok(Worktrees::read(root)?.contains(path))
}

fn normalize(input: &str) -> &str {
    let name = input.trim();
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

pub(crate) fn check_output(output: Output, operation: &str) -> Result<Vec<u8>> {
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

fn raw<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<Output> {
    command(cwd)
        .args(args)
        .output()
        .context("Could not run git")
}

pub(crate) fn bytes<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<Vec<u8>> {
    check_output(raw(cwd, args)?, &args[0].as_ref().to_string_lossy())
}

fn run(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = bytes(cwd, args)?;
    Ok(String::from_utf8(output)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

fn optional(cwd: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = raw(cwd, args)?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8(check_output(output, args[0])?)?
            .trim_end()
            .to_owned(),
    ))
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

fn path_output<S: AsRef<OsStr>>(cwd: &Path, args: &[S]) -> Result<PathBuf> {
    let output = bytes(cwd, args)?;
    let path = output.strip_suffix(b"\n").unwrap_or(&output);
    #[cfg(windows)]
    let path = path.strip_suffix(b"\r").unwrap_or(path);
    Ok(PathBuf::from(os_string(path)?))
}

fn network(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    crate::check_interrupted()?;
    let output = crate::process::output(command(cwd).args(args)).context("Could not run git")?;
    crate::check_interrupted()?;
    check_output(output, args[0])
}

fn origin_ref(branch: &str) -> String {
    format!("refs/remotes/origin/{branch}")
}
fn local_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

fn origin_head(root: &Path, branch: &str) -> Result<Option<String>> {
    let reference = local_ref(branch);
    let bytes = network(root, &["ls-remote", "--heads", "origin", &reference])?;
    for record in bytes
        .split(|&b| b == b'\n')
        .filter(|record| !record.is_empty())
    {
        let record = record.strip_suffix(b"\r").unwrap_or(record);
        let mut fields = record.splitn(2, |&b| b == b'\t');
        let oid = fields.next().unwrap_or_default();
        let name = fields
            .next()
            .ok_or_else(|| anyhow!("Invalid git ls-remote response for {reference}"))?;
        // ls-remote patterns match refname suffixes, even if they start with refs/heads/.
        if name == reference.as_bytes() {
            ensure!(
                !oid.is_empty() && oid.iter().all(u8::is_ascii_hexdigit),
                "Invalid git ls-remote object ID for {reference}"
            );
            return Ok(Some(std::str::from_utf8(oid)?.to_owned()));
        }
    }
    Ok(None)
}

fn fetch(root: &Path, branch: &str, log: &Logger) -> Result<()> {
    log.step(format!("Fetching origin/{branch} …"));
    let refspec = format!("+{}:{}", local_ref(branch), origin_ref(branch));
    network(root, &["fetch", "origin", "--", &refspec])?;
    Ok(())
}
