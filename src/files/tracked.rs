use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, FileTimes, OpenOptions, Permissions};
use std::io::{self, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use tempfile::TempDir;
use unicode_normalization::UnicodeNormalization;

use super::nul_fields;
use crate::Logger;
use crate::git::{command, protected_git_output};

struct Entry {
    path: String,
    oid: String,
    mode: String,
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn alias_key(path: &str) -> Result<String> {
    static IGNORABLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\p{Default_Ignorable_Code_Point}").expect("the pattern is a valid literal")
    });
    static ADMIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\.git|git~[0-9])(?:[. ]*|:.*)$").expect("the pattern is a valid literal")
    });

    let normalized = path.nfkc().collect::<String>();
    let key = IGNORABLE
        .replace_all(&normalized, "")
        .to_uppercase()
        .to_lowercase();
    ensure!(
        !key.split('/')
            .any(|part| matches!(part, "" | "." | "..") || ADMIN.is_match(part)),
        "ambiguous checkout path"
    );
    Ok(key)
}

fn config(root: &Path, args: &[&str]) -> Result<String> {
    Ok(
        String::from_utf8(protected_git_output(command(root).args(args))?)?
            .trim_end()
            .to_owned(),
    )
}

fn git_input(root: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    // A file lets Git write stdout before consuming all stdin, without a pipe deadlock.
    let mut buffer = tempfile::tempfile()?;
    buffer.write_all(input)?;
    buffer.rewind()?;
    crate::git::interruptible_output(command(root).args(args).stdin(buffer))
}

fn preserves_bytes(attribute: &[u8], value: &[u8]) -> bool {
    match attribute {
        b"text" => matches!(value, b"set" | b"auto" | b"unset"),
        b"crlf" => matches!(value, b"set" | b"input" | b"unset"),
        b"eol" => value == b"lf",
        b"ident" | b"filter" | b"working-tree-encoding" => false,
        _ => true,
    }
}

fn candidates(source: &Path, destination: &Path) -> Result<Vec<Entry>> {
    let commit = config(destination, &["rev-parse", "--verify", "HEAD"])?;
    if !oid(&commit)
        || !can_seed_checkout(destination)
        || !protected_git_output(command(destination).args(["replace", "--list"]))?.is_empty()
    {
        return Ok(vec![]);
    }

    for (root, key) in [
        (source, "core.sparseCheckout"),
        (destination, "core.sparseCheckout"),
        (destination, "core.autocrlf"),
    ] {
        if config(
            root,
            &["config", "--type=bool", "--default=false", "--get", key],
        )? != "false"
        {
            return Ok(vec![]);
        }
    }
    let eol = config(
        destination,
        &["config", "--default=native", "--get", "core.eol"],
    )?;
    if !matches!(eol.to_ascii_lowercase().as_str(), "native" | "lf") {
        return Ok(vec![]);
    }

    let index = protected_git_output(command(source).args(["ls-files", "--stage", "-z"]))?;
    let mut indexed = HashSet::new();
    for field in nul_fields(&index)? {
        let (header, path) = str::from_utf8(field)?
            .split_once('\t')
            .context("invalid index entry")?;
        if (header.starts_with("100644 ") || header.starts_with("100755 "))
            && header.ends_with(" 0")
        {
            indexed.insert(path);
        }
    }
    let tree = protected_git_output(command(destination).args([
        "ls-tree",
        "-r",
        "-t",
        "-z",
        "--full-tree",
        &commit,
    ]))?;
    let mut names = HashSet::new();
    let mut entries = Vec::new();
    let mut input = Vec::new();
    for field in nul_fields(&tree)? {
        let (header, path) = str::from_utf8(field)?
            .split_once('\t')
            .context("invalid tree entry")?;
        ensure!(names.insert(alias_key(path)?), "ambiguous checkout tree");
        let mut fields = header.split(' ');
        let mode = fields.next().context("missing file mode")?;
        if matches!(mode, "100644" | "100755")
            && fields.next() == Some("blob")
            && indexed.contains(path)
        {
            let hash = fields
                .next()
                .filter(|value| oid(value))
                .context("invalid blob id")?;
            input.extend_from_slice(path.as_bytes());
            input.push(0);
            entries.push(Entry {
                path: path.to_owned(),
                oid: hash.to_owned(),
                mode: mode.to_owned(),
            });
        }
    }
    if entries.is_empty() {
        return Ok(entries);
    }

    let bytes = git_input(
        destination,
        &[
            "check-attr",
            &format!("--source={commit}"),
            "-z",
            "--stdin",
            "--all",
        ],
        &input,
    )?;
    str::from_utf8(&bytes)?;
    let candidate_names: HashSet<_> = entries.iter().map(|entry| entry.path.as_bytes()).collect();
    let mut attrs = nul_fields(&bytes)?;
    let mut rejected = HashSet::new();
    while let Some(path) = attrs.next() {
        ensure!(
            candidate_names.contains(path),
            "unexpected path from git check-attr"
        );
        let name = attrs.next().context("missing checkout attribute")?;
        let value = attrs.next().context("missing checkout attribute value")?;
        if !preserves_bytes(name, value) {
            rejected.insert(path);
        }
    }
    entries.retain(|entry| !rejected.contains(entry.path.as_bytes()));
    Ok(entries)
}

