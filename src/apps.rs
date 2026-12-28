use std::{
    env,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::Result;
#[cfg(any(windows, target_os = "macos"))]
use anyhow::bail;

use serde_json::Value;

use crate::Logger;

#[derive(Debug, PartialEq)]
enum Target {
    Default,
    Apps(Vec<String>),
}

fn app_list<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut apps = Vec::new();
    for name in names {
        let name =
            name.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
        if !name.is_empty() && !apps.contains(&name) {
            apps.push(name);
        }
    }
    apps.into_iter().map(str::to_owned).collect()
}

fn target(options: &[String], environment: Option<&str>, open: bool) -> Option<Target> {
    let apps = app_list(options.iter().map(String::as_str));
    if !apps.is_empty() {
        return Some(Target::Apps(apps));
    }
    if !open || options.iter().any(String::is_empty) {
        return None;
    }
    let apps = app_list(environment.unwrap_or_default().split(','));
    if apps.is_empty() {
        Some(Target::Default)
    } else {
        Some(Target::Apps(apps))
    }
}

#[cfg(target_os = "macos")]
fn launch(directory: &Path, app: Option<&str>) -> Result<()> {
    let mut command = Command::new("open");
    if let Some(app) = app {
        command.args(["-a", app]);
    }
    launcher_status(command.arg(directory))
}

#[cfg(windows)]
fn launch(directory: &Path, app: Option<&str>) -> Result<()> {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command"]);
    command.env("WORKTREE_OPEN_DIRECTORY", directory);
    if let Some(app) = app {
        command.env("WORKTREE_OPEN_PROGRAM", app);
        command.arg(r#"$ErrorActionPreference = 'Stop'; Start-Process -FilePath $env:WORKTREE_OPEN_PROGRAM -ArgumentList ('"' + $env:WORKTREE_OPEN_DIRECTORY + '"')"#);
    } else {
        command.arg(
            "$ErrorActionPreference = 'Stop'; Start-Process -FilePath $env:WORKTREE_OPEN_DIRECTORY",
        );
    }
    launcher_status(&mut command)
}

#[cfg(any(windows, target_os = "macos"))]
fn launcher_status(command: &mut Command) -> Result<()> {
    let output = crate::process::output(command.stdin(Stdio::null()))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        if message.trim().is_empty() {
            bail!("launcher returned {}", output.status);
        }
        bail!("{}", message.trim());
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn launch(directory: &Path, app: Option<&str>) -> Result<()> {
    use std::os::unix::process::CommandExt;

    Command::new(app.unwrap_or("xdg-open"))
        .arg(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    Ok(())
}

fn quoted(value: &str) -> String {
    Value::String(value.to_owned()).to_string()
}

pub fn launch_step<'a>(
    destination: &'a Path,
    apps: &[String],
    open: bool,
    log: &'a Logger,
) -> Option<impl Fn() -> Result<()> + use<'a>> {
    let environment = env::var_os("WORKTREE_ADD_APP");
    let environment = environment.as_ref().map(|value| value.to_string_lossy());
    let selected = target(apps, environment.as_deref(), open)?;
    Some(move || open_selected(destination, &selected, log))
}

fn open_selected(destination: &Path, selected: &Target, log: &Logger) -> Result<()> {
    let path_label = quoted(&destination.to_string_lossy());
    let open_app = |app: Option<&str>| -> Result<()> {
        let app_label = app.map(quoted);
        if let (Some(name), Some(label)) = (app, &app_label)
            && name.chars().any(char::is_control)
        {
            log.warn(format!(
                "Skipping app {label}: contains control characters."
            ));
            return Ok(());
        }
        let label = app_label.as_ref().unwrap_or(&path_label);
        if log.dry_run {
            if app.is_some() {
                log.preview(format!("Would open {path_label} in {label}"))?;
            } else {
                log.preview(format!("Would open {path_label}"))?;
            }
            return Ok(());
        }
        log.step(format!("Opening {label} …"));
        if let Err(error) = launch(destination, app) {
            let argument_hint = if app.is_some_and(|name| {
                name.split_whitespace()
                    .skip(1)
                    .any(|word| word.starts_with('-') && word.len() > 1)
            }) {
                " Note: application arguments are not supported; pass only the application name (for example, \"code\" instead of \"code --wait\")."
            } else {
                ""
            };
            log.warn(format!("Failed to open {label}: {error}.{argument_hint}"));
        }
        Ok(())
    };
    match selected {
        Target::Default => open_app(None),
        Target::Apps(apps) => apps.iter().try_for_each(|app| open_app(Some(app))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_flags_win_and_keep_first_occurrence_without_splitting_arguments() {
        let apps = [" code -w ", "editor,other", "code -w", ""].map(String::from);
        assert_eq!(
            target(&apps, Some("ignored"), false),
            Some(Target::Apps(vec!["code -w".into(), "editor,other".into()]))
        );
    }

    #[test]
    fn env_is_used_only_with_open() {
        assert_eq!(target(&[], Some("a,b"), false), None);
        assert_eq!(
            target(&[], Some(" a,,b , a"), true),
            Some(Target::Apps(vec!["a".into(), "b".into()]))
        );
    }

    #[test]
    fn explicit_empty_flag_suppresses_open_but_spaces_do_not() {
        assert_eq!(target(&[String::new()], Some("editor"), true), None);
        assert!(
            launch_step(
                Path::new("."),
                &[String::new()],
                true,
                &Logger::new(false, true)
            )
            .is_none()
        );
        assert_eq!(
            target(&["  ".into()], Some("editor"), true),
            Some(Target::Apps(vec!["editor".into()]))
        );
        assert_eq!(target(&[], Some(", ,"), true), Some(Target::Default));
    }
}
