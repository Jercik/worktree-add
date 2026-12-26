use std::{fmt, path::Path, process::Command};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use super::{project_file, read_manifest};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Manager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
    Deno,
}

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

pub(super) fn detect(cwd: &Path, manifest: &Map<String, Value>) -> Result<Manager> {
    if let Some(manager) = manager_in(cwd, Some(manifest))? {
        return Ok(manager);
    }
    for directory in cwd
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

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Install {
    Npm,
    NpmCi,
    Pnpm,
    YarnClassic,
    YarnModern,
    Bun,
    Deno,
}

impl Install {
    pub(super) fn command_line(self) -> CommandLine {
        match self {
            Self::NpmCi => CommandLine::new("npm", ["ci"]),
            Self::Npm => CommandLine::new("npm", ["install"]),
            Self::Pnpm => CommandLine::new("pnpm", ["install", "--frozen-lockfile"]),
            Self::YarnModern => CommandLine::new("yarn", ["install", "--immutable"]),
            Self::YarnClassic => CommandLine::new("yarn", ["install", "--frozen-lockfile"]),
            Self::Bun => CommandLine::new("bun", ["install", "--frozen-lockfile"]),
            Self::Deno => CommandLine::new("deno", ["install", "--frozen"]),
        }
    }
}

impl Manager {
    pub(super) fn install(self, cwd: &Path) -> Result<Install> {
        Ok(match self {
            Self::Npm if project_file(&cwd.join("package-lock.json"))? => Install::NpmCi,
            Self::Npm => Install::Npm,
            Self::Pnpm => Install::Pnpm,
            Self::Yarn => yarn_install(cwd)?,
            Self::Bun => Install::Bun,
            Self::Deno => Install::Deno,
        })
    }

    pub(super) fn next(self, arg: &'static str) -> CommandLine {
        match self {
            Self::Pnpm => CommandLine::new("pnpm", ["exec", "next", arg]),
            Self::Yarn => CommandLine::new("yarn", ["next", arg]),
            Self::Bun => CommandLine::new("bun", ["x", "next", arg]),
            Self::Npm | Self::Deno => CommandLine::new("npx", ["next", arg]),
        }
    }
}

fn yarn_install(cwd: &Path) -> Result<Install> {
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
    parse_yarn_version(&output.stdout)
}

fn parse_yarn_version(stdout: &[u8]) -> Result<Install> {
    let version = std::str::from_utf8(stdout)
        .context("Invalid output from yarn --version")?
        .trim();
    let version = semver::Version::parse(version)
        .with_context(|| format!("Invalid version from yarn --version: {version:?}"))?;
    Ok(if version.major >= 2 {
        Install::YarnModern
    } else {
        Install::YarnClassic
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn version_output_must_not_include_a_banner() {
        assert!(parse_yarn_version(b"2026.12.26 wrapper\n1.22.0\n").is_err());
    }

    #[test]
    fn yarn_flags_require_a_known_major_version() -> Result<()> {
        assert!(
            parse_yarn_version(b"unknown")
                .unwrap_err()
                .to_string()
                .contains("Invalid version")
        );
        assert_eq!(
            parse_yarn_version(b"1.22.0\n")?.command_line().to_string(),
            "yarn install --frozen-lockfile"
        );
        assert_eq!(
            parse_yarn_version(b"2.0.0")?.command_line().to_string(),
            "yarn install --immutable"
        );
        Ok(())
    }

    #[test]
    fn npm_ci_requires_a_regular_lockfile() -> Result<()> {
        let root = tempdir()?;
        let path = root.path().join("package-lock.json");
        fs::create_dir(&path)?;
        assert_eq!(
            Manager::Npm.install(root.path()).unwrap_err().to_string(),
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
            detect(root.path(), &Map::new()).unwrap_err().to_string(),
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
            detect(root.path(), &Map::new()).unwrap_err().to_string(),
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
        let error = detect(&child, &Map::new()).unwrap_err();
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
        assert_eq!(detect(&child, &Map::new())?, Manager::Pnpm);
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
            detect(
                root.path(),
                &read_manifest(root.path())?.expect("fixture manifest")
            )?,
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
            detect(
                root.path(),
                &read_manifest(root.path())?.expect("fixture manifest")
            )?,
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
            detect(
                root.path(),
                &read_manifest(root.path())?.expect("fixture manifest")
            )?,
            Manager::Bun
        );
        Ok(())
    }

    #[test]
    fn unsupported_manager_is_not_silently_run_with_npm() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("aube-workspace.yaml"), "")?;
        assert_eq!(
            detect(root.path(), &Map::new()).unwrap_err().to_string(),
            "Unsupported package manager: aube"
        );
        Ok(())
    }
}