fn regular_source(root: &Path, name: &str) -> Option<File> {
    let mut path = root.to_owned();
    let mut parts = Path::new(name).components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let info = fs::symlink_metadata(&path).ok()?;
        if parts.peek().is_none() {
            if info.is_file() {
                return File::open(path).ok();
            }
        } else if !info.is_dir() {
            return None;
        }
    }
    None
}

fn hash_blob<D: Digest + Write>(file: &mut File) -> io::Result<String>
where
    sha1::digest::Output<D>: std::fmt::LowerHex,
{
    let mut hash = D::new();
    hash.update(format!("blob {}\0", file.metadata()?.len()).as_bytes());
    io::copy(file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn find_metadata(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("/usr/bin/find")
        .arg(root)
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "Checking file metadata under {}: {}",
        root.display(),
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(output.stdout)
}

struct StagedFiles {
    tree: PathBuf,
    checked: Vec<(Entry, PathBuf)>,
}

fn stage(source: &Path, scratch: &Path, entries: Vec<Entry>) -> Result<StagedFiles> {
    let mut clones = Vec::new();
    for (i, entry) in entries.into_iter().enumerate() {
        crate::check_interrupted()?;
        let Some(file) = regular_source(source, &entry.path) else {
            continue;
        };
        let snapshot = scratch.join(i.to_string());
        if reflink_copy::reflink_file_to_path(&file, &snapshot).is_ok() {
            clones.push((entry, snapshot));
        }
    }

    let unsafe_files = find_metadata(
        scratch,
        &[
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "(",
            "-xattr",
            "-o",
            "-acl",
            "-o",
            "!",
            "-flags",
            "nouchg",
            ")",
            "-print0",
        ],
    )?;
    let unsafe_files: HashSet<_> = nul_fields(&unsafe_files)?.collect();
    let mode_file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o777)
        .open(scratch.join(".mode"))?;
    let create_mode = mode_file.metadata()?.permissions().mode();
    let mut checked = Vec::new();
    for (entry, snapshot) in clones {
        crate::check_interrupted()?;
        if unsafe_files.contains(snapshot.as_os_str().as_bytes()) {
            continue;
        }
        fs::set_permissions(&snapshot, Permissions::from_mode(0o600))?;
        let mut file = File::open(&snapshot)?;
        let hash = if entry.oid.len() == 40 {
            hash_blob::<Sha1>(&mut file)?
        } else {
            hash_blob::<Sha256>(&mut file)?
        };
        if hash != entry.oid {
            continue;
        }
        let mode = if entry.mode == "100755" { 0o777 } else { 0o666 };
        file.set_permissions(Permissions::from_mode(mode & create_mode))?;
        let now = SystemTime::now();
        file.set_times(FileTimes::new().set_accessed(now).set_modified(now))?;
        checked.push((entry, snapshot));
    }

    let tree = scratch.join("publish");
    if !checked.is_empty() {
        fs::create_dir(&tree).with_context(|| format!("Cannot create {}", tree.display()))?;
    }
    Ok(StagedFiles { tree, checked })
}

fn publish(destination: &Path, staged: StagedFiles) -> Result<Vec<Entry>> {
    let StagedFiles { tree, checked } = staged;
    let mut groups = BTreeMap::<String, Vec<(Entry, PathBuf)>>::new();
    for (entry, file) in checked {
        let top = entry
            .path
            .split_once('/')
            .map_or(entry.path.as_str(), |(top, _)| top)
            .to_owned();
        groups.entry(top).or_default().push((entry, file));
    }
    let mut published = Vec::new();
    for (top, files) in groups {
        crate::check_interrupted()?;
        let staged = files
            .iter()
            .try_for_each(|(entry, snapshot)| -> io::Result<()> {
                let path = tree.join(&entry.path);
                fs::create_dir_all(
                    path.parent()
                        .expect("a path joined under the staging tree has a parent"),
                )?;
                fs::hard_link(snapshot, path)
            });
        // clonefile publishes a whole top-level name without following or replacing it.
        if staged.is_ok() && reflink_copy::reflink(tree.join(&top), destination.join(top)).is_ok() {
            published.extend(files.into_iter().map(|(entry, _)| entry));
        }
    }
    Ok(published)
}

fn remove_scratch(directory: TempDir) -> Result<()> {
    let path = directory.path().to_owned();
    let remove = || -> Result<()> {
        match directory.close() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(error) => return Err(error.into()),
        }
        // A rejected clone can retain the source's immutable or append-only flags.
        find_metadata(
            &path,
            &[
                "-flags",
                "+uchg,uappnd",
                "-exec",
                "/usr/bin/chflags",
                "-h",
                "nouchg,nouappnd",
                "{}",
                "+",
            ],
        )?;
        fs::remove_dir_all(&path)?;
        Ok(())
    };
    remove().with_context(|| format!("Could not remove scratch directory '{}'", path.display()))
}

