#!/bin/sh
# usage: left.sh — list appbook leftovers that belong to no existing worktree; deletes nothing.
set -eu
cd -- "$(dirname "$0")/.."
exec ./dev ls
