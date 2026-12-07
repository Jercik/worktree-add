mod manager;

use std::{fs, io, path::Path, process::Command};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::{Logger, check_interrupted, process};
use manager::detect;

fn command(cwd: &Path, words: &[&str]) -> Command {
    let mut command = Command::new(words[0]);
    command.current_dir(cwd).args(&words[1..]);
    command
}

fn execute(cwd: &Path, words: &[&str]) -> Result<()> {
    let status = process::status(&mut command(cwd, words))
        .with_context(|| format!("Failed to run {}", words.join(" ")))?;
    check_interrupted()?;
    if !status.success() {
        let display = words.join(" ");
        match status.code() {
            Some(code) => bail!("Command \"{display}\" exited with code {code}."),
            None => bail!("Command \"{display}\" terminated unexpectedly ({status})."),
        }
    }
    Ok(())
}

fn is_next_app(cwd: &Path) -> Result<bool> {
    let path = cwd.join("package.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("Cannot read {}", path.display())),
    };
    let pkg: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid manifest {}", path.display()))?;
    let mut next = &pkg["dependencies"]["next"];
    if next.is_null() {
        next = &pkg["devDependencies"]["next"];
    }
    if next.as_str().is_none_or(str::is_empty) {
        return Ok(false);
    }
    for route in ["app", "pages", "src/app", "src/pages"] {
        let path = cwd.join(route);
        match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => return Ok(true),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect {}", path.display()));
            }
        }
    }
    Ok(false)
}

fn offers_typegen(help: &[u8]) -> bool {
    String::from_utf8_lossy(help)
        .lines()
        .any(|line| line.trim_start().starts_with("typegen "))
}

pub fn setup(destination: &Path, log: &Logger) -> Result<()> {
    if log.dry_run {
        log.step("Would install dependencies if the new worktree has a package.json.");
        log.step("Would run next typegen for a Next.js app if its installed CLI supports it.");
        return Ok(());
    }
    if !destination.join("package.json").try_exists()? {
        return Ok(());
    }

    let manager = detect(destination)?;
    let install = manager.install(destination);
    check_interrupted()?;
    log.step(format!("Running {} …", install.join(" ")));
    execute(destination, install)?;
    if !is_next_app(destination)? {
        return Ok(());
    }
    log.step("Checking Next.js CLI typegen support …");
    let manager = detect(destination)?;
    let help = manager.next("--help");
    log.step(format!("Running {} …", help.join(" ")));
    let output = process::output(command(destination, &help).stdin(std::process::Stdio::null()));
    check_interrupted()?;
    if output.is_ok_and(|output| output.status.success() && offers_typegen(&output.stdout)) {
        let typegen = manager.next("typegen");
        log.step(format!("Running {} …", typegen.join(" ")));
        execute(destination, &typegen)?;
    } else {
        log.warn(
            "Skipping next typegen: could not confirm support from the installed Next.js CLI.",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn recognizes_a_dev_dependency_and_src_pages() -> Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("package.json"),
            r#"{"devDependencies":{"next":"16"}}"#,
        )?;
        fs::create_dir_all(root.path().join("src/pages"))?;
        assert!(is_next_app(root.path())?);
        Ok(())
    }

    #[test]
    fn route_name_files_and_workspace_app_do_not_make_root_a_next_app() -> Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("package.json"),
            r#"{"dependencies":{"next":"16"}}"#,
        )?;
        fs::create_dir_all(root.path().join("apps/site/app"))?;
        fs::write(root.path().join("src"), "not a directory")?;
        fs::write(root.path().join("app"), "not a directory")?;
        assert!(!is_next_app(root.path())?);
        Ok(())
    }

    #[test]
    fn route_directory_requires_a_next_dependency() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("package.json"), "{}")?;
        fs::create_dir(root.path().join("pages"))?;
        assert!(!is_next_app(root.path())?);
        Ok(())
    }

    #[test]
    fn malformed_manifest_reports_a_parse_error() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("package.json"), "{")?;
        let error = is_next_app(root.path()).unwrap_err();
        assert!(error.downcast_ref::<serde_json::Error>().is_some());
        Ok(())
    }

    #[test]
    fn requires_a_command_entry_not_a_mention_of_typegen() {
        assert!(!offers_typegen(
            b"Options:\n  --skip-typegen  Skip typegen\n"
        ));
        assert!(offers_typegen(
            b"Commands:\n   typegen [directory]   Generate types\n"
        ));
    }
}