fn staging_directory(destination: &Path) -> Result<Option<TempDir>> {
    if !find_metadata(destination, &["-prune", "-acl", "-print"])?.is_empty() {
        return Ok(None);
    }
    let path = crate::git::path_output(destination, &["rev-parse", "--absolute-git-dir"])?;
    tempfile::Builder::new()
        .prefix("clone-")
        .tempdir_in(path)
        .map(Some)
        .context("Cannot create a staging directory")
}

fn report_fallback(log: &Logger, error: &anyhow::Error) {
    log.detail(format!("Cannot share tracked files: {error:#}."));
}

fn stage_and_publish(
    source: &Path,
    destination: &Path,
    entries: Vec<Entry>,
    log: &Logger,
) -> Result<Vec<Entry>> {
    let scratch = match staging_directory(destination) {
        Ok(Some(scratch)) => scratch,
        Ok(None) => return Ok(Vec::new()),
        Err(error) => {
            report_fallback(log, &error);
            return Ok(Vec::new());
        }
    };
    let result = match stage(source, scratch.path(), entries) {
        Ok(staged) => publish(destination, staged),
        Err(error) => {
            report_fallback(log, &error);
            Ok(Vec::new())
        }
    };
    crate::failure::with_cleanup(result, remove_scratch(scratch), None)
}

fn seed(source: &Path, destination: &Path, log: &Logger) -> Result<usize> {
    let entries = match candidates(source, destination) {
        Ok(entries) if entries.is_empty() => return Ok(0),
        Ok(entries) => entries,
        Err(error) => {
            report_fallback(log, &error);
            return Ok(0);
        }
    };
    if !fs::symlink_metadata(destination)?.is_dir() {
        bail!(
            "Worktree root is not a directory: {}",
            destination.display()
        );
    }
    let published = stage_and_publish(source, destination, entries, log)?;
    if published.is_empty() {
        return Ok(0);
    }

    let mut input = Vec::new();
    for entry in &published {
        write!(input, "{} {}\t{}\0", entry.mode, entry.oid, entry.path)?;
    }
    let index = ["-c", "core.hooksPath=/dev/null", "update-index"];
    git_input(
        destination,
        &[&index[..], &["-z", "--index-info"]].concat(),
        &input,
    )?;
    protected_git_output(command(destination).args([&index[..], &["-q", "--refresh"]].concat()))?;
    Ok(published.len())
}

fn can_seed_checkout(root: &Path) -> bool {
    std::env::var_os("GIT_INDEX_FILE").is_none()
        && [
            "post-checkout",
            "post-index-change",
            "reference-transaction",
        ]
        .iter()
        .all(|hook| {
            crate::process::output(command(root).args(["hook", "list", hook]))
                .is_ok_and(|output| output.status.code() == Some(1))
        })
}

pub(crate) struct Seeding<'a> {
    source: &'a Path,
}

pub(crate) fn prepare<'a>(add: &mut Command, source: &'a Path) -> Option<Seeding<'a>> {
    if !can_seed_checkout(source) {
        return None;
    }
    add.arg("--no-checkout");
    Some(Seeding { source })
}

impl Seeding<'_> {
    pub fn populate(
        self,
        destination: &Path,
        log: &Logger,
        verify: impl Fn() -> Result<()>,
    ) -> Result<()> {
        let count = seed(self.source, destination, log)?;
        verify()?;
        crate::check_interrupted()?;
        // --merge leaves a shared file alone if it was edited after publication.
        let mode = if count == 0 { "--hard" } else { "--merge" };
        crate::git::interruptible_output(command(destination).args([
            "reset",
            mode,
            "--no-recurse-submodules",
            "HEAD",
            "--",
        ]))?;
        log.detail(format!("Tracked files sharing disk space: {count}."));
        Ok(())
    }
}
