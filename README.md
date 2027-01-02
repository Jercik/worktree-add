# worktree-add

Source: https://code.j4k.dev/j4k-oss/worktree-add. The [GitHub mirror](https://github.com/Jercik/worktree-add) is read-only. Open issues and pull requests on the Forge.

Create a Git worktree for a branch, copy useful local files, install dependencies, and open it in your apps.

## Install

Choose one installation method. Before switching from a global npm or pnpm install to Homebrew or a standalone binary, remove the old command with the same package manager, for example `npm uninstall -g @j4k-oss/worktree-add`.

On an Apple Silicon Mac running macOS 15 (Sequoia) or later, install with Homebrew:

```sh
brew tap j4k-oss/tools https://code.j4k.dev/j4k-oss/homebrew-tools.git
brew trust --formula j4k-oss/tools/worktree-add
brew install j4k-oss/tools/worktree-add
worktree-add --version
```

To install a standalone binary, download the archive for your system from the [latest release](https://code.j4k.dev/j4k-oss/worktree-add/releases/latest) and extract `worktree-add` to a directory on your `PATH`:

- Apple Silicon on macOS 15 or later: `aarch64-apple-darwin`
- Linux with glibc on ARM64: `aarch64-unknown-linux-gnu`
- Linux with glibc on x86-64: `x86_64-unknown-linux-gnu`

The macOS binary is not notarized. If macOS blocks it, build from source instead.

For a project install on those platforms, [configure the npm registry](https://code.j4k.dev/j4k-oss/npm-tools#install-a-published-tool), then run `pnpm add -D @j4k-oss/worktree-add@^3.1.0` and `pnpm exec worktree-add --version`.

To build from source, check out the release you want. In that checkout, run `rustc --version` and compare the result with the minimum Rust version listed under `rust-version` in `Cargo.toml`. If you use rustup, it normally selects the toolchain in `rust-toolchain.toml` for you.

Then install from the same directory:

```sh
cargo install --locked --path .
```

## What it does

Running `worktree-add <branch>` from inside a repo:

1. Normalizes `<branch>` by removing one prefix: `origin/foo`, `remotes/origin/foo`, `refs/remotes/origin/foo` and `refs/heads/foo` all name `foo`, and `refs/heads/origin/foo` names the local branch `origin/foo`.
2. Stops if the branch is checked out or reserved by a rebase or bisect in any worktree. Also rejects symbolic local branch names and conflicts such as creating `feature/login` when `feature` exists.
3. Picks a destination beside your current checkout: `../<name>-<safe-branch>`. The name usually comes from the main worktree’s directory.
   - From a linked worktree without a shared `core.worktree` setting, the tool uses the directory name from the first path in `git worktree list`. For example, with a main checkout named `split` and separate Git metadata at `store/.git`, Git lists `store` first, so `topic` goes to `../store-topic`.
   - Without a shared `core.worktree` setting, if the first path is the shared Git directory itself, the tool uses the current checkout’s name instead. For example, from `dev` linked to a bare repository, `topic` goes to `../dev-topic`.
   - For a submodule, the destination sits beside the outermost parent repository, not inside it.
4. Checks the requested branch before replacing anything at the destination:
   - If the branch exists on `origin`, the tool checks that `remote.origin.fetch` maps it to `origin/<branch>`, then fetches it.
     - A missing, conflicting or excluded mapping or a symbolic fetch destination stops the run before replacement.
     - For a new tracking branch, use full names on both sides, for example `+refs/heads/*:refs/remotes/origin/*`. A short source can break `git push`. A short destination can make `git status` report the upstream as gone.
     - An ambiguous short source also stops the run. For example, if `topic` could also name a tag, use `refs/heads/topic` in the fetch mapping.
     - If a local branch also exists, the tool checks whether it can fast-forward. It keeps an ahead branch and stops before replacement if the branches have diverged.
   - With a local branch, the tool warns and uses it if the initial origin query, fetch command or ahead/behind count fails. Without one, a failed fetch stops the run. After a successful fetch, the tool checks the exact branch name on `origin` again. It stops if it cannot verify that commit locally or update the remote-tracking ref to match it, even with a local branch.
   - If neither branch exists, the tool plans to branch from `HEAD`. It checks your current branch against the same branch on `origin` unless `HEAD` is detached or the current branch has no counterpart there. If your current branch is behind, update it and retry, or pass `--allow-stale` to skip this check.
   - If the requested branch is missing locally and the query for that branch on `origin` fails, the tool stops unless you pass `--offline`. With that flag it can branch from `HEAD` without checking freshness. The flag does not skip the query or bypass a failed fetch.
5. If the destination exists, the tool stops unless you approve moving it to the system trash.
   - In a non-bare repository without a shared `core.worktree` setting, running from a linked worktree never replaces an existing destination. Run from the main checkout instead. This can change the destination path.
   - Back up staged changes outside the destination before replacing a linked worktree. For one registered with this repository, the tool moves the directory and the Git registration to trash separately. The registration includes the index and can include submodule data. For a worktree from another repository, only the directory goes to trash. Its registration stays in the other repository, where Git can prune it.
   - The tool first moves the destination into a private temporary directory beside it, then moves it to trash. Trash receives the temporary path, not the original one. The tool prints both paths. If you need files from trash, see [Recover files after replacement or interrupted cleanup](#recover-files-after-replacement-or-interrupted-cleanup) before restoring anything.
   - On macOS and Linux, if the move to trash fails, the tool tries to put the destination back without overwriting anything. If that fails too, see [Recover files after replacement or interrupted cleanup](#recover-files-after-replacement-or-interrupted-cleanup) before opening the saved directory.
   - If this repository lists the destination as a linked worktree but its `.git` file is missing, the tool stops even if the directory is empty. A moved checkout can still use the old index. Repair the registration of any moved checkout. Only prune registrations you’ve confirmed are abandoned.
   - If Git can’t locate a linked worktree, the tool checks for nested `.git` files before replacing a directory or rolling back a checkout. If it finds one, it stops. Repair the registration before retrying.
   - Check for nested checkouts from unrelated repositories before approving a replacement. They can move to trash with their parent directory. If this repository has locked the destination, unlock it only after confirming replacement is safe. A lock in another repository won’t stop this tool from moving the directory to trash.
   - Before approving replacement, check the destination with `--dry-run` from the checkout you’ll use. `feature/x` and `feature-x` map to the same directory. The preview shows the steps after approval without prompting or moving anything. It skips fetching, so it can’t tell you whether the local and remote branches have diverged.
   - To approve at a prompt, run with `--interactive` and terminal stdin outside CI. With `CI=1` or `CI=true` (case-insensitive), or without terminal stdin, replacement requires `--yes`.
   - `--yes` skips only the prompt. All safety checks still apply.
6. Creates a Git worktree:
   - It reuses an existing local branch, applying any planned fast-forward after clearing the destination.
   - Otherwise it creates a tracking branch from `origin/<branch>` or a new branch from `HEAD` as determined in step 4. If the starting point would be `HEAD` but it has no commit, the checkout starts on an orphan branch. Its name appears in `git branch --list` after the first commit. If another reference such as a tag named `HEAD` supplies a commit instead, worktree-add stops before creating the checkout.
   - On macOS, matching tracked files can share disk blocks with your current checkout on the same APFS volume. Editing either file leaves the other alone. Git uses its ordinary checkout when sharing would change the result, for example in a sparse checkout or when a file needs line-ending conversion.
7. Copies untracked and ignored files into the new worktree unless you pass `--no-copy`. It skips some generated files and directories by name, including `node_modules`, `dist` and `.next`. Large files can still be copied.
   - If a local file conflicts with the new checkout, the tool keeps the version from the checkout. Use `--verbose` to see skipped conflicts.
   - On macOS, copies of regular files on the same APFS volume can share disk space until you edit them. If cloning fails, the tool can copy the data normally. Edits in one worktree leave the other unchanged.
   - It also skips any directory that contains a `.git` entry, so a worktree doesn't carry full copies of nested clones or linked worktrees, such as third-party sources under an ignored directory. The tool doesn't check that the entry belongs to a working repository, so a stray or broken `.git` also causes a skip. It warns on stderr, for example `Skipping sources/codex (contains a .git entry).`
8. Checks the new worktree’s root `package.json` and installs dependencies unless you pass `--no-setup`.
   - With no root `package.json`, setup skips installation and type generation, even if a subdirectory has a manifest.
   - `--no-setup` skips installation, Next.js type generation and detection for both. Other steps run as usual, and ordinary Git hooks still apply. Add `--no-copy` to skip copying local files too. Run any needed setup yourself afterward.
   - With a root `package.json`, setup stops before installation if it can’t read that file as a JSON object. Setup uses the detected package manager. Some declarations, including the exact values `yarn@berry` and `pnpm@6`, stop setup. For an unrecognized name, detection continues with lockfiles and ancestor directories and defaults to npm if it finds no manager.
   - If detection reports Rush or finds `rush.json` in the project or an ancestor it checks during installation, pass `--no-setup`, then run `rush install` in the new worktree.
9. After installation, runs `next typegen` if it detects a Next.js app and confirms that the installed CLI supports the command. Use `--dry-run` to see the checks without running them.
10. Tries to open the new worktree only on request. See [App control](#app-control).

## Requirements

- Git 2.18 or newer. To preview a partial clone without downloading missing objects, use Git with `--no-lazy-fetch` support. If your Git lacks that option, the preview stops. If an indexed `.gitignore` is unavailable locally, fetch the missing object or preview with `--no-copy`.
- To replace a destination, fast-forward or delete a newly created branch during cleanup: Git 2.27 or newer and `files` ref storage. With `reftable`, the tool cannot block concurrent branch switches, so it refuses replacement and fast-forward and leaves any newly created branch for you to inspect after a failure.
- Creating a worktree on an orphan branch when `HEAD` has no commit requires Git 2.42 or newer, even if other branches have commits. With older Git, `worktree-add` reports this requirement and exits. You don’t need Git 2.42 to start from a commit on a local branch or on `origin`.
- A package manager when `package.json` is present at the new worktree root, unless you pass `--no-setup`
- If `origin` requires authentication, configure credentials ahead of time for remote access. Git terminal prompts are disabled.

## Usage

Wait for other branch or worktree operations to finish before starting, and don’t start new ones until `worktree-add` exits. Git cannot lock out new registrations between the last check and a branch change or a move to trash.

Wait for `worktree-add` to exit before editing files in the new worktree or the branch’s tracking settings. Cleanup after a failure or interruption can discard uncommitted changes. Cleanup can also undo a tracking edit of yours that sets the same value `worktree-add` wrote.

```bash
# inside /my/path/my-app
worktree-add feature/login-form
```

Run this from any directory inside your checkout. Use `worktree-add --help` to see all options.

In this example, `/my/path/my-app` is the main worktree:

```text
/my/path/my-app                     # current checkout
/my/path/my-app-feature-login-form  # new worktree for branch "feature/login-form"
```

## Choose a local branch

This example needs Git 2.23 or newer for `%(worktreepath)`. It selects the local branch with the newest tip commit among those
not already checked out, excluding symbolic aliases. The full `refs/heads/` name keeps a
local branch such as `origin/example` from being read as `origin`'s `example`:

```bash
ref=$(git for-each-ref --sort=-committerdate \
  --format='%(if)%(worktreepath)%(symref)%(then)%(else)%(refname)%(end)' refs/heads \
  | awk 'NF && !seen { print; seen = 1 }')
if [ -n "$ref" ]; then
  worktree-add "$ref"
fi
```

For the first feature branch by name that isn’t checked out, use `--sort=refname` and
`refs/heads/feature/` instead. If Git has reserved the selected branch for an operation, choose another.

## App control

By default, the tool creates the worktree without opening it. Use only app names you trust. Each name can launch a program.

- On macOS, use an application name such as `Visual Studio Code` or an `.app` path. Opening a worktree requires `open` on your `PATH`. The tool uses `open -a` for named apps.
- On Linux, use an executable name or path. Using the default handler without a configured app requires `xdg-open` on your `PATH`.
- On Windows, opening a worktree requires `powershell.exe`. Use an executable name or path. A document path can open the document in its associated program instead.

Choose a graphical app. The tool starts apps detached from the terminal, so terminal editors such as Vim are not supported. Pass a name without arguments: the tool treats `code -w` as one name.

To preview, put `--dry-run` before `--app`. In `--app --dry-run`, the tool treats `--dry-run` as the app name and runs normally.

Choose one command to create and open the worktree for `feature/foo`:

- **Choose apps for this run.** Repeat `--app <name>` for each app. For example, on Linux: `worktree-add feature/foo --app ghostty --app code`.
- **Use your defaults.** The shell functions below override any exported app list. If you use one, edit its list. Otherwise, you can first export `WORKTREE_ADD_APP` as a comma-separated list of app names. Run `worktree-add feature/foo --open` (or use `-o`).

The tool trims surrounding whitespace. If any `--app` names remain after trimming, the tool uses only those names. It skips names that still contain control characters without falling back to `WORKTREE_ADD_APP` or the OS default handler.

If no names remain, a literal `--app ""` suppresses `--open`. Nonempty values that trim to an empty string, such as `--app "   "`, do not suppress it.

If no names remain and you didn’t pass a literal `--app ""`, `--open` uses the names in `WORKTREE_ADD_APP`. If that list is empty, the OS default handler opens the destination. Setting `WORKTREE_ADD_APP` alone does not open anything.

Launch failures leave the worktree in place. The tool warns if it cannot start the launcher or app. On Linux, it does not wait for the executable or `xdg-open` to finish. If either starts but then fails, you won’t see a warning from `worktree-add`.

To set defaults, replace `ghostty,code` inside the single quotes in the function for your shell. Keep the quotes so names with spaces stay together, for example `WORKTREE_ADD_APP='Visual Studio Code'` on macOS.

For Bash or zsh:

```bash
worktree-add() { WORKTREE_ADD_APP='ghostty,code' command worktree-add "$@"; }
# worktree-add feature/foo     # create only
# worktree-add feature/foo -o  # create and open in Ghostty + VS Code
```

Put the function in the startup file your interactive shell reads:

- For zsh, use `~/.zshrc`.
- For non-login Bash, use `~/.bashrc`. For login Bash, make sure your login profile (for example, `~/.bash_profile`) sources `~/.bashrc`.

For fish, add this function to `~/.config/fish/config.fish` instead:

```fish
function worktree-add
    env WORKTREE_ADD_APP='ghostty,code' worktree-add $argv
end
```

Start a new shell to load the function.

## Terminal control, interruptions and failure recovery

To block concurrent branch switches, `worktree-add` locks the index and `HEAD` of existing worktrees during fast-forward, branch cleanup and the move of an existing destination to trash. If another Git operation holds a lock, let it finish before retrying.

On Unix, sending SIGINT or SIGTERM to `worktree-add` allows cleanup before exit (130 and 143 respectively). The first signal asks the current step to stop where it’s safe to do so. Cleanup, including deleting a branch the tool created, can continue. A second signal can force a stop, including during a blocked rollback or, on macOS, a blocked move to trash. Repeated signals can force an exit without cleanup, even if a hook left a pipe open.

While another command has the terminal, Ctrl-C goes to that command and its foreground processes, not to `worktree-add`. This includes Git hooks, dependency installers and Next.js type generation. Ctrl-C can interrupt a rollback while one of its commands has the terminal. If a command handles the signal itself, `worktree-add` sees its exit code as an ordinary result and can continue instead of exiting 130. During the Yarn version and Next.js help checks, `worktree-add` keeps the terminal.

Run `worktree-add` in the foreground. If a background installer stops to read the terminal, the tool ends that child job and reports an error.

In a shell with job control, use Ctrl-Z to suspend a directly launched foreground command and `fg` to resume it. In a script or pipeline, press Ctrl-Z again if the prompt doesn’t return. A suspended command may need to resume before it can process a pending signal.

### Cleanup after a failure or interruption

The tool leaves any registered checkout at the destination if `git worktree add` fails, including in a checkout hook or after an interruption, or if the tool can’t confirm the new checkout’s registration. Another process may have created that checkout. Inspect `git worktree list` and the destination before retrying.

Once the tool has confirmed the registration, if a later step fails or you interrupt the run, the tool tries to move the new worktree into a private sibling directory for removal. It checks the directory, registration and checked-out branch before and after the move. If `worktree-add` detects initialized submodules, it stops before the move and leaves the checkout and its branch in place. If cleanup stops, inspect the reported paths and `git worktree list` before retrying. Another checkout may now occupy the original path. Remove only a checkout you can identify as this run’s, after saving work in it and its submodules.

During cleanup after a failure or interruption, the tool tries to delete a branch it created from `HEAD` or `origin/<branch>` if it still points at its starting commit. It keeps a branch that existed before the run, now points to a different commit or is checked out or reserved by an operation elsewhere. Cleanup does not undo a fast-forward. After deleting the branch, cleanup can restore a previous tracking value if the current value still matches the planned write, even if the post-write check failed.

### Find a saved directory after an interruption

A forced exit can leave the old destination or the new checkout in a hidden `.worktree-add-*` directory beside the destination. If automatic recovery fails, check the path in the error’s `Inspect '…' for recovery` line. Before opening a saved directory, see [Recover files after replacement or interrupted cleanup](#recover-files-after-replacement-or-interrupted-cleanup).

If replacement of a linked worktree registered here stopped after moving the directory, check its Git registration before restoring or retrying. It may still hold the index and submodule data.

### Check for stale locks and unfinished cleanup

A forced exit can leave Git lock files behind. Remove only the stale lock named in the error, and only after checking that no Git or `worktree-add` process is using it.

If Git never confirmed creating a branch, inspect `git branch --list` before retrying. The tool leaves branches of uncertain ownership untouched.

## Recover files after replacement or interrupted cleanup

Don’t run Git in a saved checkout in a `.worktree-add-*` directory or in trash: an old `.git` file can point to the new checkout’s index. Copy only the files you need, excluding `.git`.

If the saved directory is still beside the destination, leave it in place while you copy files. Git may still have a worktree registered at that path.

To recover from trash, move the saved directory to a separate location by hand before copying files. The trash’s restore action may put it back at the temporary path instead of the original destination. The tool normally removes the temporary directory. You may be unable to restore the destination or any trashed registration to its original location.

## After a stable release

After the release archives are available, [update the Homebrew formula](https://code.j4k.dev/j4k-oss/homebrew-tools#update-a-formula) and [publish the new npm version](https://code.j4k.dev/j4k-oss/npm-tools#publish-a-package).

## License

MIT
