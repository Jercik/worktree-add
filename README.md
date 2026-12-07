# worktree-add

Source: https://code.j4k.dev/j4k-oss/worktree-add. github.com/Jercik/worktree-add is a read-only mirror; open issues and pull requests on the Forge.

Create a Git worktree next to your current repo for a branch, copy useful local files, install deps, and open it in your apps.

## Install

On Apple Silicon Macs, download the archive ending in `aarch64-apple-darwin.tar.gz` from the [latest release](https://code.j4k.dev/j4k-oss/worktree-add/releases/latest). Extract `worktree-add` to a directory on your `PATH`.

To build from source instead, run this from a checkout of the release you want:

```sh
cargo install --locked --path .
```

If you installed an earlier version with npm or pnpm, remove it with the same package manager before switching. For example, run `npm uninstall -g @j4k-oss/worktree-add` for the scoped npm package. Version 3 and later run as a native executable; replace any `npx` invocation with `worktree-add`.

From inside the repository where you want a worktree:

```sh
worktree-add feature/login-form
```

## What it does

Running `worktree-add <branch>` from inside a repo:

1. Normalizes `<branch>` by removing one prefix: `origin/foo`, `remotes/origin/foo`, `refs/remotes/origin/foo` and `refs/heads/foo` all name `foo`, and `refs/heads/origin/foo` names the local branch `origin/foo`.
2. Refuses if that branch is already checked out in any worktree.
3. Picks a destination next to your current repo: `../<repo>-<safe-branch>`.
   - If the current checkout is a submodule inside a parent repo, it places the new worktree outside the parent repo so it does not show up as an untracked directory there.
4. If the destination exists, pass `--interactive` to be prompted for confirmation, or `--yes` to move it to the system trash without prompting. Without either flag, the command exits. The destination is moved to the trash only after every check against `origin/` has passed, so a refused run leaves it in place.
5. Fetches `origin/<branch>` and refreshes your local branch when safe:
   - fast-forwards the local branch, once the destination is cleared, if it’s strictly behind `origin/<branch>`
   - warns and keeps the local branch as-is if it’s ahead
   - exits with recovery steps if local and remote have diverged
6. Creates a git worktree:
   - reuses an existing local branch
   - or creates a tracking branch from `origin/<branch>`
   - or creates a new branch from the current `HEAD` (only when the branch does not exist on `origin/`, or when you pass `--offline` and `origin/` can’t be reached)
   - before creating a new branch from `HEAD`, it checks the branch you are on against `origin/` and exits if that branch is behind, so new work doesn't start from outdated code. Update the branch and retry, or pass `--allow-stale` to create the branch anyway. A detached `HEAD` and a branch that doesn't exist on `origin/` are not checked.
   - On macOS, matching tracked files can share disk blocks with your current checkout on the same APFS volume. Editing either file leaves the other alone. Git uses its ordinary checkout when sharing would change the result, for example in a sparse checkout or when a file needs line-ending conversion.
7. Copies untracked / ignored files into the new worktree, skipping heavy stuff
   (`node_modules`, `dist`, `.next`, caches, virtualenvs, etc.).
   - On the same APFS volume, copies of regular files share disk space until you edit them. Edits in one worktree do not change the other. Where cloning is unavailable, the files are copied normally.
   - It also skips any directory that has its own `.git` (a nested clone or linked worktree, such as third-party sources under an ignored directory), so a worktree doesn't carry full copies of other repositories. Each skipped directory is named on stderr, for example `Skipping sources/codex (nested git repository).`
8. Detects your package manager and installs dependencies with lockfile‑safe flags
   (`npm ci`, `pnpm install --frozen-lockfile`, `yarn install --immutable`, etc.).
9. If the project uses Next.js and supports it, runs `next typegen`.
10. Opens the new worktree if you passed `--app` or `--open`.

Pass `--no-copy` to skip copying untracked and ignored local files. Combine it with `--no-setup` to create a worktree without copying local files or running project setup.

Pass `--no-setup` to skip dependency installation and Next.js type generation, including their detection. Branch creation, local file copying and app opening still run unless separately disabled; ordinary Git hooks still apply. Run any needed setup yourself afterward.

Your original checkout is left untouched.

If a later step fails or you interrupt the run, the tool removes the new worktree. Once the worktree is removed, it also deletes the branch if this run created it (from `HEAD` or from `origin/<branch>`) and the branch still points at the commit it was created at. Its `branch.<branch>.*` config goes back to what it was before the run: the tracking settings the run added are removed, and any values you had set are kept. A branch that existed before the run, gained commits, or is checked out in another worktree is kept.

## Requirements

- Git with `git worktree` support
- Git 2.42 or newer to create a worktree in a repository with no commits yet. Older versions exit with an error that names the requirement.
- A package manager when `package.json` is present, unless you pass `--no-setup`
- Git credentials configured for `origin/` (the tool is non-interactive and won’t prompt for authentication)

## Usage

```bash
# inside /my/path/my-app
worktree-add <branch> [options]
```

Run this inside an existing worktree of your project—the tool discovers the repo root from your current directory and creates the sibling worktree next to it.
If that checkout is a submodule inside a parent repo, the new worktree is created outside the parent repo instead.

Example:

```bash
# inside /my/path/my-app
# reuses a local branch, tracks origin/<branch> if it exists, otherwise creates a new branch from current HEAD
worktree-add feature/login-form
```

Run `worktree-add --help` for all options.

A new branch from the current HEAD is created only when the branch does not already
exist locally or on `origin/`. If `origin/` can’t be reached and the branch doesn’t exist locally, the tool aborts unless you pass `--offline`.

Destination directory (assuming repo named `my-app`):

```text
/my/path/my-app                     # current checkout
/my/path/my-app-feature-login-form  # new worktree for branch "feature/login-form"
```

## Choose a local branch

To create a worktree for the local branch with the newest tip commit, skip
branches that are already checked out. The full `refs/heads/` name keeps a
local branch such as `origin/example` from being read as `origin`'s `example`:

```bash
ref=$(git for-each-ref --sort=-committerdate \
  --format='%(if)%(worktreepath)%(then)%(else)%(refname)%(end)' refs/heads \
  | awk 'NF && !seen { print; seen = 1 }')
if [ -n "$ref" ]; then
  worktree-add "$ref"
fi
```

For the first available feature branch by name, use `--sort=refname` and
`refs/heads/feature/` instead.

## App control

After creating the worktree, the tool can open it in one or more apps. Nothing is opened by default.
App names can launch programs on your machine, so use only values you trust. The command rejects names containing control characters.
Arguments are not parsed: values like `code -w` are treated as part of the app name and will likely fail.

1. `--app <name>` flag (repeatable): `worktree-add feature/foo --app ghostty --app code`
2. `-o, --open`: `worktree-add feature/foo --open`
3. `WORKTREE_ADD_APP` env var (comma-separated): the app list used by `--open`

`--app` takes priority over `--open` / `WORKTREE_ADD_APP`.
`WORKTREE_ADD_APP` does not open anything on its own; pass `--open` to use it.
If `--open` is set and no apps are configured, the destination is opened with the OS default handler.
To explicitly open nothing even when `--open` is set, pass `--app ""`.
Whitespace-only values like `--app "   "` are treated as absent and do not override `WORKTREE_ADD_APP`.

If launching an app fails to start, the worktree remains created.

Platform note: on macOS the app value is passed to `open -a`, so use an application name like `Visual Studio Code` (or an `.app` path). On Linux/Windows it’s typically treated as an executable name/path.

Terminal-based editors (vim/nvim/nano) are not supported via `--app` — apps are launched detached from the current terminal.

Tip: set default apps for `--open` in your shell profile, then pass `-o` when you want them. In bash or zsh:

```bash
worktree-add() { WORKTREE_ADD_APP=ghostty,code command worktree-add "$@"; }
# worktree-add feature/foo     # create only
# worktree-add feature/foo -o  # create and open in Ghostty + VS Code
```

Add it to your shell profile:

- zsh: `~/.zshrc` or `~/.zprofile`
- bash: `~/.bashrc` or `~/.bash_profile`

In fish, that syntax is a parse error. Add this function to `~/.config/fish/config.fish` instead:

```fish
function worktree-add
    env WORKTREE_ADD_APP=ghostty,code worktree-add $argv
end
```

## Agent rule

If you are an automated agent, read and follow `AGENTS.md` (and `CLAUDE.md` if present) at the repo root before making changes.

## License

MIT
