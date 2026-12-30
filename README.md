# Herdr Worktree Cleanup

Native Rust handler for Herdr `workspace.closed`, plugin ID `dotfiles.worktree-cleanup`.

When a Herdr workspace backed by a linked worktree closes, the handler removes the worktree
with `git worktree remove --force` (including ignored files, uncommitted changes, untracked
files and detached HEADs) and deletes its local branch with `git branch -D`. Remote branches
are never touched.

Safeguards:
- Never touches the primary checkout.
- Never deletes the repository's default branch.
- `sweep` never touches worktrees whose workspace is open in Herdr, and removes nothing if
  Herdr's workspace list cannot be read.
- Under Herdr (`HERDR_BIN_PATH`), sends a notification only on real removal failures (such as
  locked worktrees or Git errors).

Run `herdr-worktree-cleanup --help` for event and `sweep` options (including
`--docker-cleanup=stop`).

## Sweeping closed worktrees

Preview closed linked worktrees (dry-run by default) or remove them:

```sh
herdr-worktree-cleanup sweep
herdr-worktree-cleanup sweep --apply
```

The `dotfiles.worktree-cleanup.sweep` Herdr action runs the dry-run preview.

The handler requires an absolute checkout path and clears inherited repository-local Git
overrides before inspecting or removing it. Target: macOS ARM64 with Git. Herdr 0.9.3 is the
declared minimum.

Accepted parity exception: malformed `length` array coercion is limited to 4,096 nesting levels.
Beyond that, the handler returns `failed: Maximum call stack size exceeded.` with exit code 1.
This deterministic limit replaces Bun's runtime-dependent stack limit; JSON parsing is not capped by it.

## Installation

For a published source tag, install with Git and Rustup on macOS ARM64. Replace
`vX.Y.Z` with the published tag. Herdr builds the executable using the toolchain
in `rust-toolchain.toml` and the dependencies in `Cargo.lock`.

```sh
herdr plugin install SebastienElet/herdr-worktree-cleanup --ref refs/tags/vX.Y.Z
```

Run the same command with the desired tag to upgrade or roll back on Herdr 0.9.3
or later. `herdr plugin list --plugin dotfiles.worktree-cleanup --json` shows
the tag and resolved commit. Uninstall with
`herdr plugin uninstall dotfiles.worktree-cleanup`.

The npm distribution is available during the transition. To use it, install in
a durable directory:

```sh
mkdir -p "$HOME/.local/share/herdr-worktree-cleanup"
cd "$HOME/.local/share/herdr-worktree-cleanup"
npm install --save-exact --ignore-scripts @sebastienelet/herdr-worktree-cleanup@2.0.0
herdr plugin link "$PWD/node_modules/@sebastienelet/herdr-worktree-cleanup-darwin-arm64"
```

Keep the installation lockfile; reproduce with `npm ci --ignore-scripts`. The native package
contains the Herdr manifest and binary; the main package exposes the Node ≥22.14.0 CLI launcher.
See [distribution decision](docs/adr/0001-native-rust-distribution.md).

Development (Rust toolchain pinned in `rust-toolchain.toml`):

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
npm run build
npm test
actionlint
```
