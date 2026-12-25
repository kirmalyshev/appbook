#!/usr/bin/env bash
# usage: ready.sh <worktree-path>
# Brings a fresh worktree to the state an agent starts work from: dependencies fetched, and the worktree's exact
# path trusted so no agent stops on a "do you trust this folder?" prompt: agy (trustedWorkspaces in its settings)
# and the claude profiles (projects[path].hasTrustDialogAccepted in ~/.claude.json). Nothing else in either file
# is touched. A trust step that cannot finish is skipped, never a failed spawn.
# APPBOOK_AGY_SETTINGS and CLAUDE_JSON override the two file paths (the test hooks).
case "${1:-}" in -h|--help) awk 'NR>1 && /^#/{sub(/^# ?/,""); print; next} NR>1{exit}' "$0"; exit 0;; "") echo "usage: ready.sh <worktree-path>" >&2; exit 2;; esac
set -euo pipefail
W=$(cd "$1" 2>/dev/null && pwd -P) || { echo "ready: no such directory: $1" >&2; exit 1; }
echo "ready: cargo fetch"
(cd "$W" && cargo fetch)
# Chrome for Testing is the user's cache (it is ~150 MB); appbook downloads it on first use, so only say so here.
[ -e "$HOME/.cache/appbook/chrome" ] || echo "ready: Chromium is not downloaded yet; appbook thumbs downloads the pinned Chrome for Testing build on first run" >&2

# Both files are the user's and shared by every spawn (a running claude rewrites ~/.claude.json too): the write is
# atomic (tmp + rename) under a bounded pid lock. usage: trust <file> <label>
trust() {
  local f=$1 label=$2 got='' owner=''
  [ -f "$f" ] || return 0
  # The symlink is created atomically with its owner's pid as its target. Only a dead owner may be replaced:
  # breaking a live lock lets two writers read the same old JSON and lose one path.
  for _ in $(seq 50); do
    ln -s "$$" "$f.lock" 2>/dev/null && { got=1; break; }
    owner=$(readlink "$f.lock" 2>/dev/null || true)
    case $owner in ''|*[!0-9]*) ;; *) kill -0 "$owner" 2>/dev/null || rm -f "$f.lock" 2>/dev/null || true;; esac
    sleep 0.1
  done
  if [ -z "$got" ]; then echo "ready: $label trust skipped ($f is locked)" >&2; return 0; fi
  if python3 -c '
import json, os, sys
f, w, label = sys.argv[1:4]
try:
    with open(f, encoding="utf-8") as h:
        s = json.load(h)
except Exception:
    raise SystemExit(1)
if label == "agy":
    paths = s.get("trustedWorkspaces") or []
    if not isinstance(paths, list):
        raise SystemExit(1)
    if w not in paths:
        s["trustedWorkspaces"] = paths + [w]
    else:
        raise SystemExit(0)
else:
    projects = s.setdefault("projects", {})
    if projects.get(w, {}).get("hasTrustDialogAccepted") is True:
        raise SystemExit(0)
    projects[w] = {**projects.get(w, {}), "hasTrustDialogAccepted": True}
tmp = f"{f}.{os.getpid()}.tmp"
with open(tmp, "w", encoding="utf-8") as h:
    json.dump(s, h, indent=2)
    h.write("\n")
os.replace(tmp, f)
' "$f" "$W" "$label"; then
    echo "ready: $label trusts $W"
  else
    echo "ready: $label trust skipped ($f unreadable or not JSON)" >&2
  fi
  rm -f "$f.lock" 2>/dev/null || true
}

# agy: only an exact path in trustedWorkspaces satisfies it (a parent or glob does not work)
trust "${APPBOOK_AGY_SETTINGS:-$HOME/.gemini/antigravity-cli/settings.json}" agy
# claude (sonnet, opus): the exact path's project entry gets hasTrustDialogAccepted, its other keys kept
trust "${CLAUDE_JSON:-$HOME/.claude.json}" claude
echo "ready: $W"
