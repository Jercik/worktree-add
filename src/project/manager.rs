use std::{fmt, path::Path, process::Command};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use super::{Project, project_file, read_manifest};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Manager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
    Deno,
}

#[derive(Debug)]
pub(super) struct CommandLine {
    program: &'static str,
    args: Vec<&'static str>,
}

impl CommandLine {
    fn new(program: &'static str, args: impl Into<Vec<&'static str>>) -> Self {
        Self {
            program,
            args: args.into(),
        }
    }

    pub(super) fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(self.program);
        command.current_dir(cwd).args(&self.args);
        command
    }
}

impl fmt::Display for CommandLine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.program)?;
        for arg in &self.args {
            write!(formatter, " {arg}")?;
        }
        Ok(())
    }
}

const RUSH_SETUP: &str = "Rush setup is not supported. Retry with --no-setup, then run rush install in the new worktree.";

const RUSH_MARKER: &str = "rush.json";
const LOCKFILES: &[(&str, &str)] = &[
    ("aube-lock.yaml", "aube"),
    ("aube-workspace.yaml", "aube"),
    ("bun.lock", "bun"),
    ("bun.lockb", "bun"),
    ("deno.lock", "deno"),
    ("nub.lock", "nub"),
    ("upm.lock", "upm"),
    ("pnpm-lock.yaml", "pnpm"),
    ("pnpm-workspace.yaml", "pnpm"),
    ("yarn.lock", "yarn"),
    ("package-lock.json", "npm"),
    ("npm-shrinkwrap.json", "npm"),
];

fn recognized_name(name: &str, version: Option<&str>) -> Result<Option<Manager>> {
    if let ("yarn", Some(variant @ "berry")) | ("pnpm", Some(variant @ "6")) = (name, version) {
        bail!("Unsupported package manager: {name}@{variant}");
    }
    Ok(Some(match name {
        "npm" => Manager::Npm,
        "pnpm" => Manager::Pnpm,
        "yarn" => Manager::Yarn,
        "bun" => Manager::Bun,
        "deno" => Manager::Deno,
        "rush" | "pnpm-rush" => bail!(RUSH_SETUP),
        "aube" | "upm" | "nub" => bail!("Unsupported package manager: {name}"),
        _ => return Ok(None),
    }))
}

fn declared_name(manifest: &Map<String, Value>) -> Option<(&str, Option<&str>)> {
    if let Some(declaration) = manifest.get("packageManager").and_then(Value::as_str) {
        let declaration = declaration.strip_prefix('^').unwrap_or(declaration);
        return Some(split_declaration(declaration));
    }
    let engine = manifest.get("devEngines")?.get("packageManager")?;
    let name = engine.get("name")?.as_str()?;
    match engine.get("version") {
        Some(Value::String(version)) if !name.contains('@') => Some((name, Some(version))),
        Some(Value::String(_) | Value::Null) | None => Some(split_declaration(name)),
        _ => None,
    }
}
fn split_declaration(value: &str) -> (&str, Option<&str>) {
    value
        .split_once('@')
        .map_or((value, None), |(name, version)| (name, Some(version)))
}
fn declared_manager(manifest: Option<&Map<String, Value>>) -> Result<Option<Manager>> {
    manifest
        .and_then(declared_name)
        .map_or(Ok(None), |(name, version)| recognized_name(name, version))
}
#[derive(Clone, Copy)]
enum Detection {
    Install,
    Ordinary,
}
fn manager_in(
    directory: &Path,
    manifest: Option<&Map<String, Value>>,
    context: Detection,
) -> Result<Option<Manager>> {
    // A declared package manager can be Rush's backend, not the install entry point.
    let declared = declared_manager(manifest);
    if matches!(context, Detection::Install) || matches!(declared, Ok(None)) {
        ensure!(!project_file(&directory.join(RUSH_MARKER))?, RUSH_SETUP);
    }
    match declared? {
        Some(manager) => Ok(Some(manager)),
        None => manager_by_lockfile(directory),
    }
}

fn manager_by_lockfile(directory: &Path) -> Result<Option<Manager>> {
    for (file, name) in LOCKFILES {
        if project_file(&directory.join(file))?
            && let Some(manager) = recognized_name(name, None)?
        {
            return Ok(Some(manager));
        }
    }
    Ok(None)
}

impl Project<'_> {
    pub(super) fn manager(&self) -> Result<Manager> {
        self.detect(Detection::Ordinary)
    }
    fn detect(&self, context: Detection) -> Result<Manager> {
        let local = manager_in(self.root, Some(&self.manifest), context)?;
        if let Some(manager) = local {
            return Ok(manager);
        }
        for directory in self
            .root
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.parent().is_some())
        {
            if let Some(manager) =
                manager_in(directory, read_manifest(directory)?.as_ref(), context)?
            {
                return Ok(manager);
            }
        }
        Ok(Manager::Npm)
    }

    pub(super) fn install_command(&self) -> Result<CommandLine> {
        Ok(match self.detect(Detection::Install)? {
            Manager::Npm if project_file(&self.root.join("package-lock.json"))? => {
                CommandLine::new("npm", ["ci"])
            }
            Manager::Npm => CommandLine::new("npm", ["install"]),
            Manager::Pnpm => CommandLine::new("pnpm", ["install", "--frozen-lockfile"]),
            Manager::Yarn => yarn_install(self.root)?,
            Manager::Bun => CommandLine::new("bun", ["install", "--frozen-lockfile"]),
            Manager::Deno => CommandLine::new("deno", ["install", "--frozen"]),
        })
    }
}

