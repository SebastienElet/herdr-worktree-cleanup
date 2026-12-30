#!/usr/bin/env bash
set -euo pipefail

herdr_binary=$1
case "$herdr_binary" in
  /*) ;;
  *) herdr_binary="$PWD/$herdr_binary" ;;
esac
trial=$(mktemp -d /tmp/herdr-cleanup.XXXXXX)
trial=$(cd "$trial" && pwd -P)
server_pid=
cleanup() {
  local status=$?
  if [[ -n "$server_pid" ]]; then
    kill "$server_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
  fi
  if [[ $status != 0 && -f "$trial/server.log" ]]; then
    cat "$trial/server.log" >&2
  fi
  rm -rf -- "$trial"
}
trap cleanup EXIT

mkdir "$trial/home" "$trial/plugin" "$trial/repo" "$trial/bin"
cp -R Cargo.toml Cargo.lock rust-toolchain.toml herdr-plugin.toml src "$trial/plugin"
cat > "$trial/bin/docker" <<'DOCKER'
#!/bin/sh
printf '%s\n' "$*" >> "$DOCKER_CALLS"
DOCKER
chmod +x "$trial/bin/docker"
herdr_environment=(
  env -i "HOME=$trial/home" "PATH=$trial/bin:$PATH" SHELL=/bin/sh TERM=xterm-256color
  "DOCKER_CALLS=$trial/docker-calls"
  "CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}" "RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}"
  GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_ALLOW_PROTOCOL=file
  GIT_CONFIG_COUNT=1 "GIT_CONFIG_KEY_0=url.file://$trial/plugin.insteadOf"
  GIT_CONFIG_VALUE_0=https://github.com/fixture/worktree-cleanup.git
)
run_herdr() {
  "${herdr_environment[@]}" "$herdr_binary" "$@"
}
fixture_git() {
  "${herdr_environment[@]}" git \
    -c user.name=Fixture -c user.email=fixture@example.invalid -c commit.gpgsign=false "$@"
}

cd "$trial"
fixture_git -C plugin init -q -b main
fixture_git -C plugin add -- Cargo.toml Cargo.lock rust-toolchain.toml herdr-plugin.toml src
fixture_git -C plugin commit -qm plugin
fixture_git -C plugin tag first
fixture_git -C plugin commit --allow-empty -qm second
fixture_git -C plugin tag second

plugin_id=dotfiles.worktree-cleanup
for tag in first second; do
  ref="refs/tags/$tag"
  commit=$(fixture_git -C plugin rev-parse "$ref")
  run_herdr plugin install fixture/worktree-cleanup --ref "$ref" --yes
  plugin_root=$(run_herdr plugin list --plugin "$plugin_id" --json | jq -er \
    --arg ref "$ref" --arg commit "$commit" \
    '.result.plugins[] | select(.source.requested_ref == $ref and .source.resolved_commit == $commit) | .plugin_root')
  if [[ ! -x "$plugin_root/bin/herdr-worktree-cleanup" ]]; then
    printf '%s\n' 'Herdr registered the plugin without its executable.' >&2
    exit 1
  fi
done

fixture_git -C repo init -q -b main
printf 'kept-data\n.bun-install-cache/\n.turbo/\ndist/\nnode_modules/\n.env\n' > repo/.gitignore
printf 'DEMO=1\n' > repo/.env
fixture_git -C repo add -- .gitignore
fixture_git -C repo commit -qm initial

"${herdr_environment[@]}" "$herdr_binary" server > server.log 2>&1 &
server_pid=$!
for attempt in {1..100}; do
  [[ ! -S "$trial/home/.config/herdr/herdr.sock" ]] || break
  sleep 0.1
done
test -S "$trial/home/.config/herdr/herdr.sock"

for branch in clean caches protected; do
  workspace_id=$(run_herdr worktree create --cwd "$trial/repo" --base main --branch "$branch" \
    --path "$trial/$branch" --trust-repository | jq -er '.result.workspace.workspace_id')
  if [[ "$branch" == caches ]]; then
    mkdir -p caches/.bun-install-cache/pkg caches/.turbo caches/packages/app/node_modules/pkg caches/packages/app/dist
    printf 'cache\n' > caches/.bun-install-cache/pkg/entry
    printf 'turbo\n' > caches/.turbo/entry
    printf 'dep\n' > caches/packages/app/node_modules/pkg/index.js
    printf 'build\n' > caches/packages/app/dist/index.js
    printf 'DEMO=1\n' > caches/.env
  elif [[ "$branch" == protected ]]; then
    printf 'important\n' > protected/kept-data
  fi
  run_herdr workspace close "$workspace_id"
done

for attempt in {1..100}; do
  logs=$(run_herdr plugin log list --plugin "$plugin_id")
  if jq -e '[.result.logs[] | select(.event == "workspace.closed" and .finished_unix_ms != null)] | length == 3' \
    <<< "$logs" >/dev/null; then
    break
  fi
  sleep 0.1
done
jq -e --arg clean "removed $trial/clean" --arg caches "removed $trial/caches" '
  [.result.logs[] | select(.event == "workspace.closed" and .finished_unix_ms != null)] as $closed
  | ($closed | length == 3)
    and any($closed[]; .exit_code == 0 and (.stdout | startswith($clean)))
    and any($closed[]; .exit_code == 0 and (.stdout | startswith($caches)))
    and any($closed[]; .exit_code == 1 and (.stdout | contains("protected ignored path \"kept-data\"")))
' <<< "$logs"
test ! -e clean
test ! -e caches
test "$(cat protected/kept-data)" = important
if [[ -f docker-calls ]]; then
  printf '%s\n' 'Closing a workspace invoked Docker:' >&2
  cat docker-calls >&2
  exit 1
fi

run_herdr plugin uninstall "$plugin_id"
run_herdr plugin list --plugin "$plugin_id" --json | jq -e '.result.plugins == []'
run_herdr server stop
wait "$server_pid"
server_pid=
