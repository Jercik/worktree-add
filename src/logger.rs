use anyhow::{Context, Result};
use std::fmt;
use std::io::{self, IsTerminal, Write};

pub fn write_diagnostic(message: fmt::Arguments<'_>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a failed stderr write leaves nowhere to report it, and must not stop cleanup or Ctrl-C"
    )]
    let _ = writeln!(io::stderr().lock(), "{message}");
}

pub struct Logger {
    pub dry_run: bool,
    verbose: bool,
    decorate: bool,
    #[cfg(unix)]
    checked_stderr: std::sync::OnceLock<std::fs::File>,
}

impl Logger {
    pub fn new(verbose: bool, dry_run: bool) -> Self {
        Self {
            verbose,
            dry_run,
            #[cfg(unix)]
            checked_stderr: std::sync::OnceLock::new(),
            decorate: io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    fn step_prefix(&self) -> &'static str {
        if self.decorate { "➤ " } else { "" }
    }

    fn detail_prefix(&self) -> &'static str {
        if self.decorate { "  • " } else { "  - " }
    }

    fn warning_prefix(&self) -> &'static str {
        if self.decorate { "⚠ " } else { "Warning: " }
    }

    pub fn write_stderr(&self, message: fmt::Arguments<'_>) -> io::Result<()> {
        let stderr = io::stderr().lock();
        #[cfg(unix)]
        let mut output = {
            use std::os::fd::AsFd;
            match self.checked_stderr.get() {
                Some(file) => file,
                None => {
                    let file = std::fs::File::from(stderr.as_fd().try_clone_to_owned()?);
                    self.checked_stderr.get_or_init(|| file)
                }
            }
        };
        #[cfg(not(unix))]
        let mut output = stderr;
        output.write_fmt(message)?;
        output.flush()
    }

    fn preview_line(&self, prefix: &str, message: &str) -> Result<()> {
        self.write_stderr(format_args!("DRY RUN: {prefix}{message}\n"))
            .context("Could not display preview")
    }

    pub fn preview(&self, message: impl AsRef<str>) -> Result<()> {
        self.preview_line(self.step_prefix(), message.as_ref())
    }

    pub fn plan_detail(&self, message: impl AsRef<str>) -> Result<()> {
        if self.dry_run {
            self.preview_line(self.detail_prefix(), message.as_ref())
        } else {
            self.detail(message);
            Ok(())
        }
    }

    pub fn preview_warning(&self, message: &str) -> Result<()> {
        self.preview_line(self.warning_prefix(), &message.replace('\n', " "))
    }

    pub fn step(&self, message: impl AsRef<str>) {
        if self.verbose {
            write_diagnostic(format_args!("{}{}", self.step_prefix(), message.as_ref()));
        }
    }

    pub fn detail(&self, message: impl AsRef<str>) {
        if self.verbose {
            write_diagnostic(format_args!("{}{}", self.detail_prefix(), message.as_ref()));
        }
    }

    pub fn success(&self, message: impl AsRef<str>) {
        if self.verbose {
            let prefix = if self.decorate { "✓ " } else { "" };
            write_diagnostic(format_args!("{prefix}{}", message.as_ref()));
        }
    }

    pub fn warn(&self, message: impl AsRef<str>) {
        let prefix = self.warning_prefix();
        write_diagnostic(format_args!("{prefix}{}", message.as_ref()));
    }

    pub fn skipped(&self, operation: &str) -> Result<()> {
        if self.dry_run {
            self.preview(format!("Would skip {operation}"))?;
        } else {
            write_diagnostic(format_args!("Skipping {operation}"));
        }
        Ok(())
    }
}
