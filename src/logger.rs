use std::io::IsTerminal;

pub struct Logger {
    pub dry_run: bool,
    verbose: bool,
    decorate: bool,
}

impl Logger {
    pub fn new(verbose: bool, dry_run: bool) -> Self {
        Self {
            verbose,
            dry_run,
            decorate: std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    fn emit(&self, prefix: &str, message: impl AsRef<str>) {
        let preview = if self.dry_run { "DRY RUN: " } else { "" };
        eprintln!("{preview}{prefix}{}", message.as_ref());
    }

    pub fn step(&self, message: impl AsRef<str>) {
        if self.verbose || self.dry_run {
            self.emit(if self.decorate { "➤ " } else { "" }, message);
        }
    }

    pub fn detail(&self, message: impl AsRef<str>) {
        if self.verbose || self.dry_run {
            self.emit(if self.decorate { "  • " } else { "  - " }, message);
        }
    }

    pub fn success(&self, message: impl AsRef<str>) {
        if self.verbose {
            self.emit(if self.decorate { "✓ " } else { "" }, message);
        }
    }

    pub fn warn(&self, message: impl AsRef<str>) {
        let prefix = if self.decorate { "⚠ " } else { "Warning: " };
        eprintln!("{prefix}{}", message.as_ref());
    }

    pub fn skipped(&self, operation: &str) {
        if self.dry_run {
            self.step(format!("Would skip {operation}"));
        } else {
            eprintln!("Skipping {operation}");
        }
    }
}
