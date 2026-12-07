use anyhow::{Context, Result};

mod local;
#[cfg(target_os = "macos")]
pub(crate) mod tracked;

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
