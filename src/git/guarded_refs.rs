use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::{Registration, Source, availability::Namespace, command, local_ref};
use crate::process::InterruptPolicy;

use super::lock::CheckoutLock;

impl super::WorktreePlan<'_> {
    pub(super) fn check_ref_storage(&self) -> Result<()> {
        let log = self.log;
        let branch = &self.branch;
        let advances_branch = match &self.source {
            Source::Local { fast_forward, .. } => fast_forward.is_some(),
            Source::Head(_) | Source::Origin { .. } => false,
        };
        if self.existing.is_some() || advances_branch {
            require_files_ref_storage(&self.root)?;
        } else if log.dry_run
            && !matches!(self.source, Source::Local { .. })
            && let Some(backend) = non_file_backend(&self.root)?
        {
            log.preview_warning(&format!("With '{backend}' ref storage, the preview cannot rule out dangling symbolic refs below refs/heads/{branch}/. Git can still reject branch creation."))?;
        }
        Ok(())
    }
}

fn non_file_backend(root: &Path) -> Result<Option<String>> {
    let backend = super::run(root, &["rev-parse", "--show-ref-format"])?;
    // Before Git supported reftable, rev-parse echoed this unrecognized option.
    Ok((backend != "files" && backend != "--show-ref-format").then_some(backend))
}

fn require_files_ref_storage(root: &Path) -> Result<()> {
    if let Some(backend) = non_file_backend(root)? {
        anyhow::bail!(
            "Cannot guard against concurrent branch switches with '{backend}' ref storage. Replacement, fast-forward and branch cleanup require Git's files backend."
        );
    }
    Ok(())
}

struct CheckoutLocks {
    entries: Vec<PathBuf>,
    locks: Vec<CheckoutLock>,
}

impl CheckoutLocks {
    fn take(common: &Path, reserved_head: Option<&Path>) -> Result<Self> {
        let entries = Registration::directories(common)?;
        let index = CheckoutLock::take(common.join("index.lock"))?;
        let mut locks = Vec::new();
        if Some(common) != reserved_head {
            locks.push(index.link_lock(common.join("HEAD.lock"))?);
        }
        for admin in &entries {
            locks.push(index.link_lock(admin.join("index.lock"))?);
            if Some(admin.as_path()) != reserved_head {
                locks.push(index.link_lock(admin.join("HEAD.lock"))?);
            }
        }
        locks.push(index);
        Ok(Self { entries, locks })
    }
    fn verify(&self, common: &Path) -> Result<()> {
        ensure!(
            Registration::directories(common)? == self.entries,
            "Checkout registrations changed during the transaction"
        );
        for lock in &self.locks {
            lock.verify()?;
        }
        Ok(())
    }
}

pub(super) struct HeldLocks<'a, 'child> {
    root: &'a Path,
    child: &'a crate::process::TransactionChild<'child>,
    source: Option<&'a Source>,
    namespace: Namespace<'a>,
    locks: CheckoutLocks,
}

impl HeldLocks<'_, '_> {
    pub fn check(&self) -> Result<()> {
        self.check_with(|_| Ok(()))
    }
    pub fn check_with(&self, check: impl FnOnce(&super::Worktrees) -> Result<()>) -> Result<()> {
        if let Some(source) = self.source {
            source.verify_start(self.root, self.namespace.branch)?;
        }
        let listing = super::Worktrees::read(self.root)?;
        check(&listing)?;
        listing.ensure_available(&self.namespace)?;
        self.locks.verify(listing.common())?;
        self.child.verify()
    }
}

fn verify(batch: &mut Vec<u8>, name: &std::ffi::OsStr, tip: Option<&str>) {
    if !batch.is_empty() {
        batch.push(b'\n');
    }
    batch.extend_from_slice(b"verify ");
    batch.extend_from_slice(name.as_encoded_bytes());
    if let Some(tip) = tip {
        batch.push(b' ');
        batch.extend_from_slice(tip.as_bytes());
    }
}

pub(super) enum Change<'a> {
    FastForward { from: &'a str, to: &'a str },
    Delete { start: &'a str },
}

