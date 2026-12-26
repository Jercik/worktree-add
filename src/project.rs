mod manager;

use std::{fs, io, path::Path};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use crate::{Logger, check_interrupted, process};
use manager::{CommandLine, detect};

fn execute(cwd: &Path, line: &CommandLine) -> Result<()> {
    let status =
        process::status(&mut line.command(cwd)).with_context(|| format!("Failed to run {line}"))?;
    check_interrupted()?;
    if !status.success() {
        match status.code() {
            Some(code) => bail!("Command \"{line}\" exited with code {code}."),
            None => bail!("Command \"{line}\" terminated unexpectedly ({status})."),
        }
    }
    Ok(())
}

fn project_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let meta = if meta.is_symlink() {
                fs::metadata(path).with_context(|| format!("Cannot resolve {}", path.display()))?
            } else {
                meta
            };
            ensure!(meta.is_file(), "Not a regular file: {}", path.display());
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("Cannot inspect {}", path.display())),
    }
}

fn read_manifest(cwd: &Path) -> Result<Option<Map<String, Value>>> {
    let path = cwd.join("package.json");
    if !project_file(&path)? {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("Cannot read {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .with_context(|| format!("Invalid manifest {}", path.display()))
}

fn is_next_app(cwd: &Path, pkg: &Map<String, Value>) -> Result<bool> {
    let next = ["dependencies", "devDependencies"]
        .into_iter()
        .filter_map(|section| pkg.get(section)?.get("next"))
        .find(|version| !version.is_null());
    if next.and_then(Value::as_str).is_none_or(str::is_empty) {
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
        log.preview("Would install dependencies if the new worktree has a package.json.")?;
        log.preview("Would run next typegen if the worktree root declares Next.js, has an app or pages directory at the root or under src/, and the installed CLI help command succeeds and lists typegen.")?;
        return Ok(());
    }
    let Some(manifest) = read_manifest(destination)? else {
        return Ok(());
    };
    let manager = detect(destination, &manifest)?;
    let install = manager.install(destination)?.command_line();
    check_interrupted()?;
    log.step(format!("Running {install} …"));
    execute(destination, &install)?;
    let Some(updated) = read_manifest(destination)? else {
        return Ok(());
    };
    if !is_next_app(destination, &updated)? {
        return Ok(());
    }
    log.step("Checking Next.js CLI typegen support …");
    let manager = detect(destination, &updated)?;
    let help = manager.next("--help");
    log.step(format!("Running {help} …"));
    let output = process::output(help.command(destination).stdin(std::process::Stdio::null()));
    check_interrupted()?;
    match output {
        Ok(output) if output.status.success() && offers_typegen(&output.stdout) => {
            let typegen = manager.next("typegen");
            log.step(format!("Running {typegen} …"));
            execute(destination, &typegen)?;
        }
        Ok(_) => log.warn(
            "Skipping next typegen: could not confirm support from the installed Next.js CLI.",
        ),
        Err(error) => log.warn(format!(
            "Skipping next typegen: could not run {help}: {error}."
        )),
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
        assert!(is_next_app(
            root.path(),
            &read_manifest(root.path())?.expect("fixture manifest")
        )?);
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
        assert!(!is_next_app(
            root.path(),
            &read_manifest(root.path())?.expect("fixture manifest")
        )?);
        Ok(())
    }

    #[test]
    fn route_directory_requires_a_next_dependency() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("package.json"), "{}")?;
        fs::create_dir(root.path().join("pages"))?;
        assert!(!is_next_app(
            root.path(),
            &read_manifest(root.path())?.expect("fixture manifest")
        )?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn manifest_link_must_resolve_to_a_file() -> Result<()> {
        let root = tempdir()?;
        let path = root.path().join("package.json");
        std::os::unix::fs::symlink("missing.json", &path)?;
        let error = read_manifest(root.path()).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("Cannot resolve {}", path.display())
        );
        fs::write(root.path().join("missing.json"), "{}")?;
        assert_eq!(read_manifest(root.path())?, Some(Map::new()));
        Ok(())
    }

    #[test]
    fn malformed_manifest_reports_a_parse_error() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("package.json"), "{")?;
        let error = read_manifest(root.path()).unwrap_err();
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
