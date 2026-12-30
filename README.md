# Herdr Worktree Cleanup

Native Rust handler for Herdr `workspace.closed`, plugin ID `dotfiles.worktree-cleanup`.
Git refuses dirty, untracked, locked and foreign checkouts. Detached HEADs and branches are
preserved. Common ignored cache and build directories (`node_modules`, `target`, `.moon/cache`,
`.bun-install-cache`, `.turbo`, `dist`, `build`, `.next`, `.nuxt`, `.svelte-kit`, `.astro`,
`.vite`, `.cache`, `.parcel-cache`, `.nx/cache`, `.angular/cache`, `coverage`, `__pycache__`,
`.pytest_cache`, `.mypy_cache`, `.ruff_cache`) are disposable at the root and in nested
packages. Regular `.env` files byte-identical to the primary checkout and unchanged files
recorded with `record-generated` are also disposable. Files and symlinks named like disposable
directories, symlinks in general, unique or modified `.env` files and unknown ignored paths
remain protected. A Git or configuration error fails closed.

When removal is refused under Herdr (`HERDR_BIN_PATH`), the handler sends a Herdr notification
with the kept worktree and grouped blocking paths (never file contents).

## Configuration

Add disposable directories or files without replacing the defaults in
`$(herdr plugin config-dir dotfiles.worktree-cleanup)/config.json` (survives plugin updates)
or per repository in `<repo_root>/.herdr-worktree-cleanup.json`:

```json
{
  "extra_disposable_directories": [".local-tool-cache"],
  "disposable_files": [".env.local"],
  "repos": {
    "/path/to/monorepo": {
      "extra_disposable_directories": [".custom-cache"],
      "disposable_files": ["certs/dev.pem"]
    }
  }
}
```

For worktree-generated files (such as `.env` with per-worktree ports or copied certificates),
record their SHA-256 fingerprints during worktree setup; they stay disposable until modified:

```sh
herdr-worktree-cleanup record-generated --worktree "$WORKTREE" .env certs/dev.pem
```

Event flags (run `herdr-worktree-cleanup --help` for the full list):
- `--extra-disposable-directories=<JSON array>` and `--disposable-ignored-files=<JSON array>`
  extend the defaults.
- `--disposable-ignored-directories=<JSON array>` replaces the built-in directory list with
  literal root-relative entries; `--disposable-ignored-directories=[]` protects every ignored
  file.
- `--docker-cleanup=stop` stops Compose containers matching the exact `working_dir` label after
  HEAD and ignored-file checks (off by default; failures and 15-second timeouts do not block
  Git cleanup).

## Recovering already-kept worktrees

Preview closed worktrees eligible for removal (dry-run by default; skips open Herdr workspaces,
locked worktrees, detached HEADs, dirty checkouts and protected ignored paths):

```sh
herdr-worktree-cleanup sweep
herdr-worktree-cleanup sweep --apply
```

The `dotfiles.worktree-cleanup.sweep` Herdr action runs the dry-run preview. Use `--repo <path>`
or `--worktrees-dir <path>` to target specific repositories or directories.

The handler requires an absolute checkout path and clears inherited repository-local Git
overrides before inspecting or removing it. Inspection and removal are separate Git operations.
Stop concurrent writers before closure and lock worktrees that must stay available, including
those supplying deployed links.

Target: macOS ARM64 with Git. Herdr 0.9.3 is the declared minimum.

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
npm install --save-exact --ignore-scripts @sebastienelet/herdr-worktree-cleanup@1.1.0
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