impl Change<'_> {
    pub fn apply(self, root: &Path, branch: &str) -> Result<()> {
        self.transaction(branch).run(root)
    }

    fn transaction<'a>(self, branch: &'a str) -> RefTransaction<'a> {
        let reference = local_ref(branch);
        let (reason, failure, policy, instruction) = match self {
            Self::FastForward { from, to } => (
                "fast-forward",
                format!("Cannot fast-forward branch '{branch}'"),
                InterruptPolicy::Cancellable,
                format!("update {reference} {to} {from}"),
            ),
            Self::Delete { start } => (
                "rollback",
                format!("Cannot delete branch '{branch}' during cleanup"),
                InterruptPolicy::FinishCleanup,
                format!("delete {reference} {start}"),
            ),
        };
        RefTransaction {
            branch,
            reason,
            failure,
            policy,
            prepare: instruction.into_bytes(),
            purpose: Purpose::Commit,
            #[cfg(test)]
            before_check: None,
        }
    }
}

pub(super) fn with_locks(
    root: &Path,
    branch: &str,
    source: &Source,
    action: impl FnOnce(&HeldLocks<'_, '_>) -> Result<()>,
) -> Result<()> {
    let mut batch = Vec::new();
    let mut git_locked_head = None;
    for expected in source.expected(branch) {
        let (name, tip) = expected.target();
        verify(&mut batch, name, tip);
        if matches!(expected, super::source::Expected::Head(_)) {
            // Git also locks HEAD when verifying its symbolic referent.
            git_locked_head = Some(dunce::canonicalize(
                root.join(super::path_output(root, &["rev-parse", "--git-dir"])?),
            )?);
        }
    }

    RefTransaction {
        branch,
        reason: "reserve",
        failure: format!("Cannot reserve branch '{branch}'"),
        policy: InterruptPolicy::Cancellable,
        prepare: batch,
        purpose: Purpose::Reserve {
            source,
            git_locked_head,
            action: Box::new(action),
        },
        #[cfg(test)]
        before_check: None,
    }
    .run(root)
}

type Reservation<'a> = Box<dyn FnOnce(&HeldLocks<'_, '_>) -> Result<()> + 'a>;

enum Purpose<'a> {
    Commit,
    Reserve {
        source: &'a Source,
        git_locked_head: Option<PathBuf>,
        action: Reservation<'a>,
    },
}
struct RefTransaction<'a> {
    branch: &'a str,
    reason: &'static str,
    failure: String,
    policy: InterruptPolicy,
    prepare: Vec<u8>,
    purpose: Purpose<'a>,
    #[cfg(test)]
    before_check: Option<Box<dyn FnOnce() -> Result<()> + 'a>>,
}

impl RefTransaction<'_> {
    fn run(self, root: &Path) -> Result<()> {
        use std::io::{BufRead, BufReader, Write};
        let Self {
            branch,
            reason,
            failure,
            policy,
            mut prepare,
            purpose,
            #[cfg(test)]
            before_check,
        } = self;

        require_files_ref_storage(root)?;
        let before = super::Worktrees::available(root, branch)?;
        let common = dunce::canonicalize(before.common())?;
        prepare.extend_from_slice(b"\nprepare");
        let mut git = command(root);
        git.args([
            "update-ref",
            "-m",
            &format!("worktree-add: {reason}"),
            "--no-deref",
            "--stdin",
        ]);
        let status = crate::process::exchange(policy, &mut git, |mut input, output, child| {
            policy.check()?;
            let mut output = BufReader::new(output);
            let mut exchange = |instruction: &[u8], expected: &str| -> Result<()> {
                input.write_all(instruction)?;
                input.write_all(b"\n")?;
                let mut reply = String::new();
                output.read_line(&mut reply)?;
                ensure!(
                    reply.trim_end() == expected,
                    "Git did not confirm '{expected}' for branch '{branch}'"
                );
                Ok(())
            };
            exchange(b"start", "start: ok")?;
            exchange(&prepare, "prepare: ok")?;
            enum Completion {
                Commit,
                Release,
            }
            let (_reservation, completion) = child.while_prepared(|| {
                let (source, git_locked_head) = match &purpose {
                    Purpose::Commit => (None, None),
                    Purpose::Reserve {
                        source,
                        git_locked_head,
                        ..
                    } => (Some(*source), git_locked_head.as_deref()),
                };
                policy.check()?;
                let namespace = Namespace::checked(root, branch)?;
                let locks = CheckoutLocks::take(&common, git_locked_head)?;
                let reservation = HeldLocks {
                    root,
                    source,
                    child,
                    namespace,
                    locks,
                };
                #[cfg(test)]
                if let Some(before) = before_check {
                    before()?;
                }
                reservation.check()?;
                let completion = match purpose {
                    Purpose::Commit => {
                        policy.check()?;
                        Completion::Commit
                    }
                    Purpose::Reserve { action, .. } => {
                        action(&reservation)?;
                        Completion::Release
                    }
                };
                Ok((reservation, completion))
            })?;
            match completion {
                Completion::Release => exchange(b"abort", "abort: ok"),
                Completion::Commit => exchange(b"commit", "commit: ok"),
            }
        })
        .context(failure)?;
        ensure!(status.success(), "git update-ref failed ({status})");
        Ok(())
    }
}

