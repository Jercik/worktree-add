This file is generated. To change it, edit the shared rules or this repository's `.agents/rules/`, then regenerate it.

# Rule: Read the Startup Files First

Read @README.md before taking any action.

# Rule: Execute Commands from Arrays, Not Strings

Keep each argument in a separate array element. Quotes stored inside a string don't group words when Bash expands it.

```bash
cmd=(formatter --write --)
"${cmd[@]}" "$file"
```

Pass values as arguments, never as part of the program given to `sh -c`, `bash -c`, `eval` or `ssh host`. Even a trusted filename can contain shell syntax.

```bash
# Log both formatter output and xargs diagnostics.
find . -type f -name '*.js' -print0 | xargs -0 -r "${cmd[@]}" >> format.log 2>&1

# To log only the formatter, redirect inside a fixed shell program.
find . -type f -name '*.js' -print0 | xargs -0 -r sh -c 'exec "$@" >> format.log 2>&1' _ "${cmd[@]}"
```

`-r` prevents GNU `xargs` from running the formatter when no files match. The `_` fills `$0` so `"$@"` starts with the executable.

SSH joins remote command arguments with spaces and the remote shell parses that text again. A local array alone cannot preserve argument boundaries there. Keep the remote command fixed. If it needs a variable argument, have a remote script read the value from stdin and pass it as a quoted argument. For a command that accepts stdin directly: `printf '%s' "$value" | ssh host consume-value`.

# Rule: File Naming Matches Contents

Name the file for its primary export, operation or domain role. Split unrelated responsibilities. Avoid generic names like `utils`. Add a role suffix only when it distinguishes modules, such as a CLI and the operation it calls.

Follow toolchain requirements first, then language rules, then the repository's conventions for similar files. Use kebab-case for TypeScript and JavaScript unless the toolchain requires another name.

# Rule: Separate the Functional Core from the Imperative Shell

Keep business decisions in pure functions. If testing a decision requires a database or clock, extract a function that takes the relevant values as arguments. Keep I/O and changes to external state in the calling code (the imperative shell).

For example, the imperative shell fetches users, reads the clock and sends emails. Pure functions use the cutoff time to select expired accounts, exclude free trials and compose the messages.

# Rule: Parse, Don't Validate

Parse external input at the boundary. Return a domain type that preserves what the parser established rather than a boolean that leaves callers to check again.

For example, make `placeOrder` accept a `PositiveQuantity` instead of an unchecked number.

# Rule: Keep Routine Runs Off External Hosts

With warm caches, routine runs must survive an hour without third-party hosts.

When changing, debugging or reviewing how builds, CI, hooks, releases or scheduled jobs get their inputs:

- Call the Skill tool with `routine-run-dependencies`.
- If the repository is on `code.j4k.dev`, also call the Skill tool with `forgejo` for mirror and registry rules.

Without a Skill tool, read those skills directly.

# Rule: No Changelogs in Your Own Code

Create no changelog or release-notes files (`CHANGELOG.md`, `RELEASE_NOTES.md`, `.changeset/`, `changelog.d/`) and write no changelog entries: the commit message and pull request description carry the history of a change.

When you find an existing one in the repository's own code, move any standing facts it still carries into the package's current documentation in present tense, then delete it. Standing facts are things like upgrade order or rollback limits for versions still in use.

Forks of upstream projects and vendored third-party code keep upstream's convention.

# Rule: Apply the Test Guidelines

When deciding what to test, writing or reviewing tests, or fixing a bug even without test changes:
Call the Skill tool with `test-guidelines`.
If that tool isn't available, load the skill directly.

# Rule: Use `repoq` for Queries and PR Creation, Git and Forge CLIs for Other Changes

Use `repoq` for repository queries instead of parsing Git or forge CLI output. Prefer `--json` where supported. Check `repoq <command> --help` for the command's inputs and limitations.

Open pull requests with `repoq pr create`. Supply the body with `--body-file <path>` or use `--body-file -` for stdin. Whenever a heredoc supplies the body, even through a file, quote the delimiter (`<<'EOF'`) to prevent shell expansion.

Use Git for commits, pushes and local merges. For other forge changes, including merging pull requests and editing issues or releases, use `gh` for GitHub or `fgj` for Forgejo. With `fgj pr merge`, pass `--merge-method squash` unless the repository requires another method. Omitting the flag requests a merge commit.

If `repoq` is missing, report that instead of installing it or using `npx`.

# Rule: Upgrade Dependencies with `cargo update`

Run `cargo update` from inside the Cargo project you intend to upgrade. It updates the whole workspace's `Cargo.lock` within the existing SemVer ranges, even from a member directory. Use `cargo update -p <package>` for a specific dependency. Edit `Cargo.toml` only to change the range itself, such as bumping `serde = "1.0"` to `serde = "2.0"`.

With Cargo's default caret requirements, `"0.12"` allows `0.12.x` but not `0.13.0`, and `"0.0.3"` excludes even `0.0.4`.

