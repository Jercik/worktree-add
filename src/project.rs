mod manager;

use std::{fs, io, path::Path};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use crate::{Logger, check_interrupted, process};
use manager::CommandLine;

const NEXT_PRIMARY: &str = "dependencies";
const NEXT_FALLBACK: &str = "devDependencies";
const NEXT_ROUTES: [&str; 4] = ["app", "pages", "src/app", "src/pages"];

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

struct Project<'a> {
    root: &'a Path,
    manifest: Map<String, Value>,
}

impl<'a> Project<'a> {
    fn load(root: &'a Path) -> Result<Option<Self>> {
        Ok(read_manifest(root)?.map(|manifest| Self { root, manifest }))
    }

    fn preview_setup(log: &Logger) -> Result<()> {
        log.preview(
            "Would install dependencies if the new worktree’s root package.json parses as a JSON object and the detected package manager is supported. A missing file skips setup. A read or parse error stops the run. With a root manifest, setup stops if the root or a checked ancestor contains rush.json or detection reports Rush. In that case, pass --no-setup and run rush install in the new worktree.",
        )?;
        log.preview("Would run next typegen if all checks pass after installation:")?;
        log.plan_detail(format!(
            "The root package.json declares next as a nonempty string in {NEXT_PRIMARY} or {NEXT_FALLBACK}. The tool checks {NEXT_FALLBACK} only if {NEXT_PRIMARY}.next is missing or null."
        ))?;
        log.plan_detail(format!(
            "At least one of these directories exists in the new worktree: {}.",
            NEXT_ROUTES.join(", ")
        ))?;
        log.plan_detail("The installed Next.js CLI help command succeeds and lists typegen.")
    }

    fn is_next_app(&self) -> Result<bool> {
        let version = |section: &str| self.manifest.get(section)?.get("next");
        let next = version(NEXT_PRIMARY)
            .filter(|value| !value.is_null())
            .or_else(|| version(NEXT_FALLBACK));
        if next.and_then(Value::as_str).is_none_or(str::is_empty) {
            return Ok(false);
        }
        for route in NEXT_ROUTES {
            let path = self.root.join(route);
            match fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => return Ok(true),
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Cannot inspect {}", path.display()));
                }
            }
        }
        Ok(false)
    }
}

fn offers_typegen(help: &[u8]) -> bool {
    String::from_utf8_lossy(help)
        .lines()
        .any(|line| line.trim_start().starts_with("typegen "))
}

pub fn setup(destination: &Path, log: &Logger) -> Result<()> {
    if log.dry_run {
        return Project::preview_setup(log);
    }
    let Some(project) = Project::load(destination)? else {
        return Ok(());
    };
    let install = project.install_command()?;
    check_interrupted()?;
    log.step(format!("Running {install} …"));
    execute(destination, &install)?;
    let Some(updated) = Project::load(destination)? else {
        return Ok(());
    };
    if !updated.is_next_app()? {
        return Ok(());
    }
    log.step("Checking Next.js CLI typegen support …");
    let manager = updated.manager()?;
    let help = manager.next("--help");
    log.step(format!("Running {help} …"));
    let output = process::probe(&mut help.command(destination));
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
            "Skipping next typegen: could not run {help}: {error:#}."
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
        assert!(
            Project::load(root.path())?
                .expect("fixture manifest")
                .is_next_app()?
        );
        Ok(())
    }

    #[test]
    fn only_a_missing_or_null_next_entry_allows_the_dev_dependency() -> Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("app"))?;
        let detects_next = |manifest: &str| -> Result<bool> {
            Project {
                root: root.path(),
                manifest: serde_json::from_str(manifest)?,
            }
            .is_next_app()
        };
        assert!(detects_next(
            r#"{"dependencies":{"next":null},"devDependencies":{"next":"16"}}"#
        )?);
        assert!(!detects_next(
            r#"{"dependencies":{"next":""},"devDependencies":{"next":"16"}}"#
        )?);
        assert!(!detects_next(
            r#"{"dependencies":{"next":true},"devDependencies":{"next":"16"}}"#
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
        assert!(
            !Project::load(root.path())?
                .expect("fixture manifest")
                .is_next_app()?
        );
        Ok(())
    }

    #[test]
    fn route_directory_requires_a_next_dependency() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("package.json"), "{}")?;
        fs::create_dir(root.path().join("pages"))?;
        assert!(
            !Project::load(root.path())?
                .expect("fixture manifest")
                .is_next_app()?
        );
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
    fn requires_a_command_entry_not_a_mention_of_typegen() {
        assert!(!offers_typegen(
            b"Options:\n  --skip-typegen  Skip typegen\n"
        ));
        assert!(offers_typegen(
            b"Commands:\n   typegen [directory]   Generate types\n"
        ));
    }
}
