use std::path::Path;

use anyhow::{Context, Result};

mod local;
#[cfg(target_os = "macos")]
mod tracked;

pub(crate) use local::copy_untracked_files;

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

pub(crate) fn can_seed_checkout(root: &Path) -> bool {
    cfg!(target_os = "macos")
        && std::env::var_os("GIT_INDEX_FILE").is_none()
        && [
            "post-checkout",
            "post-index-change",
            "reference-transaction",
        ]
        .iter()
        .all(|hook| {
            crate::process::output(crate::git::command(root).args(["hook", "list", hook]))
                .is_ok_and(|output| output.status.code() == Some(1))
        })
}

pub(crate) fn checkout_tracked_files(source: &Path, destination: &Path) -> Result<usize> {
    #[cfg(target_os = "macos")]
    let count = tracked::seed(source, destination)?;
    #[cfg(not(target_os = "macos"))]
    let count = {
        let _ = source;
        0
    };

    crate::check_interrupted()?;
    // --merge leaves a shared file alone if it was edited after publication.
    let mode = if count == 0 { "--hard" } else { "--merge" };
    let output = crate::process::output(crate::git::command(destination).args([
        "reset",
        mode,
        "--no-recurse-submodules",
        "HEAD",
    ]))?;
    crate::git::check_output(output, "reset")?;
    Ok(count)
}
