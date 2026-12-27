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

const LOCKFILES: &[(&str, &str)] = &[
    ("rush.json", "pnpm"),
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

fn recognized_name(name: &str) -> Result<Option<Manager>> {
    Ok(Some(match name {
        "npm" => Manager::Npm,
        "pnpm" => Manager::Pnpm,
        "yarn" => Manager::Yarn,
        "bun" => Manager::Bun,
        "deno" => Manager::Deno,
        "aube" | "upm" | "nub" | "pnpm-rush" | "yarn@berry" | "pnpm@6" => {
            bail!("Unsupported package manager: {name}")
        }
        _ => return Ok(None),
    }))
}

fn declared_name(manifest: &Map<String, Value>) -> Option<&str> {
    if let Some(declaration) = manifest.get("packageManager").and_then(Value::as_str) {
        return declaration
            .strip_prefix('^')
            .unwrap_or(declaration)
            .split('@')
            .next();
    }
    let engine = manifest.get("devEngines")?.get("packageManager")?;
    if engine
        .get("version")
        .is_some_and(|version| !version.is_null() && !version.is_string())
    {
        return None;
    }
    engine.get("name")?.as_str()
}

fn manager_in(directory: &Path, manifest: Option<&Map<String, Value>>) -> Result<Option<Manager>> {
    if let Some(name) = manifest.and_then(declared_name)
        && let Some(manager) = recognized_name(name)?
    {
        return Ok(Some(manager));
    }
    for (file, name) in LOCKFILES {
        if project_file(&directory.join(file))?
            && let Some(manager) = recognized_name(name)?
        {
            return Ok(Some(manager));
        }
    }
    Ok(None)
}

impl Project<'_> {
    pub(super) fn manager(&self) -> Result<Manager> {
        if let Some(manager) = manager_in(self.root, Some(&self.manifest))? {
            return Ok(manager);
        }
        for directory in self
            .root
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.parent().is_some())
        {
            if let Some(manager) = manager_in(directory, read_manifest(directory)?.as_ref())? {
                return Ok(manager);
            }
        }
        Ok(Manager::Npm)
    }

    pub(super) fn install_command(&self) -> Result<CommandLine> {
        Ok(match self.manager()? {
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
    let output = crate::process::output(
        Command::new("yarn")
            .current_dir(cwd)
            .arg("--version")
            .stdin(std::process::Stdio::null()),
    )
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
    fn dev_engines_wins_over_lockfiles_in_its_directory() -> Result<()> {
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