impl Manager {
    pub(super) fn next(self, arg: &'static str) -> CommandLine {
        match self {
            Self::Pnpm => CommandLine::new("pnpm", ["exec", "next", arg]),
            Self::Yarn => CommandLine::new("yarn", ["next", arg]),
            Self::Bun => CommandLine::new("bun", ["x", "next", arg]),
            Self::Npm | Self::Deno => CommandLine::new("npx", ["next", arg]),
        }
    }
}

fn yarn_install(cwd: &Path) -> Result<CommandLine> {
    let output = crate::process::probe(Command::new("yarn").current_dir(cwd).arg("--version"))
        .context("Could not run yarn --version")?;
    ensure!(
        output.status.success(),
        "yarn --version failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    yarn_install_from_version_output(&output.stdout)
}

fn yarn_install_from_version_output(stdout: &[u8]) -> Result<CommandLine> {
    let version = std::str::from_utf8(stdout)
        .context("Invalid output from yarn --version")?
        .trim();
    let version = semver::Version::parse(version)
        .with_context(|| format!("Invalid version from yarn --version: {version:?}"))?;
    Ok(if version.major >= 2 {
        CommandLine::new("yarn", ["install", "--immutable"])
    } else {
        CommandLine::new("yarn", ["install", "--frozen-lockfile"])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn fixture_project(root: &Path) -> Result<Project<'_>> {
        fs::write(root.join("package.json"), "{}")?;
        Project::load(root)?.context("missing fixture project")
    }

    #[test]
    fn version_output_must_not_include_a_banner() {
        assert!(yarn_install_from_version_output(b"2026.12.26 wrapper\n1.22.0\n").is_err());
    }

    #[test]
    fn yarn_flags_require_a_known_major_version() -> Result<()> {
        assert!(
            yarn_install_from_version_output(b"unknown")
                .unwrap_err()
                .to_string()
                .contains("Invalid version")
        );
        assert_eq!(
            yarn_install_from_version_output(b"1.22.0\n")?.to_string(),
            "yarn install --frozen-lockfile"
        );
        assert_eq!(
            yarn_install_from_version_output(b"2.0.0")?.to_string(),
            "yarn install --immutable"
        );
        Ok(())
    }

    #[test]
    fn rush_install_cannot_fall_back_to_npm_without_a_declared_manager() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("rush.json"), "{}")?;
        let error = fixture_project(root.path())?
            .install_command()
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("--no-setup") && error.contains("rush install"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn rush_install_cannot_be_replaced_by_a_declared_package_manager() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("rush.json"), "{}")?;
        fs::write(
            root.path().join("package.json"),
            r#"{"packageManager":"pnpm@10"}"#,
        )?;
        let error = Project::load(root.path())?
            .context("missing manifest")?
            .install_command()
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("--no-setup") && error.contains("rush install"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn an_inherited_rush_marker_does_not_select_pnpm() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("rush.json"), "{}")?;
        let child = root.path().join("workspace");
        fs::create_dir(&child)?;
        let error = fixture_project(&child)?.install_command().unwrap_err();
        assert!(error.to_string().contains("Rush setup"), "{error}");
        Ok(())
    }

    #[test]
    fn inherited_rush_backends_are_not_install_commands() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("rush.json"), "{}")?;
        fs::write(
            root.path().join("package.json"),
            r#"{"packageManager":"pnpm@10"}"#,
        )?;
        let child = root.path().join("workspace");
        fs::create_dir(&child)?;
        let project = fixture_project(&child)?;
        assert!(matches!(project.manager()?, Manager::Pnpm));
        let error = project.install_command().unwrap_err();
        assert!(error.to_string().contains("Rush setup"), "{error}");
        Ok(())
    }

    #[test]
    fn npm_ci_requires_a_regular_lockfile() -> Result<()> {
        let root = tempdir()?;
        let path = root.path().join("package-lock.json");
        fs::create_dir(&path)?;
        fs::write(
            root.path().join("package.json"),
            r#"{"packageManager":"npm@11"}"#,
        )?;
        assert_eq!(
            Project::load(root.path())?
                .expect("fixture manifest")
                .install_command()
                .unwrap_err()
                .to_string(),
            format!("Not a regular file: {}", path.display())
        );
        Ok(())
    }

    #[test]
    fn invalid_yarn_lockfile_cannot_select_npm() -> Result<()> {
        let root = tempdir()?;
        let path = root.path().join("yarn.lock");
        fs::create_dir(&path)?;
        fs::write(root.path().join("package-lock.json"), "{}")?;
        assert_eq!(
            fixture_project(root.path())?
                .manager()
                .unwrap_err()
                .to_string(),
            format!("Not a regular file: {}", path.display())
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn dangling_yarn_lockfile_cannot_select_npm() -> Result<()> {
        let root = tempdir()?;
        let path = root.path().join("yarn.lock");
        std::os::unix::fs::symlink("missing.lock", &path)?;
        fs::write(root.path().join("package-lock.json"), "{}")?;
        assert_eq!(
            fixture_project(root.path())?
                .manager()
                .unwrap_err()
                .to_string(),
            format!("Cannot resolve {}", path.display())
        );
        Ok(())
    }

    #[test]
    fn invalid_manifest_cannot_fall_back_to_a_lockfile() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("package.json"), "null")?;
        fs::write(root.path().join("yarn.lock"), "")?;
        let child = root.path().join("child");
        fs::create_dir(&child)?;
        let error = fixture_project(&child)?.manager().unwrap_err();
        assert!(error.downcast_ref::<serde_json::Error>().is_some());
        Ok(())
    }

    #[test]
    fn a_directory_named_package_json_is_not_an_absent_manifest() -> Result<()> {
        let root = tempdir()?;
        let path = root.path().join("package.json");
        fs::create_dir(&path)?;
        assert_eq!(
            read_manifest(root.path()).unwrap_err().to_string(),
            format!("Not a regular file: {}", path.display())
        );
        Ok(())
    }

    #[test]
    fn closest_lockfile_wins_over_parent_declaration() -> Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("package.json"),
            r#"{"packageManager":"npm@11"}"#,
        )?;
        let child = root.path().join("example");
        fs::create_dir(&child)?;
        fs::write(child.join("pnpm-workspace.yaml"), "")?;
        assert_eq!(fixture_project(&child)?.manager()?, Manager::Pnpm);
        Ok(())
    }

    #[test]
    fn ordinary_detection_prefers_dev_engines_over_a_rush_marker() -> Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("package.json"),
            r#"{"devEngines":{"packageManager":{"name":"deno"}}}"#,
        )?;
        fs::write(root.path().join("rush.json"), "{}")?;
        assert_eq!(
            Project::load(root.path())?
                .expect("fixture manifest")
                .manager()?,
            Manager::Deno
        );
        Ok(())
    }

    #[test]
    fn package_manager_field_wins_over_dev_engines_and_lockfile() -> Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("package.json"),
            r#"{"packageManager":"^yarn@4","devEngines":{"packageManager":{"name":"deno"}}}"#,
        )?;
        fs::write(root.path().join("bun.lock"), "")?;
        assert_eq!(
            Project::load(root.path())?
                .expect("fixture manifest")
                .manager()?,
            Manager::Yarn
        );
        Ok(())
    }

    #[test]
    fn falls_through_unrecognized_declaration_to_first_matching_lockfile() -> Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("package.json"),
            r#"{"packageManager":"other@1"}"#,
        )?;
        fs::write(root.path().join("bun.lockb"), "")?;
        fs::write(root.path().join("pnpm-lock.yaml"), "")?;
        assert_eq!(
            Project::load(root.path())?
                .expect("fixture manifest")
                .manager()?,
            Manager::Bun
        );
        Ok(())
    }

    fn manager_error_beside_an_npm_lockfile(manifest: &str) -> Result<String> {
        let root = tempdir()?;
        fs::write(root.path().join("package-lock.json"), "")?;
        fs::write(root.path().join("package.json"), manifest)?;
        Ok(Project::load(root.path())?
            .expect("fixture manifest")
            .manager()
            .unwrap_err()
            .to_string())
    }

    #[test]
    fn unsupported_yarn_berry_does_not_fall_back() -> Result<()> {
        assert_eq!(
            manager_error_beside_an_npm_lockfile(r#"{"packageManager":"yarn@berry"}"#)?,
            "Unsupported package manager: yarn@berry"
        );
        Ok(())
    }

    #[test]
    fn unsupported_pnpm_6_does_not_fall_back() -> Result<()> {
        assert_eq!(
            manager_error_beside_an_npm_lockfile(r#"{"packageManager":"pnpm@6"}"#)?,
            "Unsupported package manager: pnpm@6"
        );
        Ok(())
    }

    #[test]
    fn unsupported_caret_pnpm_6_does_not_fall_back() -> Result<()> {
        assert_eq!(
            manager_error_beside_an_npm_lockfile(r#"{"packageManager":"^pnpm@6"}"#)?,
            "Unsupported package manager: pnpm@6"
        );
        Ok(())
    }

    #[test]
    fn unsupported_dev_engines_yarn_berry_does_not_fall_back() -> Result<()> {
        assert_eq!(
            manager_error_beside_an_npm_lockfile(
                r#"{"devEngines":{"packageManager":{"name":"yarn","version":"berry"}}}"#
            )?,
            "Unsupported package manager: yarn@berry"
        );
        Ok(())
    }

    #[test]
    fn unsupported_manager_is_not_silently_run_with_npm() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("aube-workspace.yaml"), "")?;
        assert_eq!(
            fixture_project(root.path())?
                .manager()
                .unwrap_err()
                .to_string(),
            "Unsupported package manager: aube"
        );
        Ok(())
    }
}
