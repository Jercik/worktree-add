mod apps;
mod destination;
mod failure;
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
    after_help = "Examples:\n  worktree-add feature/login-form\n  worktree-add feature/api --app code\n  WORKTREE_ADD_APP=ghostty,code worktree-add feature/new-branch --open\n\nApp names must be trusted and cannot contain arguments. To suppress --open, use --app \"\" without any named --app options.\nRequires Git 2.18 or newer. Project setup also needs a package manager when package.json is present at the new worktree root."
)]
struct Options {
    /// Branch name for the worktree
    branch: String,
    /// Open the worktree in an app (repeatable). The next argument counts as the name even if it looks like a flag. Put --dry-run before --app when previewing
    #[arg(short, long, allow_hyphen_values = true, value_name = "NAME")]
    app: Vec<String>,
    /// Open using WORKTREE_ADD_APP or the OS default handler
    #[arg(short, long)]
    open: bool,
    /// Allow a new branch from HEAD without a freshness check if the branch is missing locally and the query for that branch on origin fails. This still contacts origin and does not bypass fetch failures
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
    #[arg(short, long, help = concat!(
        "Before using --yes:\n",
        "- Use Git 2.27 or newer with files ref storage.\n",
        "- Preview with --dry-run. Different branches can share a destination.\n",
        "- Check for worktrees of other repositories at or inside it.\n",
        "  Their locks won’t prevent replacement.\n",
        "- Back up any linked worktree’s staged changes outside the destination.\n",
        "\n",
        "This flag moves the destination to trash without prompting.\n",
        "A linked worktree’s registration and index go to trash as a\n",
        "separate item only if registered with this repository."
    ))]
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

type Step<'a> = &'a dyn Fn() -> Result<()>;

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
    if !destination::clear(&plan, options.yes, options.interactive)? {
        return check_interrupted();
    }
    let copy = || {
        if options.no_copy {
            log.skipped("copying untracked and ignored local files (--no-copy).")
        } else {
            files::copy_untracked_files(plan.root(), plan.destination(), log)
        }
    };
    let setup = || {
        if options.no_setup {
            log.skipped(
                "project setup (--no-setup): dependency installation and Next.js type generation.",
            )
        } else {
            project::setup(plan.destination(), log)
        }
    };
    let launch = apps::launch_step(plan.destination(), &options.app, options.open, log);
    let steps: [Step<'_>; 2] = [&copy, &setup];
    plan.create(
        steps
            .into_iter()
            .chain(launch.as_ref().map(|step| step as Step<'_>)),
    )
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
    if let Some((signal, code)) = process::interruption() {
        if let Err(error) = &result {
            process::report_interrupted(error);
        }
        log.warn(format!("Received {signal}. Aborting."));
        return ExitCode::from(code);
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            write_diagnostic(format_args!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}
