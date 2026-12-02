#!/bin/sh
# usage: merge-gate.sh <sha> — `agent-fleet merge`'s gate: fmt, clippy and tests in a fresh detached worktree at
# the approved sha, never at "the branch".
set -eu
sha=$1
tmp=${APPBOOK_GATE_TMP:-$HOME/.cache/gate-tmp}
mkdir -p "$tmp"
dir=$(mktemp -d "$tmp/gate.XXXXXX")
trap 'git worktree remove --force "$dir" >/dev/null 2>&1 || rmdir "$dir" 2>/dev/null || true' EXIT
git cat-file -e "$sha^{commit}" 2>/dev/null || git fetch -q origin "$sha"
git worktree add -q --detach "$dir" "$sha"
cd "$dir"
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
