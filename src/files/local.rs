use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Component, Path};

use anyhow::{Context, Result, bail};

use super::nul_fields;
use crate::Logger;
use crate::git::{command, output_without_cancellation};

const GENERATED_DIRS: &[&[u8]] = &[
    b"node_modules",
    b".next",
    b".nuxt",
    b".output",
    b"dist",
    b"build",
    b".turbo",
    b".cache",
    b"coverage",
    b".venv",
    b"venv",
    b"__pycache__",
    b".pytest_cache",
    b"target",
    b".dart_tool",
];

fn generated(path: &[u8]) -> bool {
    let mut parts = path
        .strip_suffix(b"/")
        .unwrap_or(path)
        .rsplit(|&byte| byte == b'/');
    let name = parts.next().expect("splitting yields at least one piece");
    name.ends_with(b".tsbuildinfo")
        || (path.ends_with(b"/") && GENERATED_DIRS.contains(&name))
        || parts.any(|part| GENERATED_DIRS.contains(&part))
}

fn display_path(bytes: &[u8]) -> String {
    if let Ok(text) = str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut quoted = String::from("\"");
    for &byte in bytes {
        if (b' '..=b'~').contains(&byte) && !matches!(byte, b'"' | b'\\') {
            quoted.push(char::from(byte));
        } else {
            write!(quoted, "\\{byte:03o}").expect("writing to a String cannot fail");
        }
    }
    quoted.push('"');
    quoted
}

fn native_path(bytes: &[u8]) -> Option<&Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    str::from_utf8(bytes).ok().map(Path::new)
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn nested_root<'a>(
    root: &Path,
    path: &'a [u8],
    known: &mut HashMap<Vec<u8>, bool>,
) -> Result<Option<&'a [u8]>> {
    for (end, _) in path.iter().enumerate().filter(|(_, byte)| **byte == b'/') {
        let prefix = path
            .get(..end)
            .expect("a separator position lies within the path");
        let nested = if let Some(&answer) = known.get(prefix) {
            answer
        } else {
            let Some(directory) = native_path(prefix) else {
                continue;
            };
            let marker = root.join(directory).join(".git");
            let found = metadata(&marker)
                .with_context(|| format!("Checking {}", marker.display()))?
                .is_some();
            known.insert(prefix.to_owned(), found);
            found
        };
        if nested {
            return Ok(Some(prefix));
        }
    }
    Ok(None)
}

pub(crate) fn copy_untracked_files(source: &Path, destination: &Path, log: &Logger) -> Result<()> {
    let mut seen = HashSet::new();
    let mut nested = HashMap::new();
    let mut warned = HashSet::new();
    let mut names = Vec::new();
    let mut undecodable = Vec::new();
    for ignored in [false, true] {
        let mut args = vec![
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
        ];
        if ignored {
            args.push("--ignored");
        }
        let bytes = output_without_cancellation(command(source).args(args))?;
        for entry in nul_fields(&bytes)? {
            crate::check_interrupted()?;
            if generated(entry) || !seen.insert(entry.to_vec()) {
                continue;
            }
            if native_path(entry).is_some_and(|path| {
                path.components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            }) {
                log.warn(format!(
                    "Skipping {} (path escapes repo root).",
                    display_path(entry)
                ));
                continue;
            }
            if let Some(directory) = nested_root(source, entry, &mut nested)? {
                if warned.insert(directory.to_vec()) {
                    log.warn(format!(
                        "Skipping {} (nested git repository).",
                        display_path(directory)
                    ));
                }
                continue;
            }
            match str::from_utf8(entry) {
                Ok(name) => names.push(name.to_owned()),
                Err(_) => undecodable.push(display_path(entry)),
            }
        }
    }
    if !undecodable.is_empty() {
        bail!(
            "Cannot copy local files whose names are not valid UTF-8: {}. Rename them, or re-run with --no-copy.",
            undecodable.join(", ")
        );
    }

    for name in names {
        crate::check_interrupted()?;
        if log.dry_run {
            log.plan_detail(format!(
                "Would copy {name} unless its path conflicts with the new checkout."
            ))?;
            continue;
        }
        let relative = Path::new(&name);
        let target = destination.join(relative);
        let message = copy_if_absent(source, destination, relative)
            .with_context(|| format!("Copying local file {name} to {}", target.display()))?;
        log.detail(message);
    }
    Ok(())
}

fn copy_if_absent(source: &Path, destination: &Path, relative: &Path) -> io::Result<String> {
    let path = relative.display();
    let target = destination.join(relative);
    let skipped = || format!("Skipped {path} (path conflicts with the new checkout).");
    if !ensure_parents(destination, relative)? || metadata(&target)?.is_some() {
        return Ok(skipped());
    }
    match copy_entry(&source.join(relative), &target) {
        Ok(()) => Ok(format!("Copied {path}")),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(skipped()),
        Err(error) => Err(error),
    }
}

fn ensure_parents(root: &Path, relative: &Path) -> io::Result<bool> {
    let mut path = root.to_path_buf();
    for part in relative.parent().into_iter().flat_map(Path::components) {
        path.push(part);
        match fs::create_dir(&path) {
            Ok(()) => continue,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        match metadata(&path)? {
            Some(info) if !info.is_dir() => return Ok(false),
            None => return Ok(true),
            _ => {}
        }
    }
    Ok(true)
}

fn copy_entry(source: &Path, target: &Path) -> io::Result<()> {
    let info = fs::symlink_metadata(source)?;
    if info.is_symlink() {
        let link = fs::read_link(source)?;
        #[cfg(unix)]
        return std::os::unix::fs::symlink(link, target);
        #[cfg(windows)]
        {
            use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
            return if info.file_type().is_symlink_dir() {
                symlink_dir(link, target)
            } else {
                symlink_file(link, target)
            };
        }
    }
    if !info.is_file() {
        return Err(io::Error::other("not a regular file or symlink"));
    }
    let mut input = File::open(source)?;
    #[cfg(target_os = "macos")]
    match reflink_copy::reflink_file_to_path(&input, target) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Err(error),
        Err(_) => {}
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(info.permissions().mode());
    }
    let mut output = options.open(target)?;
    #[cfg(any(target_os = "linux", windows))]
    {
        if reflink_copy::reflink_file(&input, &output).is_ok() {
            return output.set_permissions(info.permissions());
        }
        use std::io::Seek;
        output.set_len(0)?;
        output.rewind()?;
        input.rewind()?;
    }
    io::copy(&mut input, &mut output)?;
    output.set_permissions(info.permissions())
}

#[cfg(test)]
mod tests {
    use super::generated;

    #[test]
    fn directory_records_keep_their_final_component_for_generated_name_checks() {
        assert!(generated(b"nested/tsconfig.tsbuildinfo/"));
        assert!(generated(b"nested/dist/"));
        assert!(!generated(b"nested/dist"));
    }
}
