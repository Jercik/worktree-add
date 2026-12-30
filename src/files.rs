use anyhow::{Context, Result};
use std::{fs, io, path::Path};

mod local;
#[cfg(target_os = "macos")]
pub(crate) mod tracked;

pub(crate) use local::copy_untracked_files;

pub(crate) fn optional_symlink_metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn optional_symlink_metadata_with_context(path: &Path) -> Result<Option<fs::Metadata>> {
    optional_symlink_metadata(path).with_context(|| format!("Cannot inspect '{}'", path.display()))
}

fn nul_fields(bytes: &[u8]) -> Result<impl Iterator<Item = &[u8]>> {
    let records = if bytes.is_empty() {
        None
    } else {
        Some(
            bytes
                .strip_suffix(&[0])
                .context("Git returned an unterminated NUL record")?,
        )
    };
    Ok(records
        .into_iter()
        .flat_map(|data| data.split(|&byte| byte == 0)))
}
