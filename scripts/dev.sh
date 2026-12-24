#!/bin/sh
# Dev utilities for appbook. Plain sh + git + gh — never builds anything.
#
#   ./dev clean [--yes]   one pass that frees everything stale:
#                         1. merged and idle worktrees (never main, never uncommitted work)
#                         2. merged local branches no worktree uses (including squash-merged PRs)
#                         3. target/ in every idle worktree (merged or not) and in main checkout
#                         4. old Chrome for Testing builds except the version pinned in src/thumbs.rs
#                         5. stale browser/temp entries, merge-gate leftovers, and shared cargo targets
#                         6. processes left running from a removed worktree
#                         7. stale remote-tracking refs and locks whose holder PID is dead
#                         Prints every action, reason, bytes, and total. On a terminal it asks
#                         before applying; --yes skips the question. Piped without --yes it removes nothing.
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
  # Output: pid<TAB>ppid<TAB>elapsed<TAB>comm<TAB>args
  ps -Ao pid=,ppid=,etime=,args= 2>/dev/null | awk '
    {
      sub(/^[ \t]+/, "")
      if ($0 == "") next
      pid = $1
      ppid = $2
      etime = $3
      sub(/^[0-9]+[ \t]+[0-9]+[ \t]+[^ \t]+[ \t]+/, "")
      args = $0
      cmd = args
      sub(/[ \t].*$/, "", cmd)
      sub(/^.*\//, "", cmd)
      printf "%s\t%s\t%s\t%s\t%s\n", pid, ppid, etime, cmd, args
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
    find /proc -maxdepth 2 -name cwd -printf '%h\t%l\n' 2>/dev/null \
      | awk -F '\t' '$1 ~ /^\/proc\/[0-9]+$/ && $2 != "" { sub(/^\/proc\//, "", $1); sub(/ \(deleted\)$/, "", $2); printf "%s\t%s\n", $1, $2 }' \
      > "$raw" || true
    if [ ! -s "$raw" ]; then
      for pdir in /proc/[0-9]*; do
        [ -d "$pdir" ] || continue
        pid=${pdir#/proc/}
        cwd=$(readlink "$pdir/cwd" 2>/dev/null) || continue
        [ -n "$cwd" ] && printf '%s\t%s\n' "$pid" "${cwd% (deleted)}" >> "$raw"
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
    NR == FNR { ppid[$1] = $2; comm[$1] = $4; next }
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
    $4 == "cargo" || $4 == "rustc" || $4 == "cargo-clippy" || $4 == "clippy-driver" || $4 == "rustdoc" {
      args = $5
      outpid = $1
      outcomm = $4
      pos = index(args, w)
      while (pos > 0) {
        after = substr(args, pos + length(w), 1)
        if (after == "" || after == "/" || after == " " || after == "\t" || after == "\"" || after == "'"'"'" || after == ":" || after == ",") {
          printf "pid %s (%s)\n", outpid, outcomm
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
  if [ -r "/proc/$p/stat" ]; then
    state=$(sed 's/^.*) //' "/proc/$p/stat" 2>/dev/null | awk '{ print $1 }')
    [ "$state" = "Z" ] && return 1
  else
    state=$(ps -p "$p" -o stat= 2>/dev/null | tr -d ' \t\r\n')
    case "$state" in Z*) return 1 ;; esac
  fi
  kill -0 "$p" 2>/dev/null || ps -p "$p" >/dev/null 2>&1
}

elapsed_seconds() {
  printf '%s\n' "$1" | awk -F: '{
    day = 0; hour = 0; minute = 0; second = $NF
    if (NF >= 2) minute = $(NF - 1)
    if (NF >= 3) {
      split($1, dh, "-")
      if (dh[2] != "") { day = dh[1]; hour = dh[2] } else { hour = $1 }
    }
    printf "%.0f\n", day * 86400 + hour * 3600 + minute * 60 + second
  }'
}

newest_mtime() {
  [ -e "$1" ] || {
    printf '0\n'
    return 0
  }
  if find "$1" -maxdepth 0 -printf '%T@\n' >/dev/null 2>&1; then
    find "$1" -printf '%T@\n' 2>/dev/null | awk 'NR == 1 || $1 > m { m = $1 } END { printf "%.0f\n", m + 0 }'
  else
    find "$1" -exec stat -f '%m' {} + 2>/dev/null | awk 'NR == 1 || $1 > m { m = $1 } END { printf "%.0f\n", m + 0 }'
  fi
}

path_list_has() {
  # path, list-file: true when the path or anything beneath it is listed.
  awk -v p="$1" '$0 == p || index($0, p "/") == 1 { found = 1; exit } END { exit !found }' "$2"
}

proc_env_targets_dir() {
  # A cargo process usually keeps its cwd in the checkout, not in CARGO_TARGET_DIR.
  # On procfs, look for an exact target or one of its parents in that environment variable.
  dir_phys="$1"
  [ -d "/proc/$$" ] || return 1
  for env_file in /proc/[0-9]*/environ; do
    [ -r "$env_file" ] || continue
    pid=${env_file#/proc/}
    pid=${pid%/environ}
    case "$pid" in ''|*[!0-9]*|"$$") continue ;; esac
    if tr '\0' '\n' 2>/dev/null < "$env_file" | awk -v dir="$dir_phys" '
      /^CARGO_TARGET_DIR=/ {
        value = substr($0, length("CARGO_TARGET_DIR=") + 1)
        sub(/\/+$/, "", value)
        if (value != "" && (value == dir || index(dir, value "/") == 1)) found = 1
      }
      END { exit !found }
    '; then
      comm=$(awk -F '\t' -v p="$pid" '$1 == p { print $4; exit }' "$PS_FILE")
      printf 'pid %s (%s)\n' "$pid" "${comm:-unknown}"
      return 0
    fi
  done
  return 1
}

proc_args_in_dir() {
  dir_phys="$1"
  awk -F '\t' -v w="$dir_phys" -v self="$$" '
    $1 == self || $2 == self { next }
    {
      args = $5
      pos = index(args, w)
      while (pos > 0) {
        after = substr(args, pos + length(w), 1)
        if (after == "" || after == "/" || after == " " || after == "\t" || after == "\"" || after == "'"'"'" || after == ":" || after == "," || after == "=") {
          printf "pid %s (%s)\n", $1, $4
          exit
        }
        rest = substr(args, pos + 1)
        nextpos = index(rest, w)
        if (nextpos == 0) break
        pos = pos + nextpos
      }
    }
  ' "$PS_FILE"
}

collect_open_paths() {
  # Every path a process holds open, plus every cwd. Best-effort across procfs and lsof.
  out="$1"
  : > "$out"
  if [ -d "/proc/$$" ]; then
    find /proc -maxdepth 3 -path '/proc/[0-9]*/fd/*' -printf '%l\n' 2>/dev/null \
      | awk '/^\// { sub(/ \(deleted\)$/, ""); print }' > "$out"
    if [ ! -s "$out" ]; then
      for fd in /proc/[0-9]*/fd/*; do
        [ -L "$fd" ] || continue
        p=$(readlink "$fd" 2>/dev/null) || continue
        case "$p" in
          /*) printf '%s\n' "${p% (deleted)}" >> "$out" ;;
        esac
      done
    fi
    awk -F '\t' '$4 ~ /^\// { print $4 }' "$CWDS_FILE" >> "$out"
  elif command -v lsof >/dev/null 2>&1; then
    bounded 20 lsof -nP -Fn 2>/dev/null | awk '/^n\// { sub(/ \(deleted\)$/, "", $0); print substr($0, 2) }' > "$out"
  fi
  if [ -s "$out" ]; then
    awk '!seen[$0]++' "$out" > "$out.dedup" && mv "$out.dedup" "$out"
    return 0
  fi
  return 1
}

pid_in_own_lineage() {
  suspect="$1"
  cur="$$"
  depth=0
  while [ "$depth" -lt 100 ]; do
    [ "$cur" = "$suspect" ] && return 0
    case "$cur" in ''|0|1) return 1 ;; esac
    next=$(awk -F '\t' -v p="$cur" '$1 == p { print $2; exit }' "$PS_FILE")
    case "$next" in ''|*[!0-9]*) return 1 ;; esac
    cur="$next"
    depth=$((depth + 1))
  done
  return 1
}

stop_process_gracefully() {
  pid="$1"
  kill -TERM "$pid" 2>/dev/null || return 1
  n=0
  while [ "$n" -lt 30 ]; do
    if ! pid_alive "$pid"; then
      return 0
    fi
    sleep 0.1 2>/dev/null || sleep 1
    n=$((n + 1))
  done
  kill -KILL "$pid" 2>/dev/null || return 1
  n=0
  while [ "$n" -lt 20 ]; do
    if ! pid_alive "$pid"; then
      return 0
    fi
    sleep 0.1 2>/dev/null || sleep 1
    n=$((n + 1))
  done
  ! pid_alive "$pid"
}

is_cargo_target_dir() {
  [ -d "$1/debug" ] || [ -d "$1/release" ] || [ -d "$1/.fingerprint" ] || [ -f "$1/CACHEDIR.TAG" ]
}

collect_ghost_candidates() {
  # Output: pid<TAB>tree-name<TAB>cwd|argv for processes tied to direct children of $1.
  root="$1"
  out="$2"
  : > "$out"
  awk -F '\t' -v root="$root" '
    index($4, root "/") == 1 {
      rest = substr($4, length(root) + 2)
      split(rest, part, "/")
      if (part[1] != "") printf "%s\t%s\tcwd\n", $1, part[1]
    }
  ' "$CWDS_FILE" >> "$out"
  awk -F '\t' -v root="$root" '
    index($5, root "/") > 0 {
      at = index($5, root "/")
      rest = substr($5, at + length(root) + 1)
      split(rest, token, /[ \t;]/)
      name = token[1]
      while (substr(name, 1, 1) == "\"" || substr(name, 1, 1) == sprintf("%c", 39)) name = substr(name, 2)
      while (length(name) > 0) {
        ch = substr(name, length(name), 1)
        if (ch != "\"" && ch != sprintf("%c", 39) && ch != ",") break
        name = substr(name, 1, length(name) - 1)
      }
      split(name, part, "/")
      if (part[1] != "") printf "%s\t%s\targv\n", $1, part[1]
    }
  ' "$PS_FILE" >> "$out"
  awk '!seen[$0]++' "$out" > "$out.dedup" 2>/dev/null && mv "$out.dedup" "$out" || true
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
  trap 'rm -rf "$TMP_WORK"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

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
    bounded 30 git -C "$REPO_ROOT" fetch -q --no-prune origin 2>/dev/null || true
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
        if awk -F '\t' -v p="$entry_phys" 'index($5, p) > 0 { found = 1; exit } END { exit !found }' "$PS_FILE"; then
          printf 'KEEP %s Chrome process running\n' "$entry"
          continue
        fi
        bytes=$(dir_bytes "$entry")
        add_plan "chrome" "$entry" "" "$bytes" "old Chrome for Testing build (pinned $pinned_ver)"
      done
    fi
  fi

  # ── 5. Processes left behind by a removed worktree ────────────────────────────────────────
  GHOST_MIN_AGE=${APPBOOK_GHOST_MIN_AGE:-600}
  case "$GHOST_MIN_AGE" in ''|*[!0-9]*) GHOST_MIN_AGE=600 ;; esac
  if [ -n "$herdr_dir" ]; then
    ghost_root=$(phys_path "$herdr_dir")
    GHOST_CANDIDATES="$TMP_WORK/ghost_candidates.tsv"
    PLANNED_GHOSTS="$TMP_WORK/planned_ghosts.txt"
    : > "$PLANNED_GHOSTS"
    collect_ghost_candidates "$ghost_root" "$GHOST_CANDIDATES"
    while IFS="$(printf '\t')" read -r pid ghost_name ghost_source; do
      [ -n "$pid" ] || continue
      case "$pid" in *[!0-9]*|'') continue ;; esac
      grep -qxF "$pid" "$PLANNED_GHOSTS" 2>/dev/null && continue
      ghost_tree="$ghost_root/$ghost_name"
      # Registered trees, and trees that still exist (even as unregistered husks), are owned by
      # the worktree and husk checks above rather than by process cleanup.
      grep -qxF "$(phys_path "$ghost_tree")" "$SEEN_WTS" 2>/dev/null && continue
      [ -e "$ghost_tree" ] && continue
      pid_alive "$pid" || continue
      pid_uid=$(ps -p "$pid" -o uid= 2>/dev/null | awk 'NR == 1 { print $1 }')
      if [ -z "$pid_uid" ]; then
        printf 'KEEP process %s owner unreadable\n' "$pid"
        continue
      fi
      if [ "$pid_uid" != "$(id -u)" ]; then
        printf 'KEEP process %s owned by another user\n' "$pid"
        continue
      fi
      if agent=$(live_agent_for "$ghost_name" "" "$AGENTS_FILE"); then
        printf 'KEEP process %s live agent %s\n' "$pid" "$agent"
        continue
      fi
      if pid_in_own_lineage "$pid"; then
        printf 'KEEP process %s part of this clean command\n' "$pid"
        continue
      fi
      elapsed=$(awk -F '\t' -v p="$pid" '$1 == p { print $3; exit }' "$PS_FILE")
      age=$(elapsed_seconds "$elapsed")
      case "$age" in ''|*[!0-9]*) age=0 ;; esac
      if [ "$age" -lt "$GHOST_MIN_AGE" ]; then
        printf 'KEEP process %s too recent to retire safely\n' "$pid"
        continue
      fi
      printf '%s\n' "$pid" >> "$PLANNED_GHOSTS"
      add_plan "process" "$pid" "$ghost_tree" "0" "$ghost_source belongs to removed worktree $ghost_tree"
    done < "$GHOST_CANDIDATES"
  fi

  # ── 6. Old browser and appbook temporary entries nothing holds ────────────────────────────
  OPEN_PATHS="$TMP_WORK/open_paths.txt"
  OPEN_PATHS_OK=0
  if collect_open_paths "$OPEN_PATHS"; then
    OPEN_PATHS_OK=1
  fi
  tmp_root=${APPBOOK_TMP_ROOT:-/tmp}
  [ "$tmp_root" = "/" ] || tmp_root=${tmp_root%/}
  TMP_MIN_AGE=${APPBOOK_TMP_MIN_AGE:-86400}
  case "$TMP_MIN_AGE" in ''|*[!0-9]*) TMP_MIN_AGE=86400 ;; esac
  if [ -d "$tmp_root" ]; then
    TMP_CANDIDATES="$TMP_WORK/tmp_candidates.txt"
    TMP_SWEEP="$TMP_WORK/tmp_sweep.txt"
    : > "$TMP_CANDIDATES"
    : > "$TMP_SWEEP"
    now=$(date +%s)
    for entry in "$tmp_root"/appbook-chrome-* "$tmp_root"/appbook-dev-clean.* "$tmp_root"/.com.google.Chrome.* "$tmp_root"/.org.chromium.Chromium.*; do
      [ -e "$entry" ] || continue
      if [ -L "$entry" ]; then
        printf 'KEEP %s symlink temp entry\n' "$entry"
        continue
      fi
      newest=$(newest_mtime "$entry")
      if [ "$newest" -le 0 ]; then
        printf 'KEEP %s age unreadable\n' "$entry"
        continue
      fi
      if [ $((now - newest)) -ge "$TMP_MIN_AGE" ]; then
        printf '%s\n' "$entry" >> "$TMP_CANDIDATES"
      fi
    done
    if [ -s "$TMP_CANDIDATES" ]; then
      if [ "$OPEN_PATHS_OK" != "1" ]; then
        while IFS= read -r entry; do
          printf 'KEEP %s open files unreadable\n' "$entry"
        done < "$TMP_CANDIDATES"
      else
        tmp_count=0
        tmp_bytes=0
        while IFS= read -r entry; do
          [ -n "$entry" ] || continue
          entry_phys=$(phys_path "$entry")
          held_by=""
          if path_list_has "$entry_phys" "$OPEN_PATHS"; then
            held_by="open file"
          elif proc_hit=$(proc_args_in_dir "$entry_phys") && [ -n "$proc_hit" ]; then
            held_by="$proc_hit"
          fi
          if [ -n "$held_by" ]; then
            printf 'KEEP %s held by process (%s)\n' "$entry" "$held_by"
            continue
          fi
          printf '%s\n' "$entry" >> "$TMP_SWEEP"
          tmp_count=$((tmp_count + 1))
          tmp_bytes=$(add_bytes "$tmp_bytes" "$(dir_bytes "$entry")")
        done < "$TMP_CANDIDATES"
        if [ "$tmp_count" -gt 0 ]; then
          if [ "$tmp_count" -eq 1 ]; then
            tmp_reason="1 browser/temp entry untouched for ${TMP_MIN_AGE}s; no process holds it"
          else
            tmp_reason="$tmp_count browser/temp entries untouched for ${TMP_MIN_AGE}s; no process holds them"
          fi
          add_plan "temp-group" "$tmp_root" "$TMP_SWEEP" "$tmp_bytes" "$tmp_reason"
        fi
      fi
    fi
  fi

  # ── 7. Shared cargo target directories idle for seven days ────────────────────────────────
  TARGET_MIN_AGE=${APPBOOK_SHARED_TARGET_MIN_AGE:-604800}
  case "$TARGET_MIN_AGE" in ''|*[!0-9]*) TARGET_MIN_AGE=604800 ;; esac
  SHARED_BASES="$TMP_WORK/shared_target_bases.txt"
  SHARED_DIRS="$TMP_WORK/shared_target_dirs.txt"
  : > "$SHARED_BASES"
  : > "$SHARED_DIRS"
  if [ -n "${APPBOOK_SHARED_TARGET_DIRS:-}" ]; then
    printf '%s\n' "$APPBOOK_SHARED_TARGET_DIRS" | tr ':' '\n' > "$SHARED_BASES"
  else
    cache_base=$(cache_base_dir)
    printf '%s\n' "$cache_base/appbook-target" "$cache_base/appbook/target" "$cache_base/cargo-targets/appbook" > "$SHARED_BASES"
    if [ -d "$cache_base" ]; then
      for discovered in "$cache_base"/*appbook*target* "$cache_base"/*target*appbook*; do
        [ -d "$discovered" ] || continue
        if [ -L "$discovered" ]; then
          printf 'KEEP %s symlink shared-target root\n' "$discovered"
          continue
        fi
        printf '%s\n' "$discovered" >> "$SHARED_BASES"
      done
    fi
  fi
  while IFS= read -r base; do
    [ -n "$base" ] && [ -d "$base" ] || continue
    for candidate in "$base" "$base"/* "$base"/*/*; do
      [ -d "$candidate" ] || continue
      if is_cargo_target_dir "$candidate"; then
        phys_path "$candidate" >> "$SHARED_DIRS"
      fi
    done
  done < "$SHARED_BASES"
  if [ -s "$SHARED_DIRS" ]; then
    sort -u "$SHARED_DIRS" > "$SHARED_DIRS.sorted" && mv "$SHARED_DIRS.sorted" "$SHARED_DIRS"
    now=$(date +%s)
    while IFS= read -r target_dir; do
      [ -n "$target_dir" ] || continue
      newest=$(newest_mtime "$target_dir")
      if [ "$newest" -le 0 ]; then
        printf 'KEEP %s age unreadable\n' "$target_dir"
        continue
      fi
      if [ $((now - newest)) -lt "$TARGET_MIN_AGE" ]; then
        continue
      fi
      held_by=""
      if [ "$OPEN_PATHS_OK" = "1" ] && path_list_has "$target_dir" "$OPEN_PATHS"; then
        held_by="open file"
      elif proc_hit=$(proc_env_targets_dir "$target_dir") && [ -n "$proc_hit" ]; then
        held_by="$proc_hit"
      elif [ "$OPEN_PATHS_OK" != "1" ]; then
        held_by="open files unreadable"
      elif proc_hit=$(proc_args_in_dir "$target_dir") && [ -n "$proc_hit" ]; then
        held_by="$proc_hit"
      fi
      if [ -n "$held_by" ]; then
        printf 'KEEP %s shared cargo target held by process (%s)\n' "$target_dir" "$held_by"
        continue
      fi
      bytes=$(dir_bytes "$target_dir")
      add_plan "shared-target" "$target_dir" "" "$bytes" "shared cargo target untouched for ${TARGET_MIN_AGE}s and rebuildable"
    done < "$SHARED_DIRS"
  fi

  # ── 8. Stale merge-gate temporary entries ─────────────────────────────────────────────────
  if [ -n "${APPBOOK_GATE_TMP:-}" ]; then
    gate_base="$APPBOOK_GATE_TMP"
    gate_owned_all=1
  else
    gate_base="$(cache_base_dir)/gate-tmp"
    gate_owned_all=0
  fi
  GATE_MIN_AGE=${APPBOOK_GATE_TMP_MIN_AGE:-86400}
  case "$GATE_MIN_AGE" in ''|*[!0-9]*) GATE_MIN_AGE=86400 ;; esac
  gate_base=${gate_base%/}
  gate_phys=$(phys_path "$gate_base")
  cache_phys=$(phys_path "$(cache_base_dir)")
  home_phys=$(phys_path "$HOME")
  if [ -d "$gate_base" ]; then
    case "$gate_phys" in
      /|/tmp|/var/tmp|"$home_phys"|"$cache_phys")
        printf 'KEEP %s shared or unsafe gate-tmp root\n' "$gate_base"
        gate_base=""
        ;;
    esac
  fi
  if [ -n "$gate_base" ] && [ -d "$gate_base" ]; then
    GATE_SWEEP="$TMP_WORK/gate_sweep.txt"
    : > "$GATE_SWEEP"
    now=$(date +%s)
    git_common=$(git -C "$REPO_ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
    git_common=$(phys_path "$git_common")
    if [ -z "$git_common" ]; then
      printf 'KEEP %s git common dir unreadable\n' "$gate_base"
    else
      for entry in "$gate_base"/*; do
        [ -e "$entry" ] || continue
        entry_phys=$(phys_path "$entry")
        if [ -L "$entry" ]; then
          printf 'KEEP %s symlink gate-tmp entry\n' "$entry"
          continue
        fi
        # A currently registered worktree already received the worktree verdict above.
        if grep -qxF "$entry_phys" "$SEEN_WTS" 2>/dev/null; then
          continue
        fi
        newest=$(newest_mtime "$entry")
        if [ "$newest" -le 0 ]; then
          printf 'KEEP %s age unreadable\n' "$entry"
          continue
        fi
        if [ $((now - newest)) -lt "$GATE_MIN_AGE" ]; then
          continue
        fi
        held_by=""
        if [ "$OPEN_PATHS_OK" = "1" ] && path_list_has "$entry_phys" "$OPEN_PATHS"; then
          held_by="open file"
        elif [ "$OPEN_PATHS_OK" != "1" ]; then
          held_by="open files unreadable"
        elif proc_hit=$(proc_in_dir "$entry_phys" "$CWDS_FILE") && [ -n "$proc_hit" ]; then
          held_by="$proc_hit"
        elif proc_hit=$(proc_args_in_dir "$entry_phys") && [ -n "$proc_hit" ]; then
          held_by="$proc_hit"
        fi
        if [ -n "$held_by" ]; then
          printf 'KEEP %s gate-tmp entry held by process (%s)\n' "$entry" "$held_by"
          continue
        fi

        if [ -f "$entry/.git" ]; then
          gd=$(sed -n 's/^gitdir:[[:space:]]*//p' "$entry/.git" | head -n 1)
          case "$gd" in
            /*) gd_abs="$gd" ;;
            *) gd_abs="$entry/$gd" ;;
          esac
          gd_phys=$(phys_path "$gd_abs")
          case "$gd_phys" in
            "$git_common"/worktrees/*) ;;
            *)
              printf 'KEEP %s ownership unknown\n' "$entry"
              continue
              ;;
          esac
          if [ ! -d "$gd_phys" ]; then
            printf 'KEEP %s git metadata unreadable\n' "$entry"
            continue
          fi
          for meta in "$gd_phys/index" "$gd_phys/logs/HEAD"; do
            meta_newest=$(newest_mtime "$meta")
            if [ "$meta_newest" -gt "$newest" ]; then
              newest="$meta_newest"
            fi
          done
          if [ $((now - newest)) -lt "$GATE_MIN_AGE" ]; then
            continue
          fi
          if ! status_out=$(git -c status.showUntrackedFiles=normal -C "$entry" status --porcelain --ignore-submodules=none 2>/dev/null); then
            printf 'KEEP %s status unreadable\n' "$entry"
            continue
          fi
          if printf '%s\n' "$status_out" | awk 'NF { found=1; exit } END { exit !found }'; then
            printf 'KEEP %s uncommitted work\n' "$entry"
            continue
          fi
          gate_head=$(git -C "$entry" rev-parse HEAD 2>/dev/null || true)
          if ! merged_reason "$gate_head" "$PRS_FILE" >/dev/null 2>&1; then
            printf 'KEEP %s unmerged or unpushed\n' "$entry"
            continue
          fi
        elif [ "$gate_owned_all" != "1" ]; then
          printf 'KEEP %s ownership unknown\n' "$entry"
          continue
        fi
        printf '%s\n' "$entry" >> "$GATE_SWEEP"
      done
      if [ -s "$GATE_SWEEP" ]; then
        gate_count=$(awk 'END { print NR + 0 }' "$GATE_SWEEP")
        gate_bytes=0
        while IFS= read -r entry; do
          gate_bytes=$(add_bytes "$gate_bytes" "$(dir_bytes "$entry")")
        done < "$GATE_SWEEP"
        if [ "$gate_count" -eq 1 ]; then
          gate_reason="1 merge-gate temp entry untouched for ${GATE_MIN_AGE}s; no process holds it"
        else
          gate_reason="$gate_count merge-gate temp entries untouched for ${GATE_MIN_AGE}s; no process holds them"
        fi
        add_plan "gate-tmp-group" "$gate_base" "$GATE_SWEEP" "$gate_bytes" "$gate_reason"
      fi
    fi
  fi

  # ── 9. Remote-tracking refs whose upstream branch is gone ─────────────────────────────────
  if [ -n "$origin_url" ]; then
    origin_name="origin"
    if prune_probe=$(git -C "$REPO_ROOT" remote prune "$origin_name" --dry-run 2>/dev/null); then
      REMOTE_REFS_FILE="$TMP_WORK/remote_refs.txt"
      : > "$REMOTE_REFS_FILE"
      printf '%s\n' "$prune_probe" | awk '/\[would prune\]/ { print $NF }' | while IFS= read -r ref; do
        case "$ref" in
          "$origin_name"/*) ;;
          *) continue ;;
        esac
        ref_oid=$(git -C "$REPO_ROOT" rev-parse --verify "refs/remotes/$ref" 2>/dev/null || true)
        [ -n "$ref_oid" ] && printf '%s\t%s\n' "$ref" "$ref_oid" >> "$REMOTE_REFS_FILE"
      done
      stale_remote_count=$(awk 'END { print NR + 0 }' "$REMOTE_REFS_FILE")
      if [ "$stale_remote_count" -gt 0 ]; then
        add_plan "remote-refs" "origin" "$REMOTE_REFS_FILE" "0" "$stale_remote_count remote-tracking refs no longer exist on origin"
      fi
    else
      printf 'KEEP remote-tracking refs origin unreachable\n'
    fi
  fi

  # ── 10. Locks whose holder PID is dead ─────────────────────────────────────────────────────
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
    if [ -t 0 ] && [ -t 1 ]; then
      printf 'Apply %s %s, %s (%s bytes)? [y/N] ' "$PLAN_COUNT" "$act_word" "$total_human" "$PLAN_BYTES"
      answer=""
      read -r answer || answer=""
      case "$answer" in
        y|Y|yes|YES|Yes) APPLY=1 ;;
        *)
          printf 'Not applied; run ./dev clean --yes to apply without asking\n'
          return 0
          ;;
      esac
    else
      printf 'Total: %s %s, %s (%s bytes) — dry run; run ./dev clean --yes to apply\n' \
        "$PLAN_COUNT" "$act_word" "$total_human" "$PLAN_BYTES"
      return 0
    fi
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
      process)
        case "$target" in
          ''|*[!0-9]*)
            FAIL=$((FAIL + 1))
            printf 'FAILED process %s (invalid pid)\n' "$target" >&2
            ;;
          *)
            if stop_process_gracefully "$target"; then
              OK=$((OK + 1))
              printf 'REMOVED process %s (0 B)\n' "$target"
            else
              FAIL=$((FAIL + 1))
              printf 'FAILED process %s\n' "$target" >&2
            fi
            ;;
        esac
        ;;
      temp-group|gate-tmp-group)
        group_fail=0
        while IFS= read -r victim; do
          [ -n "$victim" ] || continue
          victim_name=$(basename "$victim")
          case "$victim" in
            "$target"/*) ;;
            *) group_fail=1; printf 'FAILED temp-group %s (outside root)\n' "$victim" >&2; continue ;;
          esac
          if [ "$kind" = "temp-group" ]; then
            case "$victim_name" in
              appbook-chrome-*|appbook-dev-clean.*|.com.google.Chrome.*|.org.chromium.Chromium.*) ;;
              *) group_fail=1; printf 'FAILED temp-group %s (unexpected shape)\n' "$victim" >&2; continue ;;
            esac
          fi
          if [ -L "$victim" ]; then
            group_fail=1
            printf 'FAILED temp-group %s (symlink)\n' "$victim" >&2
            continue
          fi
          if ! rm -rf -- "$victim" 2>/dev/null || [ -e "$victim" ]; then
            group_fail=1
            printf 'FAILED temp-group %s\n' "$victim" >&2
          fi
        done < "$extra"
        if [ "$group_fail" -eq 0 ]; then
          OK=$((OK + 1))
          FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
          printf 'REMOVED %s %s (%s)\n' "$kind" "$target" "$(fmt_bytes "$bytes")"
        else
          FAIL=$((FAIL + 1))
        fi
        ;;
      remote-refs)
        remote_fail=0
        while IFS="$(printf '\t')" read -r ref ref_oid; do
          [ -n "$ref" ] || continue
          case "$ref" in
            "$target"/*) ;;
            *) remote_fail=1; printf 'FAILED remote-refs %s (unexpected ref)\n' "$ref" >&2; continue ;;
          esac
          if ! git -C "$REPO_ROOT" update-ref -d "refs/remotes/$ref" "$ref_oid" >/dev/null 2>&1; then
            if git -C "$REPO_ROOT" show-ref --verify --quiet "refs/remotes/$ref"; then
              remote_fail=1
              printf 'FAILED remote-refs %s\n' "$ref" >&2
            fi
          fi
        done < "$extra"
        if [ "$remote_fail" -eq 0 ]; then
          OK=$((OK + 1))
          printf 'REMOVED remote-refs %s (0 B)\n' "$target"
        else
          FAIL=$((FAIL + 1))
        fi
        ;;
      target|chrome|lock|shared-target)
        if rm -rf -- "$target" 2>/dev/null && [ ! -e "$target" ]; then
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
