mod apps;
mod destination;
mod files;
mod git;
mod logger;
mod process;
mod project;

use std::io::{self, Write};
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, error::ErrorKind};
use logger::{Logger, write_diagnostic};
use process::{check_interrupted, interrupted};

#[derive(Parser)]
#[command(
    name = "worktree-add",
    args_override_self = true,
    about,
    version,
    after_help = "Examples:\n  worktree-add feature/login-form\n  worktree-add feature/api --app code\n  WORKTREE_ADD_APP=ghostty,code worktree-add feature/new-branch --open\n\nApp names must be trusted and cannot contain arguments. To suppress --open, use --app \"\" without any named --app options.\nRequires Git; project setup also needs a package manager when package.json is present at the new worktree root."
)]
struct Options {
    /// Branch name for the worktree
    branch: String,
    /// Open the worktree in an app (repeatable)
    #[arg(short, long, allow_hyphen_values = true, value_name = "NAME")]
    app: Vec<String>,
    /// Open using WORKTREE_ADD_APP or the OS default handler
    #[arg(short, long)]
    open: bool,
    /// Allow a new branch from HEAD without a freshness check if the branch is missing locally and the origin query fails. This still contacts origin and does not bypass fetch failures
    #[arg(long)]
    offline: bool,
    /// Skip checking whether the current branch is behind origin when creating a branch from HEAD
    #[arg(long)]
    allow_stale: bool,
    /// Skip copying untracked and ignored local files
    #[arg(long)]
    no_copy: bool,
    /// Skip dependency installation and Next.js type generation
    #[arg(long)]
    no_setup: bool,
    /// Approve moving an existing destination to trash without prompting. For a linked worktree, you must first back up its staged changes outside that worktree because Git may prune its index
    #[arg(short, long)]
    yes: bool,
    /// Preview the operation without making changes
    #[arg(long)]
    dry_run: bool,
    /// Allow confirmation prompts (requires terminal stdin and CI mode off)
    #[arg(long)]
    interactive: bool,
    /// Show progress on stderr
    #[arg(long)]
    verbose: bool,
}

fn run(options: Options, log: &Logger) -> Result<()> {
    process::install_handler()?;
    let plan = git::WorktreePlan::prepare(
        &std::env::current_dir()?,
        &options.branch,
        options.offline,
        options.allow_stale,
        log,
    )?;
    check_interrupted()?;
    if !destination::clear(&plan, options.yes, options.interactive, log)? {
        return check_interrupted();
    }
    plan.create(log, || {
        check_interrupted()?;
        if options.no_copy {
            log.skipped("copying untracked and ignored local files (--no-copy).")?;
        } else {
            files::copy_untracked_files(&plan.root, &plan.destination, log)?;
        }
        check_interrupted()?;
        if options.no_setup {
            log.skipped(
                "project setup (--no-setup): dependency installation and Next.js type generation.",
            )?;
        } else {
            project::setup(&plan.destination, log)?;
        }
        check_interrupted()?;
        apps::open(&plan.destination, &options.app, options.open, log)?;
        check_interrupted()
    })
}

fn write_stdout(message: std::fmt::Arguments<'_>) -> io::Result<()> {
    #[cfg(unix)]
    let stdout = {
        use std::os::fd::AsFd;
        std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?)
    };
    #[cfg(not(unix))]
    let stdout = io::stdout().lock();
    let mut output = anstream::AutoStream::auto(stdout);
    output.write_fmt(message)?;
    output.flush()
}

fn stdout_status(message: std::fmt::Arguments<'_>) -> ExitCode {
    match write_stdout(message) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(141),
        Err(error) => {
            write_diagnostic(format_args!("Could not write to stdout: {error}"));
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let options = match Options::try_parse() {
        Ok(options) => options,
        Err(error) if error.kind() == ErrorKind::DisplayVersion => {
            return stdout_status(format_args!("{}\n", env!("CARGO_PKG_VERSION")));
        }
        Err(error) if error.use_stderr() => {
            if let Err(failure) = error.print() {
                write_diagnostic(format_args!("Could not show the usage error: {failure}"));
            }
            return ExitCode::FAILURE;
        }
        Err(help) => return stdout_status(format_args!("{}", help.render().ansi())),
    };
    let log = Logger::new(options.verbose, options.dry_run);
    let result = run(options, &log);
    if interrupted() {
        log.warn("Received SIGINT. Aborting.");
        return ExitCode::from(130);
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            write_diagnostic(format_args!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}
