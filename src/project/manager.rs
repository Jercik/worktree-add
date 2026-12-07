use std::{fs, path::Path, process::Command};

use anyhow::{Result, bail};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Manager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
    Deno,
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

fn declared_name(manifest: &Value) -> Option<&str> {
    if let Some(declaration) = manifest["packageManager"].as_str() {
        return declaration
            .strip_prefix('^')
            .unwrap_or(declaration)
            .split('@')
            .next();
    }
    let engine = &manifest["devEngines"]["packageManager"];
    if !engine["version"].is_null() && !engine["version"].is_string() {
        return None;
    }
    engine["name"].as_str()
}

pub(super) fn detect(cwd: &Path) -> Result<Manager> {
    for directory in cwd.ancestors().take_while(|dir| dir.parent().is_some()) {
        let manifest = directory.join("package.json");
        if manifest.is_file()
            && let Ok(bytes) = fs::read(&manifest)
            && let Ok(manifest) = serde_json::from_slice::<Value>(&bytes)
            && let Some(name) = declared_name(&manifest)
            && let Some(manager) = recognized_name(name)?
        {
            return Ok(manager);
        }
        for (file, name) in LOCKFILES {
            if directory.join(file).is_file()
                && let Some(manager) = recognized_name(name)?
            {
                return Ok(manager);
            }
        }
    }
    Ok(Manager::Npm)
}

impl Manager {
    pub(super) fn install(self, cwd: &Path) -> &'static [&'static str] {
        match self {
            Self::Npm if cwd.join("package-lock.json").exists() => &["npm", "ci"],
            Self::Npm => &["npm", "install"],
            Self::Pnpm => &["pnpm", "install", "--frozen-lockfile"],
            Self::Yarn if modern_yarn(cwd) => &["yarn", "install", "--immutable"],
            Self::Yarn => &["yarn", "install", "--frozen-lockfile"],
            Self::Bun => &["bun", "install", "--frozen-lockfile"],
            Self::Deno => &["deno", "install", "--frozen"],
        }
    }

    pub(super) fn next(self, arg: &'static str) -> Vec<&'static str> {
        match self {
            Self::Pnpm => vec!["pnpm", "exec", "next", arg],
            Self::Yarn => vec!["yarn", "next", arg],
            Self::Bun => vec!["bun", "x", "next", arg],
            Self::Npm | Self::Deno => vec!["npx", "next", arg],
        }
    }
}

fn modern_yarn(cwd: &Path) -> bool {
    let output = crate::process::output(
        Command::new("yarn")
            .current_dir(cwd)
            .arg("--version")
            .stdin(std::process::Stdio::null()),
    );
    output.is_ok_and(|output| {
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .trim_start()
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|major| major.parse::<u64>().ok())
                .is_some_and(|major| major >= 2)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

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
        assert_eq!(detect(&child)?, Manager::Pnpm);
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
        assert_eq!(detect(root.path())?, Manager::Deno);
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
        assert_eq!(detect(root.path())?, Manager::Yarn);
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
        assert_eq!(detect(root.path())?, Manager::Bun);
        Ok(())
    }

    #[test]
    fn unsupported_manager_is_not_silently_run_with_npm() -> Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("aube-workspace.yaml"), "")?;
        assert_eq!(
            detect(root.path()).unwrap_err().to_string(),
            "Unsupported package manager: aube"
        );
        Ok(())
    }
}
