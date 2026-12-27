# worktree-add

Source: https://code.j4k.dev/j4k-oss/worktree-add. github.com/Jercik/worktree-add is a read-only mirror; open issues and pull requests on the Forge.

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

To build from source instead, run this from a checkout of the release you want:

```sh
cargo install --locked --path .
```

From inside the repository where you want a worktree:

```sh
worktree-add feature/login-form
```

## What it does

Running `worktree-add <branch>` from inside a repo:

1. Normalizes `<branch>` by removing one prefix: `origin/foo`, `remotes/origin/foo`, `refs/remotes/origin/foo` and `refs/heads/foo` all name `foo`, and `refs/heads/origin/foo` names the local branch `origin/foo`.
2. Refuses if that branch is already checked out in any worktree.
3. Picks a destination next to your current repo: `../<repo>-<safe-branch>`.
   - For a submodule, the destination sits beside the outermost parent repository, not inside it.
4. Checks the requested branch before replacing anything at the destination:
   - If the branch exists on `origin`, the tool fetches it. If a local branch also exists, the tool checks whether it can fast-forward. It keeps an ahead branch and stops before replacing the destination if the branches have diverged. If the query, fetch or comparison fails, the tool warns and uses the existing local branch.
   - If neither branch exists, the tool plans to branch from `HEAD`. It checks your current branch against the same branch on `origin` unless `HEAD` is detached or the current branch has no counterpart there. If your current branch is behind, update it and retry, or pass `--allow-stale` to skip this check.
   - If the requested branch is missing locally and the query to `origin` fails, the tool stops unless you pass `--offline`. With that flag it can branch from `HEAD` without checking freshness. The flag does not skip the query or bypass a failed fetch.
5. Before replacing a linked worktree, save any staged changes separately. Moving its directory to trash preserves the working files, but Git may prune the registration and index. If the destination exists, the tool stops unless you approve moving it to the system trash. Use `--yes` to approve without a prompt. To confirm first, run with `--interactive` and terminal stdin outside CI. With `CI=1` or `CI=true` (case-insensitive), or without terminal stdin, replacement requires `--yes`.
6. Creates a Git worktree:
   - It reuses an existing local branch, applying any planned fast-forward after clearing the destination.
   - Otherwise it creates a tracking branch from `origin/<branch>` or a new branch from `HEAD` as determined in step 4.
   - On macOS, matching tracked files can share disk blocks with your current checkout on the same APFS volume. Editing either file leaves the other alone. Git uses its ordinary checkout when sharing would change the result, for example in a sparse checkout or when a file needs line-ending conversion.
7. Copies untracked / ignored files into the new worktree, skipping heavy stuff
   (`node_modules`, `dist`, `.next`, caches, virtualenvs, etc.).
   - If a local file conflicts with the new checkout, the tool keeps the version from the checkout. Use `--verbose` to see skipped conflicts.
   - On the same APFS volume, copies of regular files share disk space until you edit them. Edits in one worktree do not change the other. Where cloning is unavailable, the files are copied normally.
   - It also skips any directory that has its own `.git` (a nested clone or linked worktree, such as third-party sources under an ignored directory), so a worktree doesn't carry full copies of other repositories. When the tool detects a nested repository, it warns on stderr, for example `Skipping sources/codex (nested git repository).`
8. Checks for `package.json` at the new worktree root. With no root manifest, it skips installation and type generation, even if a subdirectory has a manifest. If the tool can’t read the file or parse it as a JSON object, the run fails before installation. Otherwise, the tool detects the package manager and installs dependencies.
9. After installation, runs `next typegen` only if all of the following hold:
   - The root `package.json` declares `next` in `dependencies` or `devDependencies`.
   - An `app` or `pages` directory exists at the root or under `src/`.
   - The installed CLI’s help command succeeds and lists `typegen`.
10. Tries to open the new worktree only on request. See [App control](#app-control).

Pass `--no-copy` to skip copying untracked and ignored local files. Combine it with `--no-setup` to create a worktree without copying local files or running project setup.

Pass `--no-setup` to skip dependency installation and Next.js type generation, including their detection. Other steps run as usual, and ordinary Git hooks still apply. Run any needed setup yourself afterward.

Your original checkout is left untouched.

If a later step fails or you interrupt the run, the tool tries to remove the new worktree. It leaves a replacement directory untouched. Check cleanup warnings before retrying. It also tries to delete the branch if this run created it (from `HEAD` or from `origin/<branch>`) and the branch still points at the commit it was created at. When deleting the branch, the tool restores previous tracking settings only where the values still match the changes it expected from Git and saw after creation. Wait until the command exits before editing tracking settings for that branch: a concurrent edit that writes the same value as Git is indistinguishable from Git’s own change. A branch that existed before the run, gained commits, or is checked out in another worktree is kept.

## Requirements

- Git with `git worktree` support
- Git 2.42 or newer to create a worktree in a repository with no commits yet. Older versions exit with an error that names the requirement.
- A package manager when `package.json` is present at the new worktree root, unless you pass `--no-setup`
- If `origin` requires authentication, configure credentials ahead of time for remote access. Git terminal prompts are disabled.

## Usage

```bash
# inside /my/path/my-app
worktree-add <branch> [options]
```

Run this from any directory inside your checkout. Use `worktree-add --help` to see all options.

Destination directory (assuming repo named `my-app`):

```text
/my/path/my-app                     # current checkout
/my/path/my-app-feature-login-form  # new worktree for branch "feature/login-form"
```

## Choose a local branch

This example selects the local branch with the newest tip commit among those
not already checked out. The full `refs/heads/` name keeps a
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
App names can launch programs on your machine, so use only values you trust. The tool trims surrounding whitespace except U+0085 (NEXT LINE). It also trims U+FEFF at the edges. It skips names that still contain control characters.
Arguments are not parsed: values like `code -w` are treated as part of the app name and will likely fail.

1. `--app <name>` flag (repeatable): `worktree-add feature/foo --app ghostty --app code`
2. `-o, --open`: `worktree-add feature/foo --open`
3. `WORKTREE_ADD_APP` env var (comma-separated): the app list used by `--open`

If any `--app` names remain after trimming, the tool uses only those names. For example, a name containing U+0085 takes priority but is skipped without falling back to the environment.

If no names remain, a literal `--app ""` suppresses `--open`. Nonempty values that trim to an empty string, such as `--app "   "`, do not suppress it.

Otherwise, `--open` uses the names in `WORKTREE_ADD_APP` or opens the destination with the OS default handler if that list is empty. Setting `WORKTREE_ADD_APP` alone does not open anything.

If the tool cannot launch an app, it warns and keeps the worktree.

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

## After a stable release

After the release archives are available, [update the Homebrew formula](https://code.j4k.dev/j4k-oss/homebrew-tools#update-a-formula) and [publish the new npm version](https://code.j4k.dev/j4k-oss/npm-tools#publish-a-package).

## License

MIT
