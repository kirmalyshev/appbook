#!/bin/sh
# Dev utilities for appbook. Plain sh + git + gh — never builds anything.
#
#   ./dev clean [--yes]   one pass that frees everything stale:
#                         1. merged and idle worktrees (never main, never uncommitted work)
#                         2. merged local branches no worktree uses (including squash-merged PRs)
#                         3. target/ in every idle worktree (merged or not) and in main checkout
#                         4. old Chrome for Testing builds except the version pinned in src/thumbs.rs
#                         5. locks whose holder PID is dead
#                         Dry run by default (prints every action, reason, bytes, and total).
#                         --yes applies the exact same list.
#   ./dev help            show this usage block
set -eu

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname "$0")" && pwd -P)
US=$(printf '\037')

usage() {
  awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"
}

die() {
  printf '%s\n' "$*" >&2
  exit 2
}

TO=$(command -v timeout 2>/dev/null || command -v gtimeout 2>/dev/null || true)
bounded() {
  if [ -n "$TO" ]; then
    "$TO" "$@"
  else
    shift
    "$@"
  fi
}

phys_path() {
  if [ -d "$1" ]; then
    (CDPATH='' cd -- "$1" 2>/dev/null && pwd -P) || printf '%s\n' "$1"
  else
    printf '%s\n' "$1"
  fi
}

dir_bytes() {
  if [ -e "$1" ]; then
    du -sk "$1" 2>/dev/null | awk 'NR == 1 { printf "%.0f\n", $1 * 1024 }'
  else
    printf '0\n'
  fi
}

add_bytes() {
  awk -v a="${1:-0}" -v b="${2:-0}" 'BEGIN { printf "%.0f\n", a + b }'
}

fmt_bytes() {
  awk -v b="${1:-0}" 'BEGIN {
    if (b >= 1073741824) printf "%.1f GB\n", b / 1073741824
    else if (b >= 1048576) printf "%.1f MB\n", b / 1048576
    else if (b >= 1024) printf "%.1f KB\n", b / 1024
    else printf "%.0f B\n", b
  }'
}

resolve_repo_root() {
  if [ -n "${APPBOOK_REPO_ROOT:-}" ]; then
    phys_path "$APPBOOK_REPO_ROOT"
    return 0
  fi
  if r=$(git rev-parse --show-toplevel 2>/dev/null); then
    phys_path "$r"
    return 0
  fi
  if r=$(git -C "$SCRIPT_DIR/.." rev-parse --show-toplevel 2>/dev/null); then
    phys_path "$r"
    return 0
  fi
  printf 'error: not inside a git repository\n' >&2
  exit 1
}

cache_base_dir() {
  case "$(uname -s)" in
    Darwin)
      printf '%s\n' "$HOME/Library/Caches"
      ;;
    *)
      if [ -n "${XDG_CACHE_HOME:-}" ]; then
        printf '%s\n' "$XDG_CACHE_HOME"
      else
        printf '%s\n' "$HOME/.cache"
      fi
      ;;
  esac
}

chrome_cache_dir() {
  if [ -n "${APPBOOK_CHROME_CACHE_DIR:-}" ]; then
    printf '%s\n' "$APPBOOK_CHROME_CACHE_DIR"
  else
    printf '%s/appbook/chrome\n' "$(cache_base_dir)"
  fi
}

pinned_chrome_version() {
  src_file=""
  if [ -f "$REPO_ROOT/src/thumbs.rs" ]; then
    src_file="$REPO_ROOT/src/thumbs.rs"
  elif [ -f "$SCRIPT_DIR/../src/thumbs.rs" ]; then
    src_file="$SCRIPT_DIR/../src/thumbs.rs"
  fi
  [ -n "$src_file" ] || return 0
  sed -n 's/.*CHROME_VERSION[^"]*"\([^"]*\)".*/\1/p' "$src_file" | head -n 1
}