# Rule: Make Rust Failures Visible

Outside tests:

- Never call `.unwrap()`, even on a mutex or a valid literal. Handle the failure, return it with `?`, or use `.expect("...")` stating why the value must exist.
- Never panic in `Drop`: a second panic during unwinding aborts the process. Never panic in a thread or task that handles signals: it can leave the program unable to shut down.
- Recover a poisoned lock with `PoisonError::into_inner` only if you know the protected data is still valid or you rebuild it before use. Otherwise, stop the affected operation and report the failure without using the data. In `Drop`, use the stderr helper below and continue any independent cleanup. In a signal task or thread, notify the caller so it can shut down safely.
- Never slice a string or look up a map key with `[...]`. Index or slice an array, slice or `Vec` with `[...]` only where Clippy can prove the position is in bounds, such as a constant index into a fixed-size array. A bounds check beforehand does not count. Otherwise use an iterator, `.get()`, `split_once` or a slice pattern, and handle the missing case. Where code computes many array or slice positions itself, such as a pixel loop, put `#[allow(clippy::indexing_slicing, reason = "...")]` on the smallest function or module and state what keeps the indexes in bounds.
- Return, handle or log every `Err`. Except as the next point allows, never drop one with `let _ =`, `_ =`, `drop(...)`, an unused `_name` or an empty `Err(_)` arm, even where Clippy misses it. Skip an `Err` with `if let Ok(...)`, or turn it into `None` or a default, only when every possible error means the value is absent or invalid, as when parsing text. This also applies when Clippy suggests `if let Ok(...)` in place of an empty `Err(_)` arm. For files, processes, locks, databases, tasks and signal handlers, treat only the expected kind, such as `NotFound`, as absence.
- Prefer an operation that cannot fail, such as `watch::Sender::send_replace` over `send`, to discarding its error. A clean-up guard, such as `tempfile`'s or Tokio's `kill_on_drop`, can fail but hides it: use one only where a leftover is harmless and no later step needs the clean-up finished. As a last resort, put `#[expect(clippy::let_underscore_must_use, reason = "...")]` on the one `let _ =` statement and say why the failure needs no response.
- When writing command results or confirmations to stdout (except in build scripts), check writer setup, each write and the final flush. On Unix, `io::stdout()` can hide `EBADF` when stdout is read-only. Use a writer that reports the error, for example by cloning the descriptor with `io::stdout().as_fd().try_clone_to_owned().map(File::from)`. Use `write!` or `writeln!` for formatted output, not `print!` or `println!`, which can panic or lose output.
- If stdout only confirms a successful change the command cannot undo, such as sending a message, keep the successful exit status even if writer setup, a write or the flush fails. This includes a closed pipe. Report the error through the program's stderr helper so nobody repeats the change.
- For other command results, such as a report or a query response, return stdout errors so the command exits unsuccessfully. If the reader closed the pipe, finish any change already started, then exit with the status the command documents, or 141 if it documents none. Check for that where stdout is written: `BrokenPipe` from a child process or socket is a failure.
- Define one stderr helper per program for diagnostics that must not interrupt the caller. Have it ignore a failed write under the `#[expect]` above. Use it for failed confirmations, in a service, a spawned thread or task, a `Drop` or while holding a lock. Use `eprintln!` only on a command's main thread, for a message the command can safely stop at: it panics when the write fails.
- Never lock or write from a raw signal handler, such as one installed with `sigaction`: it can deadlock with the code it interrupted. Have it only notify a thread or task that does the work, as `signal-hook` iterators and Tokio's signal streams do.
- Wait for a service's long-lived tasks alongside its stop signal. If one ends early, log why and stop the program with a failure status: checking tasks only at shutdown leaves a broken service running. Treat a client disconnecting as normal, and log other connection errors.

Everywhere, including tests:

- Give every `#[allow]` and `#[expect]` a `reason`. First try to change the code so it needs neither.
- Match enums defined in the same repository without a catch-all arm, so a new variant fails to compile until each match handles it. Exception: include the catch-all Rust requires for a `#[non_exhaustive]` enum from another crate, even in the same repository.
- Return an error enum when a caller handles some failures differently from others. When every failure is only reported, use `anyhow` with `.context("...")` naming the file, URL or command involved. Where a repository decision rules out third-party crates, or the repository root has `scripts/build-native-executables.ts` and the crate is in the root Cargo workspace, put that detail in a standard library error instead.

# Rule: Isolate Unsafe Rust

Before writing `unsafe`, look for a safe standard library or crate API. If none fits, isolate the unsafe code in a small module and allow it there with `#![allow(unsafe_code, reason = "...")]`. The managed Clippy checks, where a repository has them, reject unsafe code that no `allow` covers. If `Cargo.toml` sets `unsafe_code = "forbid"`, no `allow` can override it. Ask the user before lowering that level. Follow a repository decision that limits unsafe code further.