#[test]
fn dangling_symbolic_refs_can_block_both_sides_of_a_namespace() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    super::run(root, &["init", "--template="]).unwrap();
    super::run(
        root,
        &["symbolic-ref", "refs/heads/base", "refs/heads/absent"],
    )
    .unwrap();
    super::run(
        root,
        &[
            "symbolic-ref",
            "refs/heads/topic/child",
            "refs/heads/absent",
        ],
    )
    .unwrap();
    let source = Source::Head(super::source::Head {
        reference: super::SymbolicHead::read(root).unwrap(),
        start: None,
    });
    let reserve = |branch| with_locks(root, branch, &source, |_| Ok(()));
    reserve("unrelated").unwrap();
    for branch in ["topic", "base/child"] {
        assert!(reserve(branch).is_err());
    }
}

#[test]
fn reservations_lock_unborn_symbolic_and_detached_heads() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    super::run(
        &root,
        &[
            "-c",
            "init.defaultRefFormat=files",
            "init",
            "-b",
            "main",
            "--template=",
        ],
    )
    .unwrap();
    let check = |start| {
        let source = Source::Head(super::source::Head {
            reference: super::SymbolicHead::read(&root).unwrap(),
            start,
        });
        with_locks(&root, "topic", &source, |_| {
            assert!(root.join(".git/HEAD.lock").is_file());
            assert!(root.join(".git/index.lock").is_file());
            Ok(())
        })
        .unwrap();
        assert!(!root.join(".git/HEAD.lock").exists());
    };
    check(None);
    super::run(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    )
    .unwrap();
    let start = super::run(&root, &["rev-parse", "HEAD"]).unwrap();
    check(Some(start.clone()));
    super::run(&root, &["checkout", "--detach"]).unwrap();
    check(Some(start));
}

#[test]
fn a_new_checkout_during_a_prepared_deletion_keeps_the_branch() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    super::run(&root, &["init", "-b", "main", "--template="]).unwrap();
    super::run(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    )
    .unwrap();
    super::run(&root, &["branch", "topic"]).unwrap();
    let start = super::run(&root, &["rev-parse", "HEAD"]).unwrap();
    let mut transaction = Change::Delete { start: &start }.transaction("topic");
    transaction.before_check = Some(Box::new(|| {
        super::run(
            &root,
            &["worktree", "add", "--no-checkout", "later", "topic"],
        )?;
        Ok(())
    }));
    let result = transaction.run(&root);
    assert!(root.join("later/.git").is_file());
    assert!(result.is_err());
    assert_eq!(
        super::run(&root.join("later"), &["rev-parse", "HEAD"]).unwrap(),
        start
    );
}

#[test]
fn reftable_cannot_use_file_locks_to_protect_a_prepared_edit() {
    let dir = tempfile::tempdir().unwrap();
    let init = super::raw(
        dir.path(),
        &["init", "--template=", "--ref-format=reftable"],
    )
    .unwrap();
    if init.status.code() == Some(129) {
        return;
    }
    super::check_output(init, "init").unwrap();
    let error = require_files_ref_storage(dir.path()).unwrap_err();
    assert!(error.to_string().contains("reftable"), "{error:#}");
}