collect_ps() {
  # Output: pid<TAB>ppid<TAB>comm<TAB>args
  ps -Ao pid=,ppid=,args= 2>/dev/null | awk '
    {
      sub(/^[ \t]+/, "")
      if ($0 == "") next
      pid = $1
      ppid = $2
      sub(/^[0-9]+[ \t]+[0-9]+[ \t]+/, "")
      args = $0
      cmd = args
      sub(/[ \t].*$/, "", cmd)
      sub(/^.*\//, "", cmd)
      printf "%s\t%s\t%s\t%s\n", pid, ppid, cmd, args
    }
  ' > "$1" || : > "$1"
}

collect_proc_cwds() {
  # Output: pid<TAB>ppid<TAB>comm<TAB>cwd
  out="$1"
  ps_file="$2"
  raw="$TMP_WORK/raw_cwds.tsv"
  : > "$raw"
  if [ -d "/proc/$$" ]; then
    if find /proc -maxdepth 2 -name cwd -printf '%h\t%l\n' >/dev/null 2>&1; then
      find /proc -maxdepth 2 -name cwd -printf '%h\t%l\n' 2>/dev/null \
        | awk -F '\t' '$1 ~ /^\/proc\/[0-9]+$/ && $2 != "" { sub(/^\/proc\//, "", $1); printf "%s\t%s\n", $1, $2 }' \
        > "$raw" || true
    else
      for pdir in /proc/[0-9]*; do
        [ -d "$pdir" ] || continue
        pid=${pdir#/proc/}
        cwd=$(readlink "$pdir/cwd" 2>/dev/null) || continue
        [ -n "$cwd" ] && printf '%s\t%s\n' "$pid" "$cwd" >> "$raw"
      done
    fi
  elif command -v lsof >/dev/null 2>&1; then
    bounded 20 lsof -a -d cwd -Fpn 2>/dev/null | awk '
      /^p/ { pid = substr($0, 2) }
      /^n/ {
        cwd = substr($0, 2)
        if (pid != "" && cwd != "") printf "%s\t%s\n", pid, cwd
      }
    ' > "$raw" || true
  fi
  if [ -d "/proc/$$" ]; then
    norm="$raw"
  else
    norm="$TMP_WORK/norm_cwds.tsv"
    map="$TMP_WORK/cwd_map.tsv"
    : > "$map"
    cwd_base=$PWD
    awk -F '\t' '$2 != "" && !seen[$2]++ { print $2 }' "$raw" |
      while IFS= read -r cwd; do
        printf '%s\t' "$cwd" >> "$map"
        if [ -d "$cwd" ] && CDPATH='' cd -- "$cwd" 2>/dev/null; then
          pwd -P >> "$map"
        else
          printf '%s\n' "$cwd" >> "$map"
        fi
      done
    CDPATH='' cd -- "$cwd_base" 2>/dev/null || :
    awk -F '\t' '
      NR == FNR { phys[$1] = $2; next }
      { printf "%s\t%s\n", $1, (($2 in phys) ? phys[$2] : $2) }
    ' "$map" "$raw" > "$norm"
  fi
  awk -F '\t' -v self="$$" '
    NR == FNR { ppid[$1] = $2; comm[$1] = $3; next }
    {
      p = $1; c = $2
      if (p == self || ppid[p] == self) next
      printf "%s\t%s\t%s\t%s\n", p, (ppid[p] ? ppid[p] : "0"), (comm[p] ? comm[p] : "unknown"), c
    }
  ' "$ps_file" "$norm" > "$out"
}

collect_live_agents() {
  out="$1"
  : > "$out"
  if command -v agent-fleet >/dev/null 2>&1; then
    bounded 10 agent-fleet ps 2>/dev/null | awk '
      /^HOSTS/ || /^RESOURCE/ || /^QUOTA/ { exit }
      /^agent:/ {
        name = $1
        state = $2
        if (state == "dead" || state == "gone" || state == "stopped" || state == "retired") next
        sub(/^.*\//, "", name)
        if (name != "") print name
      }
    ' | sort -u > "$out" || true
  fi
}

collect_merged_prs() {
  out="$1"
  slug="$2"
  : > "$out"
  [ -n "$slug" ] || return 0
  if command -v gh >/dev/null 2>&1; then
    bounded 30 gh pr list -R "$slug" --state merged --limit 1000 \
      --json headRefName,headRefOid,number \
      -q '.[] | "\(.headRefName)\t\(.headRefOid)\t\(.number)"' 2>/dev/null > "$out" || true
  fi
}

collect_worktrees() {
  out="$1"
  git -C "$REPO_ROOT" worktree list --porcelain 2>/dev/null | awk '
    function flush() {
      if (wt != "") {
        idx++
        is_main = (idx == 1 || bare == 1) ? 1 : 0
        printf "%s\037%s\037%s\037%s\037%s\037%s\n", wt, head, branch, is_main, locked, prunable
      }
      wt = ""; head = ""; branch = ""; bare = 0; locked = 0; prunable = 0
    }
    /^worktree / { flush(); wt = substr($0, 10); next }
    /^HEAD /     { head = substr($0, 6); next }
    /^branch /   { branch = substr($0, 8); sub(/^refs\/heads\//, "", branch); next }
    /^detached/  { branch = ""; next }
    /^bare/      { bare = 1; next }
    /^locked/    { locked = 1; next }
    /^prunable/  { prunable = 1; next }
    /^$/         { flush(); next }
    END          { flush() }
  ' > "$out"
}

live_agent_for() {
  wt_name="$1"
  branch="$2"
  agents_file="$3"
  [ -s "$agents_file" ] || return 1
  if grep -qxF "$wt_name" "$agents_file" 2>/dev/null; then
    printf '%s\n' "$wt_name"
    return 0
  fi
  if [ -n "$branch" ] && grep -qxF "$branch" "$agents_file" 2>/dev/null; then
    printf '%s\n' "$branch"
    return 0
  fi
  return 1
}

proc_in_dir() {
  dir_phys="$1"
  cwds_file="$2"
  awk -F '\t' -v w="$dir_phys" '
    $4 == w || index($4, w "/") == 1 {
      printf "pid %s (%s)\n", $1, $3
      exit
    }
  ' "$cwds_file"
}

cargo_in_dir() {
  dir_phys="$1"
  cwds_file="$2"
  ps_file="$3"
  hit=$(awk -F '\t' -v w="$dir_phys" '
    ($3 == "cargo" || $3 == "rustc" || $3 == "cargo-clippy" || $3 == "clippy-driver" || $3 == "rustdoc") &&
    ($4 == w || index($4, w "/") == 1) {
      printf "pid %s (%s)\n", $1, $3
      exit
    }
  ' "$cwds_file")
  if [ -n "$hit" ]; then
    printf '%s\n' "$hit"
    return 0
  fi
  awk -F '\t' -v w="$dir_phys" -v self="$$" '
    $1 == self || $2 == self { next }
    $3 == "cargo" || $3 == "rustc" || $3 == "cargo-clippy" || $3 == "clippy-driver" || $3 == "rustdoc" {
      args = $4
      pos = index(args, w)
      while (pos > 0) {
        after = substr(args, pos + length(w), 1)
        if (after == "" || after == "/" || after == " " || after == "\t" || after == "\"" || after == "'"'"'" || after == ":" || after == ",") {
          printf "pid %s (%s)\n", $1, $3
          exit
        }
        rest = substr(args, pos + 1)
        nextpos = index(rest, w)
        if (nextpos == 0) break
        pos = pos + nextpos
      }
    }
  ' "$ps_file"
}

# Prints merged reason on stdout and returns 0 if merged; returns 1 otherwise.
merged_reason() {
  tip="$1"
  prs_file="$2"
  [ "$HAS_ORIGIN_MAIN" = "1" ] || return 1
  [ -n "$tip" ] || return 1
  case "$tip" in
    0000000000000000000000000000000000000000) return 1 ;;
  esac
  if git -C "$REPO_ROOT" merge-base --is-ancestor "$tip" origin/main 2>/dev/null; then
    printf 'tip is on origin/main\n'
    return 0
  fi
  if cherry_out=$(git -C "$REPO_ROOT" cherry origin/main "$tip" 2>/dev/null); then
    if [ -n "$cherry_out" ] \
      && printf '%s\n' "$cherry_out" | grep -q '^-' \
      && ! printf '%s\n' "$cherry_out" | grep -q '^+'; then
      printf 'every commit is in origin/main\n'
      return 0
    fi
  fi
  if [ -s "$prs_file" ]; then
    pr_num=$(awk -F '\t' -v t="$tip" '
      $2 == t { print $3; exit }
    ' "$prs_file")
    if [ -n "$pr_num" ]; then
      printf 'PR #%s merged at this tip\n' "$pr_num"
      return 0
    fi
  fi
  return 1
}

add_plan() {
  # kind, target, extra, bytes, reason
  printf '%s%s%s%s%s%s%s%s%s\n' "$1" "$US" "$2" "$US" "$3" "$US" "$4" "$US" "$5" >> "$PLAN_FILE"
  sz=$(fmt_bytes "$4")
  printf 'STALE %s %s — %s (%s)\n' "$1" "$2" "$5" "$sz"
  PLAN_COUNT=$((PLAN_COUNT + 1))
  PLAN_BYTES=$(add_bytes "$PLAN_BYTES" "$4")
}

pid_alive() {
  p="$1"
  kill -0 "$p" 2>/dev/null || ps -p "$p" >/dev/null 2>&1
}

cmd_clean() {
  APPLY=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --yes) APPLY=1 ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown option for clean: $1 (try ./dev help)" ;;
    esac
    shift
  done

  REPO_ROOT=$(resolve_repo_root)
  TMP_WORK=$(mktemp -d "${TMPDIR:-/tmp}/appbook-dev-clean.XXXXXX")
  trap 'rm -rf "$TMP_WORK"' EXIT INT TERM

  PS_FILE="$TMP_WORK/ps.tsv"
  CWDS_FILE="$TMP_WORK/cwds.tsv"
  AGENTS_FILE="$TMP_WORK/agents.txt"
  PRS_FILE="$TMP_WORK/prs.tsv"
  WTS_FILE="$TMP_WORK/worktrees.tsv"
  SEEN_WTS="$TMP_WORK/seen_wts.txt"
  STALE_WTS="$TMP_WORK/stale_wts.txt"
  KEPT_WT_BRANCHES="$TMP_WORK/kept_branches.txt"
  STALE_WT_BRANCHES="$TMP_WORK/stale_branches.tsv"
  PLAN_FILE="$TMP_WORK/plan.tsv"
  : > "$SEEN_WTS"
  : > "$STALE_WTS"
  : > "$KEPT_WT_BRANCHES"
  : > "$STALE_WT_BRANCHES"
  : > "$PLAN_FILE"

  PLAN_COUNT=0
  PLAN_BYTES=0

  # Fetch origin quietly if configured so origin/main is fresh (ignore offline errors).
  origin_url=$(git -C "$REPO_ROOT" remote get-url origin 2>/dev/null || true)
  if [ -n "$origin_url" ]; then
    bounded 30 git -C "$REPO_ROOT" fetch -q origin 2>/dev/null || true
  fi
  if git -C "$REPO_ROOT" rev-parse --verify origin/main >/dev/null 2>&1; then
    HAS_ORIGIN_MAIN=1
  else
    HAS_ORIGIN_MAIN=0
  fi

  slug=$(printf '%s\n' "$origin_url" | sed -n 's/\.git$//; s#.*[:/]\([^/:][^/:]*/[^/][^/]*\)$#\1#p')

  collect_ps "$PS_FILE"
  collect_proc_cwds "$CWDS_FILE" "$PS_FILE"
  collect_live_agents "$AGENTS_FILE"
  collect_merged_prs "$PRS_FILE" "$slug"
  collect_worktrees "$WTS_FILE"

  # ── 1. Worktrees of this repo ──────────────────────────────────────────────────────────────
  while IFS="$US" read -r wt head branch is_main locked prunable; do
    [ -n "$wt" ] || continue
    wt_phys=$(phys_path "$wt")
    printf '%s\n' "$wt_phys" >> "$SEEN_WTS"

    if [ "$prunable" = "1" ] || [ ! -d "$wt" ]; then
      add_plan "worktree-prune" "$wt" "" "0" "worktree directory missing"
      continue
    fi

    # Double-check main checkout via git-dir == git-common-dir.
    if [ "$is_main" != "1" ]; then
      gd=$(git -C "$wt" rev-parse --path-format=absolute --git-dir 2>/dev/null || true)
      cd_dir=$(git -C "$wt" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
      if [ -n "$gd" ] && [ "$gd" = "$cd_dir" ]; then
        is_main=1
      fi
    fi

    if [ "$is_main" = "1" ]; then
      printf 'KEEP %s main checkout\n' "$wt"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi

    if [ "$locked" = "1" ]; then
      printf 'KEEP %s worktree locked\n' "$wt"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi

    wt_name=$(basename "$wt")
    if agent=$(live_agent_for "$wt_name" "$branch" "$AGENTS_FILE"); then
      printf 'KEEP %s live agent %s\n' "$wt" "$agent"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi

    if status_out=$(git -c status.showUntrackedFiles=normal -C "$wt" status --porcelain --ignore-submodules=none 2>/dev/null); then
      dirty_n=$(printf '%s\n' "$status_out" | awk 'NF { n++ } END { print n + 0 }')
      if [ "$dirty_n" -gt 0 ]; then
        if [ "$dirty_n" -eq 1 ]; then
          printf 'KEEP %s 1 uncommitted file\n' "$wt"
        else
          printf 'KEEP %s %s uncommitted files\n' "$wt" "$dirty_n"
        fi
        [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
        continue
      fi
    else
      printf 'KEEP %s status unreadable\n' "$wt"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi

    if proc_hit=$(proc_in_dir "$wt_phys" "$CWDS_FILE") && [ -n "$proc_hit" ]; then
      printf 'KEEP %s active process %s\n' "$wt" "$proc_hit"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi

    if reason=$(merged_reason "$head" "$PRS_FILE"); then
      bytes=$(dir_bytes "$wt")
      add_plan "worktree" "$wt" "$wt_phys" "$bytes" "$reason"
      printf '%s\n' "$wt_phys" >> "$STALE_WTS"
      if [ -n "$branch" ] && [ "$branch" != "main" ] && [ "$branch" != "master" ]; then
        printf '%s%s%s\n' "$branch" "$US" "$wt_phys" >> "$STALE_WT_BRANCHES"
      fi
    else
      if [ "$HAS_ORIGIN_MAIN" != "1" ]; then
        printf 'KEEP %s origin/main not found\n' "$wt"
      elif [ -n "$branch" ]; then
        printf 'KEEP %s unmerged (%s)\n' "$wt" "$branch"
      else
        printf 'KEEP %s unmerged (detached HEAD)\n' "$wt"
      fi
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
    fi
  done < "$WTS_FILE"

  # Optional check for unregistered leftover husks under ~/.herdr/worktrees/appbook/*
  herdr_dir=""
  if [ -n "${APPBOOK_WORKTREES_DIR:-}" ]; then
    herdr_dir="$APPBOOK_WORKTREES_DIR"
  else
    case "$slug" in
      */appbook) herdr_dir="$HOME/.herdr/worktrees/appbook" ;;
    esac
  fi
  if [ -n "$herdr_dir" ] && [ -d "$herdr_dir" ]; then
    for d in "$herdr_dir"/*; do
      [ -d "$d" ] || continue
      d_phys=$(phys_path "$d")
      if grep -qxF "$d_phys" "$SEEN_WTS" 2>/dev/null; then
        continue
      fi
      # Skip if it is a valid git worktree of another repository.
      if git -C "$d" rev-parse --git-dir >/dev/null 2>&1 \
        && [ -z "$(git -C "$d" rev-parse --show-prefix 2>/dev/null || printf 'x')" ]; then
        continue
      fi
      d_name=$(basename "$d")
      if agent=$(live_agent_for "$d_name" "" "$AGENTS_FILE"); then
        printf 'KEEP %s live agent %s\n' "$d" "$agent"
        continue
      fi
      if proc_hit=$(proc_in_dir "$d_phys" "$CWDS_FILE") && [ -n "$proc_hit" ]; then
        printf 'KEEP %s active process %s\n' "$d" "$proc_hit"
        continue
      fi
      if [ -z "$(find "$d" \( -type f -o -type l \) 2>/dev/null | head -n 1)" ]; then
        bytes=$(dir_bytes "$d")
        add_plan "husk" "$d" "" "$bytes" "empty leftover worktree directory"
      else
        printf 'KEEP %s not a git worktree\n' "$d"
      fi
    done
  fi

  # ── 2. Merged local branches no kept worktree uses ─────────────────────────────────────────
  BRANCHES_FILE="$TMP_WORK/branches.tsv"
  git -C "$REPO_ROOT" for-each-ref --format='%(refname:short)%1f%(objectname)' refs/heads > "$BRANCHES_FILE" 2>/dev/null || : > "$BRANCHES_FILE"
  while IFS="$US" read -r br tip; do
    [ -n "$br" ] || continue
    case "$br" in
      main|master) continue ;;
    esac
    if grep -qxF "$br" "$KEPT_WT_BRANCHES" 2>/dev/null; then
      continue
    fi
    if reason=$(merged_reason "$tip" "$PRS_FILE"); then
      wt_tied=$(awk -v b="$br" 'BEGIN { FS = "\037" } $1 == b { print $2; exit }' "$STALE_WT_BRANCHES")
      if [ -n "$wt_tied" ]; then
        add_plan "branch" "$br" "$wt_tied" "0" "$reason; worktree removed"
      else
        add_plan "branch" "$br" "" "0" "$reason"
      fi
    else
      if [ "$HAS_ORIGIN_MAIN" = "1" ]; then
        printf 'KEEP branch %s unmerged\n' "$br"
      fi
    fi
  done < "$BRANCHES_FILE"

  # ── 3. target/ in every idle kept worktree (merged or not) and main checkout ──────────────
  while IFS="$US" read -r wt head branch is_main locked prunable; do
    [ -n "$wt" ] || continue
    [ "$prunable" = "1" ] && continue
    [ -d "$wt/target" ] || continue
    wt_phys=$(phys_path "$wt")
    # Already covered when the whole worktree is STALE.
    if grep -qxF "$wt_phys" "$STALE_WTS" 2>/dev/null; then
      continue
    fi
    wt_name=$(basename "$wt")
    if agent=$(live_agent_for "$wt_name" "$branch" "$AGENTS_FILE"); then
      printf 'KEEP %s/target live agent %s\n' "$wt" "$agent"
      continue
    fi
    if build_hit=$(cargo_in_dir "$wt_phys" "$CWDS_FILE" "$PS_FILE") && [ -n "$build_hit" ]; then
      printf 'KEEP %s/target running cargo/rustc %s\n' "$wt" "$build_hit"
      continue
    fi
    bytes=$(dir_bytes "$wt/target")
    if [ "$is_main" = "1" ]; then
      add_plan "target" "$wt/target" "" "$bytes" "rebuildable cargo target/ (main checkout)"
    else
      add_plan "target" "$wt/target" "" "$bytes" "rebuildable cargo target/"
    fi
  done < "$WTS_FILE"

  # ── 4. Old Chrome for Testing builds under appbook cache ──────────────────────────────────
  chrome_dir=$(chrome_cache_dir)
  pinned_ver=$(pinned_chrome_version)
  if [ -d "$chrome_dir" ]; then
    if [ -z "$pinned_ver" ]; then
      printf 'KEEP %s pinned Chrome version unknown\n' "$chrome_dir"
    else
      for entry in "$chrome_dir"/*; do
        [ -e "$entry" ] || continue
        ver=$(basename "$entry")
        if [ "$ver" = "$pinned_ver" ]; then
          printf 'KEEP %s pinned Chrome version (%s)\n' "$entry" "$pinned_ver"
          continue
        fi
        entry_phys=$(phys_path "$entry")
        if awk -F '\t' -v p="$entry_phys" 'index($4, p) > 0 { found = 1; exit } END { exit !found }' "$PS_FILE"; then
          printf 'KEEP %s Chrome process running\n' "$entry"
          continue
        fi
        bytes=$(dir_bytes "$entry")
        add_plan "chrome" "$entry" "" "$bytes" "old Chrome for Testing build (pinned $pinned_ver)"
      done
    fi
  fi

  # ── 5. Locks whose holder PID is dead ─────────────────────────────────────────────────────
  LOCKS_FILE="$TMP_WORK/locks.txt"
  : > "$LOCKS_FILE"
  if [ -n "${APPBOOK_LOCK_DIR:-}" ]; then
    if [ -d "$APPBOOK_LOCK_DIR" ]; then
      for lk in "$APPBOOK_LOCK_DIR"/*.lock; do
        [ -e "$lk" ] && printf '%s\n' "$lk" >> "$LOCKS_FILE"
      done
    fi
  else
    cache_appbook="$(cache_base_dir)/appbook"
    if [ -d "$cache_appbook" ]; then
      for lk in "$cache_appbook"/*.lock; do
        [ -e "$lk" ] && printf '%s\n' "$lk" >> "$LOCKS_FILE"
      done
    fi
    tmp_base="${TMPDIR:-/tmp}"
    tmp_base="${tmp_base%/}"
    for lk in "$tmp_base"/appbook*.lock; do
      [ -e "$lk" ] && printf '%s\n' "$lk" >> "$LOCKS_FILE"
    done
  fi
  while IFS= read -r lk; do
    [ -n "$lk" ] || continue
    pid_src=""
    if [ -f "$lk/owner" ]; then
      pid_src="$lk/owner"
    elif [ -f "$lk/pid" ]; then
      pid_src="$lk/pid"
    elif [ -f "$lk" ]; then
      pid_src="$lk"
    else
      printf 'KEEP %s no holder pid\n' "$lk"
      continue
    fi
    pid=$(head -n 1 "$pid_src" 2>/dev/null | tr -d ' \t\r\n')
    case "$pid" in
      ''|*[!0-9]*|0*)
        printf 'KEEP %s unreadable holder pid\n' "$lk"
        continue
        ;;
    esac
    if pid_alive "$pid"; then
      printf 'KEEP %s held by pid %s\n' "$lk" "$pid"
    else
      bytes=$(dir_bytes "$lk")
      add_plan "lock" "$lk" "" "$bytes" "holder pid $pid is gone"
    fi
  done < "$LOCKS_FILE"

  # ── Summary / Apply ───────────────────────────────────────────────────────────────────────
  if [ "$PLAN_COUNT" -eq 0 ]; then
    printf 'Nothing stale (0 B).\n'
    return 0
  fi

  total_human=$(fmt_bytes "$PLAN_BYTES")
  if [ "$PLAN_COUNT" -eq 1 ]; then
    act_word="action"
  else
    act_word="actions"
  fi

  if [ "$APPLY" -eq 0 ]; then
    printf 'Total: %s %s, %s (%s bytes) — dry run; run ./dev clean --yes to apply\n' \
      "$PLAN_COUNT" "$act_word" "$total_human" "$PLAN_BYTES"
    return 0
  fi

  FAILED_WTS="$TMP_WORK/failed_wts.txt"
  : > "$FAILED_WTS"
  PRUNED=0
  OK=0
  FAIL=0
  FREED_BYTES=0

  while IFS="$US" read -r kind target extra bytes reason; do
    [ -n "$kind" ] || continue
    case "$kind" in
      worktree)
        if git -C "$REPO_ROOT" worktree remove "$target" >/dev/null 2>&1; then
          OK=$((OK + 1))
          FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
          printf 'REMOVED worktree %s (%s)\n' "$target" "$(fmt_bytes "$bytes")"
        else
          FAIL=$((FAIL + 1))
          printf '%s\n' "$extra" >> "$FAILED_WTS"
          printf 'FAILED worktree %s\n' "$target" >&2
        fi
        ;;
      worktree-prune)
        if [ "$PRUNED" -eq 0 ]; then
          if git -C "$REPO_ROOT" worktree prune >/dev/null 2>&1; then
            PRUNED=1
            OK=$((OK + 1))
            printf 'REMOVED worktree-prune %s (0 B)\n' "$target"
          else
            FAIL=$((FAIL + 1))
            printf 'FAILED worktree-prune %s\n' "$target" >&2
          fi
        else
          OK=$((OK + 1))
        fi
        ;;
      husk)
        if find "$target" -depth -type d -empty -delete 2>/dev/null && [ ! -e "$target" ]; then
          OK=$((OK + 1))
          FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
          printf 'REMOVED husk %s (%s)\n' "$target" "$(fmt_bytes "$bytes")"
        else
          FAIL=$((FAIL + 1))
          printf 'FAILED husk %s\n' "$target" >&2
        fi
        ;;
      branch)
        if [ -n "$extra" ] && grep -qxF "$extra" "$FAILED_WTS" 2>/dev/null; then
          FAIL=$((FAIL + 1))
          printf 'FAILED branch %s (worktree removal failed)\n' "$target" >&2
          continue
        fi
        if git -C "$REPO_ROOT" branch -D "$target" >/dev/null 2>&1; then
          OK=$((OK + 1))
          printf 'REMOVED branch %s (0 B)\n' "$target"
        else
          FAIL=$((FAIL + 1))
          printf 'FAILED branch %s\n' "$target" >&2
        fi
        ;;
      target|chrome|lock)
        if rm -rf "$target" 2>/dev/null && [ ! -e "$target" ]; then
          OK=$((OK + 1))
          FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
          printf 'REMOVED %s %s (%s)\n' "$kind" "$target" "$(fmt_bytes "$bytes")"
        else
          FAIL=$((FAIL + 1))
          printf 'FAILED %s %s\n' "$kind" "$target" >&2
        fi
        ;;
    esac
  done < "$PLAN_FILE"

  freed_human=$(fmt_bytes "$FREED_BYTES")
  printf 'Freed: %s/%s %s, %s (%s bytes)\n' "$OK" "$PLAN_COUNT" "$act_word" "$freed_human" "$FREED_BYTES"
  [ "$FAIL" -eq 0 ]
}

case "${1:-}" in
  ""|help|-h|--help)
    usage
    exit 0
    ;;
  clean)
    shift
    cmd_clean "$@"
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac
