#!/bin/sh
# Dev utilities for appbook. Plain sh + git + gh — never builds anything.
#
#   ./dev clean [--yes]   one pass that frees everything stale:
#                         1. merged and idle worktrees (never main, never uncommitted work)
#                         2. merged local branches no worktree uses (including squash-merged PRs)
#                         3. target/ in every idle worktree (merged or not) and in main checkout
#                         4. old Chrome for Testing builds except the version pinned in src/thumbs.rs
#                         5. stale appbook temp entries, merge-gate leftovers, cache checkouts, shared cargo targets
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
    if [ ! -d "$APPBOOK_REPO_ROOT" ]; then
      printf 'error: APPBOOK_REPO_ROOT is not a directory: %s\n' "$APPBOOK_REPO_ROOT" >&2
      exit 2
    fi
    if r=$(git -C "$APPBOOK_REPO_ROOT" rev-parse --show-toplevel 2>/dev/null); then
      phys_path "$r"
      return 0
    fi
    printf 'error: APPBOOK_REPO_ROOT is not inside a git repository: %s\n' "$APPBOOK_REPO_ROOT" >&2
    exit 2
  fi
  if r=$(git rev-parse --show-toplevel 2>/dev/null); then
    phys_path "$r"
    return 0
  fi
  printf 'error: not inside a git repository (run from a repository or set APPBOOK_REPO_ROOT)\n' >&2
  exit 2
}

path_is_same_or_ancestor() {
  psa_anc=${1%/}
  psa_tgt=${2%/}
  [ -n "$psa_anc" ] || psa_anc="/"
  [ -n "$psa_tgt" ] || psa_tgt="/"
  if [ "$psa_anc" = "/" ]; then
    return 0
  fi
  case "$psa_tgt" in
    "$psa_anc"|"$psa_anc"/*) return 0 ;;
  esac
  return 1
}

real_user_home() {
  ruh_user=$(id -un 2>/dev/null || true)
  [ -n "$ruh_user" ] || return 0
  if [ -r /etc/passwd ]; then
    ruh_dir=$(awk -F: -v u="$ruh_user" '$1 == u { print $6; exit }' /etc/passwd 2>/dev/null || true)
    if [ -n "$ruh_dir" ]; then
      phys_path "$ruh_dir"
      return 0
    fi
  fi
  if command -v dscl >/dev/null 2>&1; then
    ruh_dir=$(dscl . -read "/Users/$ruh_user" NFSHomeDirectory 2>/dev/null | awk '{ print $2; exit }' || true)
    if [ -n "$ruh_dir" ]; then
      phys_path "$ruh_dir"
      return 0
    fi
  fi
  return 0
}

resolve_path_for_guard() {
  rpg_raw="$1"
  [ -n "$rpg_raw" ] || return 1
  case "$rpg_raw" in
    /*) rpg_cur="$rpg_raw" ;;
    *) rpg_cur="$PWD/$rpg_raw" ;;
  esac
  while [ "$rpg_cur" != "/" ]; do
    case "$rpg_cur" in
      */) rpg_cur=${rpg_cur%/} ;;
      *) break ;;
    esac
  done
  rpg_tail=""
  while [ ! -e "$rpg_cur" ] && [ ! -L "$rpg_cur" ]; do
    rpg_base=$(basename "$rpg_cur")
    rpg_parent=$(dirname "$rpg_cur")
    case "$rpg_base" in
      .|..) return 1 ;;
    esac
    if [ "$rpg_parent" = "$rpg_cur" ]; then
      break
    fi
    rpg_tail="/$rpg_base$rpg_tail"
    rpg_cur="$rpg_parent"
  done
  if [ -d "$rpg_cur" ]; then
    rpg_phys=$(phys_path "$rpg_cur")
  else
    rpg_pdir=$(phys_path "$(dirname "$rpg_cur")")
    rpg_pbase=$(basename "$rpg_cur")
    if [ "$rpg_pdir" = "/" ]; then
      rpg_phys="/$rpg_pbase"
    else
      rpg_phys="$rpg_pdir/$rpg_pbase"
    fi
  fi
  if [ "$rpg_phys" = "/" ]; then
    rpg_out="${rpg_tail:-/}"
  else
    rpg_out="${rpg_phys%/}${rpg_tail}"
  fi
  case "$rpg_out/" in
    */../*|*/./*) return 1 ;;
  esac
  printf '%s\n' "$rpg_out"
}

is_safe_env_tmpdir() {
  ist_dir="$1"
  [ -n "$ist_dir" ] && [ -d "$ist_dir" ] || return 1
  case "$ist_dir" in
    /|/home|/Users|/var|/private|/private/var|/etc|/usr|/opt|/root) return 1 ;;
  esac
  if [ -n "$GUARD_REAL_HOME" ] && path_is_same_or_ancestor "$ist_dir" "$GUARD_REAL_HOME"; then
    return 1
  fi
  if [ -n "$SCRIPT_DIR" ] && path_is_same_or_ancestor "$ist_dir" "$SCRIPT_DIR"; then
    return 1
  fi
  if [ -n "$GUARD_SCRIPT_COMMON" ] && path_is_same_or_ancestor "$ist_dir" "$GUARD_SCRIPT_COMMON"; then
    return 1
  fi
  return 0
}

throwaway_root_of() {
  tro_path="$1"
  [ -n "$tro_path" ] || return 1
  tro_best_base=""
  for tro_cand_base in "$GUARD_TMP_PHYS" "$GUARD_VAR_TMP_PHYS" "$GUARD_ENV_TMPDIR_PHYS"; do
    [ -n "$tro_cand_base" ] || continue
    case "$tro_path" in
      "$tro_cand_base"/*)
        if [ "${#tro_cand_base}" -gt "${#tro_best_base}" ]; then
          tro_best_base="$tro_cand_base"
        fi
        ;;
    esac
  done
  [ -n "$tro_best_base" ] || return 1
  tro_rest=${tro_path#"$tro_best_base"/}
  tro_first=${tro_rest%%/*}
  case "$tro_first" in
    ''|.|..) return 1 ;;
  esac
  tro_root="$tro_best_base/$tro_first"
  if [ -n "$GUARD_REAL_HOME" ] && path_is_same_or_ancestor "$tro_root" "$GUARD_REAL_HOME"; then
    return 1
  fi
  if [ -n "$SCRIPT_DIR" ] && path_is_same_or_ancestor "$tro_root" "$SCRIPT_DIR"; then
    return 1
  fi
  if [ -n "$GUARD_SCRIPT_COMMON" ] && path_is_same_or_ancestor "$tro_root" "$GUARD_SCRIPT_COMMON"; then
    return 1
  fi
  printf '%s\n' "$tro_root"
}

refuse_test_sandbox() {
  rts_reason="$1"
  printf 'REFUSED %s %s\n' "$REPO_ROOT" "$rts_reason"
  printf 'Total: 0 actions, 0 B (0 bytes) — refused; nothing will be removed\n'
  if [ "$APPLY" -eq 1 ]; then
    printf 'error: refusing to remove anything: %s\n' "$rts_reason" >&2
  fi
  exit 2
}

check_guard_path_var() {
  cgp_name="$1"
  cgp_val="$2"
  cgp_expected="$3"
  if ! cgp_norm=$(resolve_path_for_guard "$cgp_val"); then
    refuse_test_sandbox "test variable $cgp_name ($cgp_val) cannot be resolved inside throwaway root $cgp_expected"
  fi
  if ! cgp_root=$(throwaway_root_of "$cgp_norm"); then
    refuse_test_sandbox "test variable $cgp_name ($cgp_val) and target repository ($REPO_ROOT) are not inside the same throwaway root"
  fi
  if [ "$cgp_root" != "$cgp_expected" ]; then
    refuse_test_sandbox "test variable $cgp_name ($cgp_val) and target repository ($REPO_ROOT) are not inside the same throwaway root"
  fi
}

check_test_sandbox_guard() {
  TEST_SANDBOX_ROOT=""
  tsg_vars=""
  for tsg_name in \
    APPBOOK_CHROME_CACHE_DIR \
    APPBOOK_LOCK_DIR \
    APPBOOK_TMP_ROOT \
    APPBOOK_GATE_TMP \
    APPBOOK_SHARED_TARGET_DIRS \
    APPBOOK_WORKTREES_DIR \
    APPBOOK_GHOST_MIN_AGE \
    APPBOOK_TMP_MIN_AGE \
    APPBOOK_SHARED_TARGET_MIN_AGE \
    APPBOOK_CACHE_ITEM_MIN_AGE \
    APPBOOK_GATE_TMP_MIN_AGE \
    APPBOOK_CLEAN_NO_PROCFS; do
    tsg_is_set=0
    case "$tsg_name" in
      APPBOOK_CHROME_CACHE_DIR) [ -n "${APPBOOK_CHROME_CACHE_DIR:-}" ] && tsg_is_set=1 ;;
      APPBOOK_LOCK_DIR) [ -n "${APPBOOK_LOCK_DIR:-}" ] && tsg_is_set=1 ;;
      APPBOOK_TMP_ROOT) [ -n "${APPBOOK_TMP_ROOT:-}" ] && tsg_is_set=1 ;;
      APPBOOK_GATE_TMP) [ -n "${APPBOOK_GATE_TMP:-}" ] && tsg_is_set=1 ;;
      APPBOOK_SHARED_TARGET_DIRS) [ -n "${APPBOOK_SHARED_TARGET_DIRS:-}" ] && tsg_is_set=1 ;;
      APPBOOK_WORKTREES_DIR) [ -n "${APPBOOK_WORKTREES_DIR:-}" ] && tsg_is_set=1 ;;
      APPBOOK_GHOST_MIN_AGE) [ -n "${APPBOOK_GHOST_MIN_AGE:-}" ] && tsg_is_set=1 ;;
      APPBOOK_TMP_MIN_AGE) [ -n "${APPBOOK_TMP_MIN_AGE:-}" ] && tsg_is_set=1 ;;
      APPBOOK_SHARED_TARGET_MIN_AGE) [ -n "${APPBOOK_SHARED_TARGET_MIN_AGE:-}" ] && tsg_is_set=1 ;;
      APPBOOK_CACHE_ITEM_MIN_AGE) [ -n "${APPBOOK_CACHE_ITEM_MIN_AGE:-}" ] && tsg_is_set=1 ;;
      APPBOOK_GATE_TMP_MIN_AGE) [ -n "${APPBOOK_GATE_TMP_MIN_AGE:-}" ] && tsg_is_set=1 ;;
      APPBOOK_CLEAN_NO_PROCFS) [ -n "${APPBOOK_CLEAN_NO_PROCFS:-}" ] && tsg_is_set=1 ;;
    esac
    if [ "$tsg_is_set" -eq 1 ]; then
      if [ -n "$tsg_vars" ]; then
        tsg_vars="$tsg_vars, $tsg_name"
      else
        tsg_vars="$tsg_name"
      fi
    fi
  done
  [ -n "$tsg_vars" ] || return 0

  GUARD_REAL_HOME=$(real_user_home)
  GUARD_SCRIPT_COMMON=""
  if tsg_sc=$(git -C "$SCRIPT_DIR/.." rev-parse --path-format=absolute --git-common-dir 2>/dev/null); then
    GUARD_SCRIPT_COMMON=$(phys_path "$tsg_sc")
  fi
  GUARD_TMP_PHYS=""
  [ -d /tmp ] && GUARD_TMP_PHYS=$(phys_path /tmp)
  GUARD_VAR_TMP_PHYS=""
  [ -d /var/tmp ] && GUARD_VAR_TMP_PHYS=$(phys_path /var/tmp)
  GUARD_ENV_TMPDIR_PHYS=""
  if [ -n "${TMPDIR:-}" ] && [ -d "$TMPDIR" ]; then
    tsg_env_tmp=$(phys_path "$TMPDIR")
    if is_safe_env_tmpdir "$tsg_env_tmp"; then
      GUARD_ENV_TMPDIR_PHYS="$tsg_env_tmp"
    fi
  fi

  if ! tsg_repo_root=$(throwaway_root_of "$REPO_ROOT"); then
    refuse_test_sandbox "test variable set ($tsg_vars) and target repository ($REPO_ROOT) is not inside a throwaway root"
  fi
  tsg_repo_common=$(git -C "$REPO_ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
  tsg_repo_common=$(phys_path "$tsg_repo_common")
  if [ -z "$tsg_repo_common" ]; then
    refuse_test_sandbox "test variable set ($tsg_vars) and target repository git metadata is unreadable"
  fi
  if [ -n "$GUARD_SCRIPT_COMMON" ] && [ "$tsg_repo_common" = "$GUARD_SCRIPT_COMMON" ]; then
    refuse_test_sandbox "test variable set ($tsg_vars) and target repository ($REPO_ROOT) shares git metadata with this script's repository"
  fi
  if ! tsg_common_root=$(throwaway_root_of "$tsg_repo_common") || [ "$tsg_common_root" != "$tsg_repo_root" ]; then
    refuse_test_sandbox "test variable set ($tsg_vars) and target repository git metadata ($tsg_repo_common) is not inside throwaway root $tsg_repo_root"
  fi

  if [ -z "${HOME:-}" ]; then
    refuse_test_sandbox "test variable set ($tsg_vars) and HOME is unset (must be inside throwaway root $tsg_repo_root)"
  fi
  if ! tsg_home_norm=$(resolve_path_for_guard "$HOME") \
    || ! tsg_home_root=$(throwaway_root_of "$tsg_home_norm") \
    || [ "$tsg_home_root" != "$tsg_repo_root" ]; then
    refuse_test_sandbox "test variable set ($tsg_vars) and HOME ($HOME) and target repository ($REPO_ROOT) are not inside the same throwaway root"
  fi

  if [ -n "${XDG_CACHE_HOME:-}" ]; then
    check_guard_path_var "XDG_CACHE_HOME" "$XDG_CACHE_HOME" "$tsg_repo_root"
  fi
  if [ -n "${APPBOOK_CHROME_CACHE_DIR:-}" ]; then
    check_guard_path_var "APPBOOK_CHROME_CACHE_DIR" "$APPBOOK_CHROME_CACHE_DIR" "$tsg_repo_root"
  fi
  if [ -n "${APPBOOK_LOCK_DIR:-}" ]; then
    check_guard_path_var "APPBOOK_LOCK_DIR" "$APPBOOK_LOCK_DIR" "$tsg_repo_root"
  fi
  if [ -n "${APPBOOK_TMP_ROOT:-}" ]; then
    check_guard_path_var "APPBOOK_TMP_ROOT" "$APPBOOK_TMP_ROOT" "$tsg_repo_root"
  fi
  if [ -n "${APPBOOK_GATE_TMP:-}" ]; then
    check_guard_path_var "APPBOOK_GATE_TMP" "$APPBOOK_GATE_TMP" "$tsg_repo_root"
  fi
  if [ -n "${APPBOOK_WORKTREES_DIR:-}" ]; then
    check_guard_path_var "APPBOOK_WORKTREES_DIR" "$APPBOOK_WORKTREES_DIR" "$tsg_repo_root"
  fi
  if [ -n "${APPBOOK_SHARED_TARGET_DIRS:-}" ]; then
    tsg_rest="$APPBOOK_SHARED_TARGET_DIRS"
    tsg_seen_shared=0
    while :; do
      case "$tsg_rest" in
        *:*)
          tsg_part=${tsg_rest%%:*}
          tsg_rest=${tsg_rest#*:}
          ;;
        *)
          tsg_part="$tsg_rest"
          tsg_rest=""
          ;;
      esac
      if [ -n "$tsg_part" ]; then
        tsg_seen_shared=1
        check_guard_path_var "APPBOOK_SHARED_TARGET_DIRS" "$tsg_part" "$tsg_repo_root"
      fi
      [ -n "$tsg_rest" ] || break
    done
    if [ "$tsg_seen_shared" -eq 0 ]; then
      refuse_test_sandbox "test variable APPBOOK_SHARED_TARGET_DIRS contains no path inside throwaway root $tsg_repo_root"
    fi
  fi

  TEST_SANDBOX_ROOT="$tsg_repo_root"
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

url_slug() {
  printf '%s\n' "$1" | sed -n 's/\.git$//; s#.*[:/]\([^/:][^/:]*/[^/][^/]*\)$#\1#p'
}

chrome_cache_dir() {
  if [ -n "${APPBOOK_CHROME_CACHE_DIR:-}" ]; then
    printf '%s\n' "$APPBOOK_CHROME_CACHE_DIR"
  else
    printf '%s/appbook/chrome\n' "$(cache_base_dir)"
  fi
}

gate_tmp_base() {
  if [ -n "${APPBOOK_GATE_TMP:-}" ]; then
    printf '%s\n' "$APPBOOK_GATE_TMP"
  else
    printf '%s/gate-tmp\n' "$(cache_base_dir)"
  fi
}

pinned_chrome_version() {
  src_file=""
  if [ -f "$REPO_ROOT/src/thumbs.rs" ]; then
    src_file="$REPO_ROOT/src/thumbs.rs"
  fi
  [ -n "$src_file" ] || return 0
  sed -n 's/.*CHROME_VERSION[^"]*"\([^"]*\)".*/\1/p' "$src_file" | head -n 1
}

collect_ps() {
  # Output: pid<TAB>ppid<TAB>elapsed<TAB>comm<TAB>args
  out="$1"
  raw="$out.raw"
  PS_OK=0
  if ps -Ao pid=,ppid=,etime=,args= > "$raw" 2>/dev/null; then
    awk '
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
    ' "$raw" > "$out" || : > "$out"
    [ -s "$out" ] && PS_OK=1
  else
    : > "$out"
  fi
  return 0
}

collect_proc_cwds() {
  # Output: pid<TAB>ppid<TAB>comm<TAB>cwd
  out="$1"
  ps_file="$2"
  raw="$TMP_WORK/raw_cwds.tsv"
  CWDS_OK=0
  : > "$raw"
  if procfs_available; then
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
  if procfs_available; then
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
  [ -s "$out" ] && CWDS_OK=1
  return 0
}

collect_live_agents() {
  out="$1"
  raw="$out.raw"
  : > "$out"
  AGENTS_OK=0
  if ! command -v agent-fleet >/dev/null 2>&1; then
    AGENTS_OK=1
    return 0
  fi
  if bounded 10 agent-fleet ps > "$raw" 2>/dev/null; then
    AGENTS_OK=1
    awk '
      /^HOSTS/ || /^RESOURCE/ || /^QUOTA/ { exit }
      /^agent:/ {
        name = $1
        state = $2
        if (state == "dead" || state == "gone" || state == "stopped" || state == "retired") next
        sub(/^.*\//, "", name)
        if (name != "") print name
      }
    ' "$raw" | sort -u > "$out" || true
  fi
  return 0
}

collect_merged_prs() {
  out="$1"
  slug="$2"
  : > "$out"
  GH_OK=0
  [ -n "$slug" ] || return 0
  if command -v gh >/dev/null 2>&1; then
    if bounded 30 gh pr list -R "$slug" --state merged --limit 1000 \
      --json headRefName,headRefOid,number \
      -q '.[] | "\(.headRefName)\t\(.headRefOid)\t\(.number)"' 2>/dev/null > "$out"; then
      GH_OK=1
    fi
  fi
  return 0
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
  [ "$FETCH_OK" = "1" ] || return 1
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
  # kind, target, extra, bytes, reason, then optional kind-specific revalidation metadata.
  printf '%s%s%s%s%s%s%s%s%s%s%s%s%s%s%s\n' \
    "$1" "$US" "$2" "$US" "$3" "$US" "$4" "$US" "$5" "$US" \
    "${6:-}" "$US" "${7:-}" "$US" "${8:-}" >> "$PLAN_FILE"
  sz=$(fmt_bytes "$4")
  printf 'STALE %s %s — %s (%s)\n' "$1" "$2" "$5" "$sz"
  PLAN_COUNT=$((PLAN_COUNT + 1))
  PLAN_BYTES=$(add_bytes "$PLAN_BYTES" "$4")
}

procfs_available() {
  [ -z "${APPBOOK_CLEAN_NO_PROCFS:-}" ] && [ -d "/proc/$$" ]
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

collect_cargo_target_envs() {
  # pid<TAB>physical CARGO_TARGET_DIR, collected in one /proc pass.
  out="$1"
  : > "$out"
  ENV_SCAN_OK=0
  procfs_available || return 0
  [ -r "/proc/$$/environ" ] && ENV_SCAN_OK=1
  for env_file in /proc/[0-9]*/environ; do
    [ -r "$env_file" ] || continue
    pid=${env_file#/proc/}
    pid=${pid%/environ}
    case "$pid" in ''|*[!0-9]*|"$$") continue ;; esac
    value=$(tr '\0' '\n' 2>/dev/null < "$env_file" | sed -n 's/^CARGO_TARGET_DIR=//p' | head -n 1)
    [ -n "$value" ] || continue
    value=${value%/}
    [ -n "$value" ] || value=/
    case "$value" in
      /*) env_target="$value" ;;
      *)
        env_cwd=$(awk -F '\t' -v p="$pid" '$1 == p { print $4; exit }' "$CWDS_FILE")
        [ -n "$env_cwd" ] || continue
        env_target="$env_cwd/$value"
        ;;
    esac
    env_target=$(phys_path "$env_target")
    printf '%s\t%s\n' "$pid" "$env_target" >> "$out"
  done
  return 0
}

proc_env_targets_dir() {
  # True when a collected cargo/rustc process environment names this target or a nested parent/child.
  dir_phys="$1"
  [ -f "$ENV_TARGETS_FILE" ] || return 1
  while IFS="$(printf '\t')" read -r env_pid env_target; do
    [ -n "$env_pid" ] || continue
    env_hit=0
    case "$dir_phys" in
      "$env_target"|"$env_target"/*) env_hit=1 ;;
    esac
    case "$env_target" in
      "$dir_phys"/*) env_hit=1 ;;
    esac
    [ "$env_hit" -eq 1 ] || continue
    env_comm=$(awk -F '\t' -v p="$env_pid" '$1 == p { print $4; exit }' "$PS_FILE")
    case "$env_comm" in
      cargo|rustc|cargo-clippy|clippy-driver|rustdoc)
        printf 'pid %s (%s)\n' "$env_pid" "$env_comm"
        return 0
        ;;
    esac
  done < "$ENV_TARGETS_FILE"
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

owned_temp_entry_name() {
  case "$1" in
    appbook-dev-clean.?*) return 0 ;;
    appbook-chrome-*)
      suffix=${1#appbook-chrome-}
      case "$suffix" in
        ''|*[!0-9]*) return 1 ;;
        *) return 0 ;;
      esac
      ;;
  esac
  return 1
}

collect_open_paths() {
  # Every path a process holds open, plus every cwd. Best-effort across procfs and lsof.
  out="$1"
  : > "$out"
  if procfs_available; then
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
    if procfs_available && [ "${CWDS_OK:-0}" != "1" ]; then
      return 1
    fi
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

process_start_token() {
  p="$1"
  if [ -r "/proc/$p/stat" ]; then
    sed 's/^.*) //' "/proc/$p/stat" 2>/dev/null | awk 'NF >= 20 { print $20 }'
  else
    ps -p "$p" -o lstart= 2>/dev/null | awk 'NF { gsub(/[ \t]+/, "_"); print; exit }'
  fi
}

process_has_tty() {
  tty=$(ps -p "$1" -o tty= 2>/dev/null | awk 'NR == 1 { print $1 }')
  [ -n "$tty" ] && [ "$tty" != "?" ] && [ "$tty" != "??" ]
}

process_is_fleet_runtime() {
  comm=$(awk -F '\t' -v p="$1" '$1 == p { print $4; exit }' "$PS_FILE")
  case "$comm" in
    agent-fleet|claude|devin|Devin|agy|codex) return 0 ;;
  esac
  return 1
}

stop_process_gracefully() {
  pid="$1"
  planned_start="$2"
  current_start=$(process_start_token "$pid")
  if [ -z "$planned_start" ] || [ -z "$current_start" ] || [ "$planned_start" != "$current_start" ]; then
    return 2
  fi
  if ! kill -TERM "$pid" 2>/dev/null; then
    if ! pid_alive "$pid"; then
      return 0
    fi
    return 3
  fi
  n=0
  while [ "$n" -lt 30 ]; do
    if ! pid_alive "$pid"; then
      return 0
    fi
    sleep 0.1 2>/dev/null || sleep 1
    n=$((n + 1))
  done
  return 1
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
    {
      ntokens = split($5, token, /[ \t]+/)
      for (i = 1; i <= ntokens; i++) {
        name = token[i]
        while (substr(name, 1, 1) == "\"" || substr(name, 1, 1) == sprintf("%c", 39)) name = substr(name, 2)
        while (length(name) > 0) {
          ch = substr(name, length(name), 1)
          if (ch != "\"" && ch != sprintf("%c", 39)) break
          name = substr(name, 1, length(name) - 1)
        }
        if (index(name, root "/") != 1) continue
        rest = substr(name, length(root) + 2)
        split(rest, part, "/")
        if (part[1] != "" && (rest == part[1] || substr(rest, length(part[1]) + 1, 1) == "/")) {
          printf "%s\t%s\targv\n", $1, part[1]
          break
        }
      }
    }
  ' "$PS_FILE" >> "$out"
  awk '!seen[$0]++' "$out" > "$out.dedup" 2>/dev/null && mv "$out.dedup" "$out" || true
}

prunable_has_gate_copy() {
  # True when a pruned-looking registration's checkout was moved into gate-tmp:
  # a gate entry points at metadata whose own gitdir back-reference names this path.
  ph_wt="$1"
  ph_gate=$(gate_tmp_base)
  [ -d "$ph_gate" ] || return 1
  ph_common=$(git -C "$REPO_ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
  ph_common=$(phys_path "$ph_common")
  [ -n "$ph_common" ] || return 1
  ph_wt_phys=$(phys_path "$ph_wt")
  for ph_gitfile in "$ph_gate"/*/.git; do
    [ -f "$ph_gitfile" ] || continue
    ph_entry=${ph_gitfile%/.git}
    if ! ph_gd=$(gate_gitdir_phys "$ph_entry"); then
      continue
    fi
    case "$ph_gd" in
      "$ph_common"/worktrees/*) ;;
      *) continue ;;
    esac
    [ -f "$ph_gd/gitdir" ] || continue
    ph_registered=$(head -n 1 "$ph_gd/gitdir" 2>/dev/null | tr -d '\r')
    ph_registered=${ph_registered%/.git}
    [ -n "$ph_registered" ] || continue
    if [ "$(phys_path "$ph_registered")" = "$ph_wt_phys" ]; then
      return 0
    fi
  done
  return 1
}

gate_gitdir_phys() {
  # Print the physical gitdir named by a worktree's .git file.
  gg_entry="$1"
  [ -f "$gg_entry/.git" ] || return 1
  gg_gd=$(sed -n 's/^gitdir:[[:space:]]*//p' "$gg_entry/.git" | head -n 1)
  [ -n "$gg_gd" ] || return 1
  case "$gg_gd" in
    /*) gg_abs="$gg_gd" ;;
    *) gg_abs="$gg_entry/$gg_gd" ;;
  esac
  case "$gg_abs" in
    */../*|*/./*|*'/..'|*'/.') return 1 ;;
  esac
  phys_path "$gg_abs"
}

gate_git_check_verdict() {
  # Prints why a gate-tmp git checkout cannot be removed; success means proved ours,
  # clean, and merged. Age and liveness are checked separately before calling this.
  gc_entry="$1"
  gc_common="$2"
  gc_prs="$3"
  if ! gc_gd_phys=$(gate_gitdir_phys "$gc_entry"); then
    printf 'not provably ours\n'
    return 1
  fi
  case "$gc_gd_phys" in
    "$gc_common"/worktrees/*) ;;
    *)
      printf 'not provably ours\n'
      return 1
      ;;
  esac
  if [ ! -d "$gc_gd_phys" ]; then
    printf 'git metadata unreadable\n'
    return 1
  fi
  if ! gc_status=$(git --no-optional-locks -c status.showUntrackedFiles=normal -C "$gc_entry" status --porcelain --ignore-submodules=none 2>/dev/null); then
    printf 'status unreadable\n'
    return 1
  fi
  if printf '%s\n' "$gc_status" | awk 'NF { found=1; exit } END { exit !found }'; then
    printf 'uncommitted work\n'
    return 1
  fi
  gc_head=$(git -C "$gc_entry" rev-parse HEAD 2>/dev/null || true)
  if ! merged_reason "$gc_head" "$gc_prs" >/dev/null 2>&1; then
    printf 'unmerged or unpushed\n'
    return 1
  fi
  return 0
}

revalidation_keep() {
  printf 'KEEP %s %s recheck: %s\n' "$1" "$2" "$3"
}

basic_entry_verdict() {
  # Prints why a path no longer matches its age-based plan; success means unchanged enough.
  be_path="$1"
  be_min_age="$2"
  if [ ! -e "$be_path" ]; then
    printf 'already gone\n'
    return 1
  fi
  if [ -L "$be_path" ]; then
    printf 'now a symlink\n'
    return 1
  fi
  be_newest=$(newest_mtime "$be_path")
  if [ "$be_newest" -le 0 ]; then
    printf 'age unreadable\n'
    return 1
  fi
  be_now=$(date +%s)
  if [ $((be_now - be_newest)) -lt "$be_min_age" ]; then
    printf 'modified since plan\n'
    return 1
  fi
  return 0
}

any_process_hold_reason() {
  # Prints a reason and returns 0 when a path is held, or when that cannot be disproved.
  aph_path=$(phys_path "$1")
  if [ "$PS_OK" != "1" ]; then
    printf 'process table unreadable\n'
    return 0
  fi
  if [ "$CWDS_OK" != "1" ]; then
    printf 'process cwd table unreadable\n'
    return 0
  fi
  if aph_hit=$(proc_in_dir "$aph_path" "$CWDS_FILE") && [ -n "$aph_hit" ]; then
    printf '%s\n' "$aph_hit"
    return 0
  fi
  if aph_hit=$(proc_args_in_dir "$aph_path") && [ -n "$aph_hit" ]; then
    printf '%s\n' "$aph_hit"
    return 0
  fi
  if [ "$OPEN_PATHS_OK" != "1" ]; then
    printf 'open files unreadable\n'
    return 0
  fi
  if path_list_has "$aph_path" "$OPEN_PATHS"; then
    printf 'open file\n'
    return 0
  fi
  return 1
}

cargo_target_hold_reason() {
  # Prints a reason and returns 0 when cargo/rustc may use this target directory.
  cth_path=$(phys_path "$1")
  if [ "$OPEN_PATHS_OK" = "1" ] && path_list_has "$cth_path" "$OPEN_PATHS"; then
    printf 'open file\n'
    return 0
  fi
  if [ "$PS_OK" != "1" ]; then
    printf 'process table unreadable\n'
    return 0
  fi
  if [ "$CWDS_OK" != "1" ]; then
    printf 'process cwd table unreadable\n'
    return 0
  fi
  if [ "$OPEN_PATHS_OK" != "1" ]; then
    printf 'open files unreadable\n'
    return 0
  fi
  if [ "$ENV_SCAN_OK" != "1" ]; then
    printf 'cargo target environments unreadable\n'
    return 0
  fi
  if cth_hit=$(proc_env_targets_dir "$cth_path") && [ -n "$cth_hit" ]; then
    printf '%s\n' "$cth_hit"
    return 0
  fi
  if cth_hit=$(cargo_in_dir "$cth_path" "$CWDS_FILE" "$PS_FILE") && [ -n "$cth_hit" ]; then
    printf '%s\n' "$cth_hit"
    return 0
  fi
  return 1
}

branch_checked_out_now() {
  git -C "$REPO_ROOT" worktree list --porcelain 2>/dev/null | awk -v wanted="$1" '
    /^worktree / { wt = substr($0, 10); br = ""; next }
    /^branch / {
      br = substr($0, 8)
      sub(/^refs\/heads\//, "", br)
      if (br == wanted) { print wt; exit }
    }
  '
}

validate_worktree_still() {
  vw_path="$1"
  vw_planned_head="$2"
  vw_planned_branch="$3"
  [ -d "$vw_path" ] || {
    printf 'already gone\n'
    return 1
  }
  vw_phys=$(phys_path "$vw_path")
  if ! grep -qxF "$vw_phys" "$APPLY_SEEN_WTS" 2>/dev/null && ! grep -qxF "$vw_path" "$APPLY_SEEN_WTS" 2>/dev/null; then
    printf 'no longer a registered worktree\n'
    return 1
  fi
  vw_head=$(git -C "$vw_path" rev-parse HEAD 2>/dev/null || true)
  if [ -z "$vw_head" ]; then
    printf 'git metadata unreadable\n'
    return 1
  fi
  if [ "$vw_head" != "$vw_planned_head" ]; then
    printf 'HEAD changed since plan\n'
    return 1
  fi
  vw_branch=$(git -C "$vw_path" symbolic-ref --short -q HEAD 2>/dev/null || true)
  if [ "$vw_branch" != "$vw_planned_branch" ]; then
    printf 'branch changed since plan\n'
    return 1
  fi
  vw_gd=$(git -C "$vw_path" rev-parse --path-format=absolute --git-dir 2>/dev/null || true)
  vw_common=$(git -C "$vw_path" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
  if [ -n "$vw_gd" ] && [ "$vw_gd" = "$vw_common" ]; then
    printf 'now the main checkout\n'
    return 1
  fi
  if awk -v w="$vw_path" 'BEGIN { FS = "\037" } $1 == w && $5 == 1 { found=1; exit } END { exit !found }' "$WTS_FILE"; then
    printf 'worktree locked since plan\n'
    return 1
  fi
  if [ "$AGENTS_OK" != "1" ]; then
    printf 'live agents unknown\n'
    return 1
  fi
  if [ "$PS_OK" != "1" ]; then
    printf 'process table unreadable\n'
    return 1
  fi
  if [ "$CWDS_OK" != "1" ]; then
    printf 'process cwd table unreadable\n'
    return 1
  fi
  vw_name=$(basename "$vw_path")
  if vw_agent=$(live_agent_for "$vw_name" "$vw_branch" "$AGENTS_FILE"); then
    printf 'live agent %s\n' "$vw_agent"
    return 1
  fi
  if ! vw_status=$(git --no-optional-locks -c status.showUntrackedFiles=normal -C "$vw_path" status --porcelain --ignore-submodules=none 2>/dev/null); then
    printf 'status unreadable\n'
    return 1
  fi
  if printf '%s\n' "$vw_status" | awk 'NF { found=1; exit } END { exit !found }'; then
    printf 'uncommitted work since plan\n'
    return 1
  fi
  if [ "$OPEN_PATHS_OK" != "1" ]; then
    printf 'open files unreadable\n'
    return 1
  fi
  if vw_hit=$(any_process_hold_reason "$vw_phys"); then
    printf 'active process %s\n' "$vw_hit"
    return 1
  fi
  if ! merged_reason "$vw_head" "$PRS_FILE" >/dev/null 2>&1; then
    printf 'no longer merged\n'
    return 1
  fi
  return 0
}

validate_branch_still() {
  vb_name="$1"
  vb_planned_tip="$2"
  if ! vb_tip=$(git -C "$REPO_ROOT" rev-parse --verify "refs/heads/$vb_name" 2>/dev/null); then
    printf 'already gone\n'
    return 1
  fi
  if [ "$vb_tip" != "$vb_planned_tip" ]; then
    printf 'tip changed since plan\n'
    return 1
  fi
  if vb_wt=$(branch_checked_out_now "$vb_name") && [ -n "$vb_wt" ]; then
    printf 'checked out in %s\n' "$vb_wt"
    return 1
  fi
  if ! merged_reason "$vb_tip" "$PRS_FILE" >/dev/null 2>&1; then
    printf 'no longer merged\n'
    return 1
  fi
  return 0
}

validate_husk_still() {
  vh_path="$1"
  [ -d "$vh_path" ] || {
    printf 'already gone\n'
    return 1
  }
  if [ -n "$(find "$vh_path" \( -type f -o -type l \) 2>/dev/null | head -n 1)" ]; then
    printf 'no longer empty\n'
    return 1
  fi
  if [ "$AGENTS_OK" != "1" ]; then
    printf 'live agents unknown\n'
    return 1
  fi
  if [ "$PS_OK" != "1" ] || [ "$CWDS_OK" != "1" ]; then
    printf 'process table unreadable\n'
    return 1
  fi
  vh_name=$(basename "$vh_path")
  if vh_agent=$(live_agent_for "$vh_name" "" "$AGENTS_FILE"); then
    printf 'live agent %s\n' "$vh_agent"
    return 1
  fi
  if [ "$OPEN_PATHS_OK" != "1" ]; then
    printf 'open files unreadable\n'
    return 1
  fi
  if vh_hit=$(any_process_hold_reason "$(phys_path "$vh_path")"); then
    printf 'active process %s\n' "$vh_hit"
    return 1
  fi
  return 0
}

validate_process_still() {
  vp_pid="$1"
  vp_tree="$2"
  vp_start="$3"
  case "$vp_pid" in
    ''|*[!0-9]*)
      printf 'invalid pid\n'
      return 1
      ;;
  esac
  [ ! -e "$vp_tree" ] || {
    printf 'worktree path exists again\n'
    return 1
  }
  vp_root=${vp_tree%/*}
  vp_tree_name=$(basename "$vp_tree")
  vp_ties="$APPLY_STATE/ghost-ties.tsv"
  collect_ghost_candidates "$vp_root" "$vp_ties"
  if ! awk -F '\t' -v p="$vp_pid" -v n="$vp_tree_name" '$1 == p && $2 == n { found=1; exit } END { exit !found }' "$vp_ties"; then
    printf 'no longer tied to removed worktree\n'
    return 1
  fi
  if ! pid_alive "$vp_pid"; then
    printf 'already gone\n'
    return 1
  fi
  vp_uid=$(ps -p "$vp_pid" -o uid= 2>/dev/null | awk 'NR == 1 { print $1 }')
  if [ -z "$vp_uid" ]; then
    printf 'owner unreadable\n'
    return 1
  fi
  if [ "$vp_uid" != "$(id -u)" ]; then
    printf 'owned by another user\n'
    return 1
  fi
  if [ "$AGENTS_OK" != "1" ]; then
    printf 'live agents unknown\n'
    return 1
  fi
  if [ "$PS_OK" != "1" ]; then
    printf 'process table unreadable\n'
    return 1
  fi
  vp_name=$(basename "$vp_tree")
  if vp_agent=$(live_agent_for "$vp_name" "" "$AGENTS_FILE"); then
    printf 'live agent %s\n' "$vp_agent"
    return 1
  fi
  if pid_in_own_lineage "$vp_pid"; then
    printf 'part of this clean command\n'
    return 1
  fi
  if process_is_fleet_runtime "$vp_pid"; then
    printf 'fleet or agent runtime\n'
    return 1
  fi
  if process_has_tty "$vp_pid"; then
    printf 'has a controlling terminal\n'
    return 1
  fi
  vp_current_start=$(process_start_token "$vp_pid")
  if [ -z "$vp_current_start" ]; then
    printf 'start time unreadable\n'
    return 1
  fi
  if [ "$vp_current_start" != "$vp_start" ]; then
    printf 'pid reused since plan\n'
    return 1
  fi
  return 0
}

validate_target_still() {
  vt_path="$1"
  vt_wt="$2"
  vt_branch="$3"
  vt_name="$4"
  [ -d "$vt_path" ] || {
    printf 'already gone\n'
    return 1
  }
  if [ "$AGENTS_OK" != "1" ]; then
    printf 'live agents unknown\n'
    return 1
  fi
  if vt_agent=$(live_agent_for "$vt_name" "$vt_branch" "$AGENTS_FILE"); then
    printf 'live agent %s\n' "$vt_agent"
    return 1
  fi
  vt_phys=$(phys_path "$vt_path")
  if [ "$OPEN_PATHS_OK" = "1" ] && path_list_has "$vt_phys" "$OPEN_PATHS"; then
    printf 'open file\n'
    return 1
  fi
  if [ "$PS_OK" != "1" ]; then
    printf 'process table unreadable\n'
    return 1
  fi
  if [ "$CWDS_OK" != "1" ]; then
    printf 'process cwd table unreadable\n'
    return 1
  fi
  if [ "$OPEN_PATHS_OK" != "1" ]; then
    printf 'open files unreadable\n'
    return 1
  fi
  if [ "$ENV_SCAN_OK" != "1" ]; then
    printf 'cargo target environments unreadable\n'
    return 1
  fi
  if vt_hit=$(proc_env_targets_dir "$vt_phys") && [ -n "$vt_hit" ]; then
    printf '%s\n' "$vt_hit"
    return 1
  fi
  if vt_hit=$(cargo_in_dir "$(phys_path "$vt_wt")" "$CWDS_FILE" "$PS_FILE") && [ -n "$vt_hit" ]; then
    printf '%s\n' "$vt_hit"
    return 1
  fi
  return 0
}

validate_chrome_still() {
  vc_path="$1"
  vc_pinned="$2"
  [ -e "$vc_path" ] || {
    printf 'already gone\n'
    return 1
  }
  [ ! -L "$vc_path" ] || {
    printf 'now a symlink\n'
    return 1
  }
  if [ "$(pinned_chrome_version)" != "$vc_pinned" ]; then
    printf 'pinned Chrome version changed\n'
    return 1
  fi
  if vc_hold=$(any_process_hold_reason "$vc_path"); then
    printf '%s\n' "$vc_hold"
    return 1
  fi
  return 0
}

validate_shared_target_still() {
  vs_path="$1"
  vs_min_age="$2"
  if vs_reason=$(basic_entry_verdict "$vs_path" "$vs_min_age"); then
    :
  else
    printf '%s\n' "$vs_reason"
    return 1
  fi
  if ! is_cargo_target_dir "$vs_path"; then
    printf 'no longer a cargo target directory\n'
    return 1
  fi
  if vs_hold=$(cargo_target_hold_reason "$vs_path"); then
    printf '%s\n' "$vs_hold"
    return 1
  fi
  return 0
}

validate_cache_item_still() {
  vi_path="$1"
  vi_min_age="$2"
  if vi_reason=$(basic_entry_verdict "$vi_path" "$vi_min_age"); then
    :
  else
    printf '%s\n' "$vi_reason"
    return 1
  fi
  if vi_hold=$(any_process_hold_reason "$vi_path"); then
    printf '%s\n' "$vi_hold"
    return 1
  fi
  if [ ! -e "$vi_path/.git" ]; then
    printf 'git metadata disappeared\n'
    return 1
  fi
  if ! vi_verdict=$(cache_git_entry_verdict "$vi_path"); then
    printf '%s\n' "$vi_verdict"
    return 1
  fi
  return 0
}

validate_temp_victim_still() {
  vv_path="$1"
  vv_min_age="$2"
  vv_name=$(basename "$vv_path")
  if ! owned_temp_entry_name "$vv_name"; then
    printf 'unexpected name\n'
    return 1
  fi
  if vv_reason=$(basic_entry_verdict "$vv_path" "$vv_min_age"); then
    :
  else
    printf '%s\n' "$vv_reason"
    return 1
  fi
  if vv_hold=$(any_process_hold_reason "$vv_path"); then
    printf '%s\n' "$vv_hold"
    return 1
  fi
  return 0
}

validate_gate_victim_still() {
  vg_path="$1"
  vg_min_age="$2"
  vg_common="$3"
  vg_phys=$(phys_path "$vg_path")
  if grep -qxF "$vg_phys" "$APPLY_SEEN_WTS" 2>/dev/null || grep -qxF "$vg_path" "$APPLY_SEEN_WTS" 2>/dev/null; then
    printf 'registered as a worktree since plan\n'
    return 1
  fi
  if vg_reason=$(basic_entry_verdict "$vg_path" "$vg_min_age"); then
    :
  else
    printf '%s\n' "$vg_reason"
    return 1
  fi
  if vg_hold=$(any_process_hold_reason "$vg_path"); then
    printf 'gate-tmp entry held by process (%s)\n' "$vg_hold"
    return 1
  fi
  if ! vg_gd=$(gate_gitdir_phys "$vg_path"); then
    printf 'not provably ours\n'
    return 1
  fi
  case "$vg_gd" in
    "$vg_common"/worktrees/*) ;;
    *)
      printf 'not provably ours\n'
      return 1
      ;;
  esac
  if [ ! -d "$vg_gd" ]; then
    printf 'git metadata unreadable\n'
    return 1
  fi
  vg_newest=$(newest_mtime "$vg_path")
  for vg_meta in "$vg_gd/index" "$vg_gd/logs/HEAD"; do
    vg_meta_newest=$(newest_mtime "$vg_meta")
    if [ "$vg_meta_newest" -gt "$vg_newest" ]; then
      vg_newest="$vg_meta_newest"
    fi
  done
  vg_now=$(date +%s)
  if [ $((vg_now - vg_newest)) -lt "$vg_min_age" ]; then
    printf 'git metadata changed since plan\n'
    return 1
  fi
  if ! vg_verdict=$(gate_git_check_verdict "$vg_path" "$vg_common" "$PRS_FILE"); then
    printf '%s\n' "$vg_verdict"
    return 1
  fi
  return 0
}

validate_lock_still() {
  vl_path="$1"
  vl_planned_pid="$2"
  [ -e "$vl_path" ] || {
    printf 'already gone\n'
    return 1
  }
  vl_pid_src=""
  if [ -f "$vl_path/owner" ]; then
    vl_pid_src="$vl_path/owner"
  elif [ -f "$vl_path/pid" ]; then
    vl_pid_src="$vl_path/pid"
  elif [ -f "$vl_path" ]; then
    vl_pid_src="$vl_path"
  else
    printf 'no holder pid\n'
    return 1
  fi
  vl_pid=$(head -n 1 "$vl_pid_src" 2>/dev/null | tr -d ' \t\r\n')
  case "$vl_pid" in
    ''|*[!0-9]*|0*)
      printf 'unreadable holder pid\n'
      return 1
      ;;
  esac
  if [ "$vl_pid" != "$vl_planned_pid" ]; then
    printf 'holder pid changed\n'
    return 1
  fi
  if [ "$PS_OK" != "1" ]; then
    printf 'process table unreadable\n'
    return 1
  fi
  if pid_alive "$vl_pid"; then
    printf 'holder pid %s is alive\n' "$vl_pid"
    return 1
  fi
  return 0
}

refresh_apply_state() {
  APPLY_STATE="$TMP_WORK/apply-state"
  mkdir -p "$APPLY_STATE"
  PS_FILE="$APPLY_STATE/ps.tsv"
  CWDS_FILE="$APPLY_STATE/cwds.tsv"
  AGENTS_FILE="$APPLY_STATE/agents.txt"
  PRS_FILE="$APPLY_STATE/prs.tsv"
  WTS_FILE="$APPLY_STATE/worktrees.tsv"
  OPEN_PATHS="$APPLY_STATE/open_paths.txt"
  APPLY_SEEN_WTS="$APPLY_STATE/seen_wts.txt"
  APPLY_REMOTE_REFS="$APPLY_STATE/remote_refs.txt"
  : > "$APPLY_SEEN_WTS"
  : > "$APPLY_REMOTE_REFS"
  if [ -n "$origin_url" ]; then
    FETCH_OK=0
    if bounded 30 git -C "$REPO_ROOT" fetch -q --no-prune origin 2>/dev/null; then
      FETCH_OK=1
    fi
  fi
  if [ "$FETCH_OK" = "1" ] \
    && apply_prune_probe=$(git -C "$REPO_ROOT" remote prune origin --dry-run 2>/dev/null); then
    printf '%s\n' "$apply_prune_probe" | awk '/\[would prune\]/ { print $NF }' > "$APPLY_REMOTE_REFS"
  fi
  if git -C "$REPO_ROOT" rev-parse --verify origin/main >/dev/null 2>&1; then
    HAS_ORIGIN_MAIN=1
  else
    HAS_ORIGIN_MAIN=0
  fi
  collect_ps "$PS_FILE"
  collect_proc_cwds "$CWDS_FILE" "$PS_FILE"
  collect_live_agents "$AGENTS_FILE"
  collect_merged_prs "$PRS_FILE" "$slug"
  collect_worktrees "$WTS_FILE"
  awk 'BEGIN { FS = sprintf("%c", 31) } NF { print $1 }' "$WTS_FILE" |
    while IFS= read -r awt; do
      [ -n "$awt" ] && phys_path "$awt" >> "$APPLY_SEEN_WTS"
    done
  OPEN_PATHS_OK=0
  if collect_open_paths "$OPEN_PATHS"; then
    OPEN_PATHS_OK=1
  fi
  ENV_TARGETS_FILE="$APPLY_STATE/cargo_target_envs.tsv"
  collect_cargo_target_envs "$ENV_TARGETS_FILE"
}

cache_git_entry_verdict() {
  # Prints the keep reason for a cache git checkout; returns 0 only when it is a clean,
  # fully pushed clone or worktree of this repository.
  entry="$1"
  if ! git -C "$entry" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    printf 'git metadata unreadable\n'
    return 1
  fi
  entry_origin=$(git -C "$entry" remote get-url origin 2>/dev/null || true)
  if [ -z "$entry_origin" ] || [ "$(url_slug "$entry_origin")" != "$slug" ]; then
    printf 'not provably ours\n'
    return 1
  fi
  if ! status_out=$(git --no-optional-locks -c status.showUntrackedFiles=normal -C "$entry" status --porcelain --ignore-submodules=none 2>/dev/null); then
    printf 'status unreadable\n'
    return 1
  fi
  if printf '%s\n' "$status_out" | awk 'NF { found=1; exit } END { exit !found }'; then
    printf 'uncommitted work\n'
    return 1
  fi
  if ! stash_out=$(git -C "$entry" stash list 2>/dev/null); then
    printf 'stash unreadable\n'
    return 1
  fi
  if [ -n "$stash_out" ]; then
    printf 'stashed work\n'
    return 1
  fi
  if ! unpushed_count=$(git -C "$entry" rev-list --count --all --not --remotes 2>/dev/null); then
    printf 'unpushed state unreadable\n'
    return 1
  fi
  case "$unpushed_count" in
    ''|*[!0-9]*)
      printf 'unpushed state unreadable\n'
      return 1
      ;;
  esac
  if [ "$unpushed_count" -gt 0 ]; then
    printf 'unpushed work\n'
    return 1
  fi
  return 0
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
  check_test_sandbox_guard
  tmp_work_base=${TMPDIR:-/tmp}
  [ "$tmp_work_base" = "/" ] || tmp_work_base=${tmp_work_base%/}
  TMP_WORK=$(mktemp -d "${tmp_work_base}/appbook-dev-clean.XXXXXX")
  TMP_WORK_PHYS=$(phys_path "$TMP_WORK")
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
  PRUNE_WTS="$TMP_WORK/prunable_worktrees.txt"
  PLAN_FILE="$TMP_WORK/plan.tsv"
  ENV_TARGETS_FILE="$TMP_WORK/cargo_target_envs.tsv"
  : > "$PRUNE_WTS"
  : > "$SEEN_WTS"
  : > "$STALE_WTS"
  : > "$KEPT_WT_BRANCHES"
  : > "$STALE_WT_BRANCHES"
  : > "$PLAN_FILE"

  PLAN_COUNT=0
  PLAN_BYTES=0

  # Fetch origin quietly if configured so origin/main is fresh (ignore offline errors).
  origin_url=$(git -C "$REPO_ROOT" remote get-url origin 2>/dev/null || true)
  FETCH_OK=0
  if [ -n "$origin_url" ]; then
    if bounded 30 git -C "$REPO_ROOT" fetch -q --no-prune origin 2>/dev/null; then
      FETCH_OK=1
    fi
  fi
  if git -C "$REPO_ROOT" rev-parse --verify origin/main >/dev/null 2>&1; then
    HAS_ORIGIN_MAIN=1
  else
    HAS_ORIGIN_MAIN=0
  fi

  slug=$(url_slug "$origin_url")

  collect_ps "$PS_FILE"
  collect_proc_cwds "$CWDS_FILE" "$PS_FILE"
  collect_live_agents "$AGENTS_FILE"
  collect_merged_prs "$PRS_FILE" "$slug"
  if [ -n "$slug" ] && [ "$GH_OK" != "1" ]; then
    printf 'KEEP merged-pull-request lookup unknown\n'
  fi
  collect_worktrees "$WTS_FILE"
  OPEN_PATHS="$TMP_WORK/open_paths.txt"
  OPEN_PATHS_OK=0
  if collect_open_paths "$OPEN_PATHS"; then
    OPEN_PATHS_OK=1
  fi
  collect_cargo_target_envs "$ENV_TARGETS_FILE"

  # ── 1. Worktrees of this repo ──────────────────────────────────────────────────────────────
  while IFS="$US" read -r wt head branch is_main locked prunable; do
    [ -n "$wt" ] || continue
    wt_phys=$(phys_path "$wt")
    printf '%s\n' "$wt_phys" >> "$SEEN_WTS"

    if [ "$prunable" = "1" ] || [ ! -d "$wt" ]; then
      printf '%s\n' "$wt" >> "$PRUNE_WTS"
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
    if [ "$AGENTS_OK" != "1" ]; then
      printf 'KEEP %s live agents unknown\n' "$wt"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi
    if [ "$PS_OK" != "1" ]; then
      printf 'KEEP %s process table unreadable\n' "$wt"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi
    if agent=$(live_agent_for "$wt_name" "$branch" "$AGENTS_FILE"); then
      printf 'KEEP %s live agent %s\n' "$wt" "$agent"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi

    if status_out=$(git --no-optional-locks -c status.showUntrackedFiles=normal -C "$wt" status --porcelain --ignore-submodules=none 2>/dev/null); then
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

    if [ "$CWDS_OK" != "1" ]; then
      printf 'KEEP %s process cwd table unreadable\n' "$wt"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi
    if [ "$OPEN_PATHS_OK" != "1" ]; then
      printf 'KEEP %s open files unreadable\n' "$wt"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi
    if proc_hit=$(any_process_hold_reason "$wt_phys"); then
      printf 'KEEP %s active process %s\n' "$wt" "$proc_hit"
      [ -n "$branch" ] && printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
      continue
    fi

    if reason=$(merged_reason "$head" "$PRS_FILE"); then
      bytes=$(dir_bytes "$wt")
      add_plan "worktree" "$wt" "$wt_phys" "$bytes" "$reason" "$head" "$branch" "$wt_name"
      printf '%s\n' "$wt_phys" >> "$STALE_WTS"
      if [ -n "$branch" ] && [ "$branch" != "main" ] && [ "$branch" != "master" ]; then
        printf '%s%s%s\n' "$branch" "$US" "$wt_phys" >> "$STALE_WT_BRANCHES"
      fi
    else
      if [ "$HAS_ORIGIN_MAIN" != "1" ]; then
        printf 'KEEP %s origin/main not found\n' "$wt"
      elif [ "$FETCH_OK" != "1" ]; then
        printf 'KEEP %s merge status unknown\n' "$wt"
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
      if [ "$AGENTS_OK" != "1" ]; then
        printf 'KEEP %s live agents unknown\n' "$d"
        continue
      fi
      if [ "$PS_OK" != "1" ]; then
        printf 'KEEP %s process table unreadable\n' "$d"
        continue
      fi
      if agent=$(live_agent_for "$d_name" "" "$AGENTS_FILE"); then
        printf 'KEEP %s live agent %s\n' "$d" "$agent"
        continue
      fi
      if [ "$CWDS_OK" != "1" ]; then
        printf 'KEEP %s process cwd table unreadable\n' "$d"
        continue
      fi
      if [ "$OPEN_PATHS_OK" != "1" ]; then
        printf 'KEEP %s open files unreadable\n' "$d"
        continue
      fi
      if proc_hit=$(any_process_hold_reason "$d_phys"); then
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
        add_plan "branch" "$br" "$wt_tied" "0" "$reason; worktree removed" "$tip"
      else
        add_plan "branch" "$br" "" "0" "$reason" "$tip"
      fi
    else
      if [ "$HAS_ORIGIN_MAIN" = "1" ]; then
        if [ "$FETCH_OK" != "1" ]; then
          printf 'KEEP branch %s merge status unknown\n' "$br"
        else
          printf 'KEEP branch %s unmerged\n' "$br"
        fi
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
    if [ "$AGENTS_OK" != "1" ]; then
      printf 'KEEP %s/target live agents unknown\n' "$wt"
      continue
    fi
    if [ "$PS_OK" != "1" ]; then
      printf 'KEEP %s/target process table unreadable\n' "$wt"
      continue
    fi
    if agent=$(live_agent_for "$wt_name" "$branch" "$AGENTS_FILE"); then
      printf 'KEEP %s/target live agent %s\n' "$wt" "$agent"
      continue
    fi
    if [ "$CWDS_OK" != "1" ]; then
      printf 'KEEP %s/target process cwd table unreadable\n' "$wt"
      continue
    fi
    if [ "$ENV_SCAN_OK" != "1" ]; then
      printf 'KEEP %s/target cargo target environments unreadable\n' "$wt"
      continue
    fi
    if [ "$OPEN_PATHS_OK" = "1" ] && path_list_has "$(phys_path "$wt/target")" "$OPEN_PATHS"; then
      printf 'KEEP %s/target running cargo/rustc open file\n' "$wt"
      continue
    elif [ "$OPEN_PATHS_OK" != "1" ]; then
      printf 'KEEP %s/target open files unreadable\n' "$wt"
      continue
    fi
    if build_hit=$(proc_env_targets_dir "$(phys_path "$wt/target")") && [ -n "$build_hit" ]; then
      printf 'KEEP %s/target running cargo/rustc %s\n' "$wt" "$build_hit"
      continue
    fi
    if build_hit=$(cargo_in_dir "$wt_phys" "$CWDS_FILE" "$PS_FILE") && [ -n "$build_hit" ]; then
      printf 'KEEP %s/target running cargo/rustc %s\n' "$wt" "$build_hit"
      continue
    fi
    bytes=$(dir_bytes "$wt/target")
    if [ "$is_main" = "1" ]; then
      add_plan "target" "$wt/target" "" "$bytes" "rebuildable cargo target/ (main checkout)" "$wt" "$branch" "$wt_name"
    else
      add_plan "target" "$wt/target" "" "$bytes" "rebuildable cargo target/" "$wt" "$branch" "$wt_name"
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
        if chrome_hold=$(any_process_hold_reason "$entry"); then
          printf 'KEEP %s Chrome process running or unreadable (%s)\n' "$entry" "$chrome_hold"
          continue
        fi
        bytes=$(dir_bytes "$entry")
        add_plan "chrome" "$entry" "" "$bytes" "old Chrome for Testing build (pinned $pinned_ver)" "$pinned_ver"
      done
    fi
  fi

  # ── 5. Processes left behind by a removed worktree ────────────────────────────────────────
  GHOST_MIN_AGE=${APPBOOK_GHOST_MIN_AGE:-600}
  case "$GHOST_MIN_AGE" in ''|*[!0-9]*) GHOST_MIN_AGE=600 ;; esac
  if [ -n "$herdr_dir" ]; then
    if [ "$AGENTS_OK" != "1" ] || [ "$PS_OK" != "1" ]; then
      printf 'KEEP ghost-processes process or agent table unreadable\n'
      herdr_dir=""
    fi
  fi
  if [ -n "$herdr_dir" ]; then
    ghost_root=$(phys_path "$herdr_dir")
    GHOST_CANDIDATES="$TMP_WORK/ghost_candidates.tsv"
    PLANNED_GHOSTS="$TMP_WORK/planned_ghosts.txt"
    GHOST_STARTS="$TMP_WORK/ghost_starts.tsv"
    : > "$PLANNED_GHOSTS"
    : > "$GHOST_STARTS"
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
      if process_is_fleet_runtime "$pid"; then
        printf 'KEEP process %s fleet or agent runtime\n' "$pid"
        continue
      fi
      if process_has_tty "$pid"; then
        printf 'KEEP process %s has a controlling terminal\n' "$pid"
        continue
      fi
      elapsed=$(awk -F '\t' -v p="$pid" '$1 == p { print $3; exit }' "$PS_FILE")
      age=$(elapsed_seconds "$elapsed")
      case "$age" in ''|*[!0-9]*) age=0 ;; esac
      if [ "$age" -lt "$GHOST_MIN_AGE" ]; then
        printf 'KEEP process %s too recent to retire safely\n' "$pid"
        continue
      fi
      start_token=$(process_start_token "$pid")
      if [ -z "$start_token" ]; then
        printf 'KEEP process %s start time unreadable\n' "$pid"
        continue
      fi
      ghost_comm=$(awk -F '\t' -v p="$pid" '$1 == p { print $4; exit }' "$PS_FILE")
      printf '%s\n' "$pid" >> "$PLANNED_GHOSTS"
      printf '%s\t%s\n' "$pid" "$start_token" >> "$GHOST_STARTS"
      add_plan "process" "$pid" "$ghost_tree" "0" "${ghost_comm:-unknown} $ghost_source belongs to removed worktree $ghost_tree" "$start_token"
    done < "$GHOST_CANDIDATES"
  fi

  # ── 6. Old appbook temporary entries nothing holds ────────────────────────────────────────
  TMP_MIN_AGE=${APPBOOK_TMP_MIN_AGE:-86400}
  case "$TMP_MIN_AGE" in ''|*[!0-9]*) TMP_MIN_AGE=86400 ;; esac
  TMP_ROOTS_FILE="$TMP_WORK/tmp_roots.txt"
  : > "$TMP_ROOTS_FILE"
  if [ -n "${APPBOOK_TMP_ROOT:-}" ]; then
    tmp_root=${APPBOOK_TMP_ROOT%/}
    [ -n "$tmp_root" ] || tmp_root="/"
    printf '%s\n' "$tmp_root" >> "$TMP_ROOTS_FILE"
  elif [ -z "$TEST_SANDBOX_ROOT" ]; then
    printf '/tmp\n' >> "$TMP_ROOTS_FILE"
    if [ -n "${TMPDIR:-}" ]; then
      env_tmp=${TMPDIR%/}
      [ -n "$env_tmp" ] || env_tmp="/"
      if [ -d "$env_tmp" ] && [ "$(phys_path "$env_tmp")" != "$(phys_path /tmp)" ]; then
        printf '%s\n' "$env_tmp" >> "$TMP_ROOTS_FILE"
      fi
    fi
  fi
  tmp_root_idx=0
  while IFS= read -r tmp_root; do
    [ -n "$tmp_root" ] && [ -d "$tmp_root" ] || continue
    tmp_root_idx=$((tmp_root_idx + 1))
    TMP_CANDIDATES="$TMP_WORK/tmp_candidates_${tmp_root_idx}.txt"
    TMP_SWEEP="$TMP_WORK/tmp_sweep_${tmp_root_idx}.txt"
    : > "$TMP_CANDIDATES"
    : > "$TMP_SWEEP"
    now=$(date +%s)
    young_count=0
    young_bytes=0
    for entry in "$tmp_root"/appbook-chrome-* "$tmp_root"/appbook-dev-clean.*; do
      [ -e "$entry" ] || continue
      [ "$(phys_path "$entry")" != "$TMP_WORK_PHYS" ] || continue
      owned_temp_entry_name "$(basename "$entry")" || continue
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
      else
        young_count=$((young_count + 1))
        young_bytes=$(add_bytes "$young_bytes" "$(dir_bytes "$entry")")
      fi
    done
    if [ "$young_count" -gt 0 ]; then
      if [ "$young_count" -eq 1 ]; then
        young_word="entry"
      else
        young_word="entries"
      fi
      printf 'KEEP %s %s young appbook temp %s younger than %ss (%s)\n' \
        "$tmp_root" "$young_count" "$young_word" "$TMP_MIN_AGE" "$(fmt_bytes "$young_bytes")"
    fi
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
          if held_by=$(any_process_hold_reason "$entry"); then
            printf 'KEEP %s held by process (%s)\n' "$entry" "$held_by"
            continue
          fi
          printf '%s\n' "$entry" >> "$TMP_SWEEP"
          tmp_count=$((tmp_count + 1))
          tmp_bytes=$(add_bytes "$tmp_bytes" "$(dir_bytes "$entry")")
        done < "$TMP_CANDIDATES"
        if [ "$tmp_count" -gt 0 ]; then
          if [ "$tmp_count" -eq 1 ]; then
            tmp_reason="1 appbook temp entry untouched for ${TMP_MIN_AGE}s; no process holds it"
          else
            tmp_reason="$tmp_count appbook temp entries untouched for ${TMP_MIN_AGE}s; no process holds them"
          fi
          add_plan "temp-group" "$tmp_root" "$TMP_SWEEP" "$tmp_bytes" "$tmp_reason" "$TMP_MIN_AGE"
        fi
      fi
    fi
  done < "$TMP_ROOTS_FILE"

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
      if held_by=$(cargo_target_hold_reason "$target_dir"); then
        printf 'KEEP %s shared cargo target held by process (%s)\n' "$target_dir" "$held_by"
        continue
      fi
      bytes=$(dir_bytes "$target_dir")
      add_plan "shared-target" "$target_dir" "" "$bytes" "shared cargo target untouched for ${TARGET_MIN_AGE}s and rebuildable" "$TARGET_MIN_AGE"
    done < "$SHARED_DIRS"
  fi

  # ── 8. Hand-made appbook cache entries ────────────────────────────────────────────────────
  CACHE_ITEM_MIN_AGE=${APPBOOK_CACHE_ITEM_MIN_AGE:-7200}
  case "$CACHE_ITEM_MIN_AGE" in ''|*[!0-9]*) CACHE_ITEM_MIN_AGE=7200 ;; esac
  cache_base=$(cache_base_dir)
  if [ -d "$cache_base" ]; then
    now=$(date +%s)
    for entry in "$cache_base"/appbook-*; do
      [ -e "$entry" ] || [ -L "$entry" ] || continue
      if [ -L "$entry" ]; then
        printf 'KEEP %s symlink cache entry\n' "$entry"
        continue
      fi
      if [ ! -e "$entry/.git" ]; then
        printf 'KEEP %s not provably ours\n' "$entry"
        continue
      fi
      newest=$(newest_mtime "$entry")
      if [ "$newest" -le 0 ]; then
        printf 'KEEP %s age unreadable\n' "$entry"
        continue
      fi
      if [ $((now - newest)) -lt "$CACHE_ITEM_MIN_AGE" ]; then
        continue
      fi
      entry_phys=$(phys_path "$entry")
      entry_is_shared_target=0
      while IFS= read -r shared_base; do
        [ -n "$shared_base" ] || continue
        shared_base_phys=$(phys_path "$shared_base")
        case "$entry_phys" in
          "$shared_base_phys"|"$shared_base_phys"/*) entry_is_shared_target=1; break ;;
        esac
      done < "$SHARED_BASES"
      [ "$entry_is_shared_target" -eq 0 ] || continue
      if held_by=$(any_process_hold_reason "$entry"); then
        printf 'KEEP %s cache entry held by process (%s)\n' "$entry" "$held_by"
        continue
      fi
      if verdict=$(cache_git_entry_verdict "$entry"); then
        bytes=$(dir_bytes "$entry")
        add_plan "cache-item" "$entry" "" "$bytes" "clean and fully pushed appbook cache checkout untouched for ${CACHE_ITEM_MIN_AGE}s" "$CACHE_ITEM_MIN_AGE"
      else
        printf 'KEEP %s %s\n' "$entry" "$verdict"
      fi
    done
  fi

  # ── 9. Stale merge-gate temporary entries ─────────────────────────────────────────────────
  gate_base=$(gate_tmp_base)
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
        if held_by=$(any_process_hold_reason "$entry"); then
          printf 'KEEP %s gate-tmp entry held by process (%s)\n' "$entry" "$held_by"
          continue
        fi

        if ! gd_phys=$(gate_gitdir_phys "$entry"); then
          printf 'KEEP %s not provably ours\n' "$entry"
          continue
        fi
        case "$gd_phys" in
          "$git_common"/worktrees/*) ;;
          *)
            printf 'KEEP %s not provably ours\n' "$entry"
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
        if gate_verdict=$(gate_git_check_verdict "$entry" "$git_common" "$PRS_FILE"); then
          printf '%s\n' "$entry" >> "$GATE_SWEEP"
        else
          printf 'KEEP %s %s\n' "$entry" "$gate_verdict"
          continue
        fi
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
        add_plan "gate-tmp-group" "$gate_base" "$GATE_SWEEP" "$gate_bytes" "$gate_reason" "$GATE_MIN_AGE" "$git_common"
      fi
    fi
  fi

  # Prune missing-worktree registrations only after any gate-tmp copies had their chance.
  while IFS= read -r prune_wt; do
    [ -n "$prune_wt" ] || continue
    add_plan "worktree-prune" "$prune_wt" "" "0" "worktree directory missing"
  done < "$PRUNE_WTS"

  # ── 10. Remote-tracking refs whose upstream branch is gone ─────────────────────────────────
  if [ -n "$origin_url" ]; then
    origin_name="origin"
    if [ "$FETCH_OK" != "1" ]; then
      printf 'KEEP remote-tracking refs fetch failed\n'
    elif prune_probe=$(git -C "$REPO_ROOT" remote prune "$origin_name" --dry-run 2>/dev/null); then
      REMOTE_REFS_FILE="$TMP_WORK/remote_refs.txt"
      printf '%s\n' "$prune_probe" | awk '/\[would prune\]/ { print $NF }' > "$REMOTE_REFS_FILE"
      while IFS= read -r ref; do
        [ -n "$ref" ] || continue
        case "$ref" in
          "$origin_name"/*) ;;
          *) continue ;;
        esac
        ref_oid=$(git -C "$REPO_ROOT" rev-parse --verify "refs/remotes/$ref" 2>/dev/null || true)
        if [ -n "$ref_oid" ]; then
          add_plan "remote-ref" "$ref" "$ref_oid" "0" "no longer exists on $origin_name"
        fi
      done < "$REMOTE_REFS_FILE"
    else
      printf 'KEEP remote-tracking refs origin unreachable\n'
    fi
  fi

  # ── 11. Locks whose holder PID is dead ─────────────────────────────────────────────────────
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
    if [ -z "$TEST_SANDBOX_ROOT" ]; then
      tmp_base="${TMPDIR:-/tmp}"
      tmp_base="${tmp_base%/}"
      for lk in "$tmp_base"/appbook*.lock; do
        [ -e "$lk" ] && printf '%s\n' "$lk" >> "$LOCKS_FILE"
      done
    fi
  fi
  while IFS= read -r lk; do
    [ -n "$lk" ] || continue
    if [ "$PS_OK" != "1" ]; then
      printf 'KEEP %s process table unreadable\n' "$lk"
      continue
    fi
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
      add_plan "lock" "$lk" "" "$bytes" "holder pid $pid is gone" "$pid"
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

  refresh_apply_state

  PRUNED=0
  OK=0
  FAIL=0
  FREED_BYTES=0

  while IFS="$US" read -r kind target extra bytes reason meta1 meta2 meta3; do
    [ -n "$kind" ] || continue
    case "$kind" in
      worktree)
        if wt_recheck=$(validate_worktree_still "$target" "$meta1" "$meta2"); then
          if git -C "$REPO_ROOT" worktree remove "$target" >/dev/null 2>&1; then
            OK=$((OK + 1))
            FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
            printf 'REMOVED worktree %s (%s)\n' "$target" "$(fmt_bytes "$bytes")"
          else
            FAIL=$((FAIL + 1))
            printf 'FAILED worktree %s\n' "$target" >&2
          fi
        else
          revalidation_keep "$kind" "$target" "$wt_recheck"
        fi
        ;;
      worktree-prune)
        wp_valid=0
        if [ ! -d "$target" ] \
          && awk -v w="$target" 'BEGIN { FS = "\037" } $1 == w && $6 == 1 { found=1; exit } END { exit !found }' "$WTS_FILE"; then
          wp_valid=1
        fi
        if prunable_has_gate_copy "$target"; then
          wp_valid=0
          wp_reason="moved gate-tmp checkout remains"
        else
          wp_reason="missing worktree changed since plan"
        fi
        if [ "$wp_valid" != "1" ]; then
          revalidation_keep "$kind" "$target" "$wp_reason"
        elif [ "$PRUNED" -eq 0 ]; then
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
          printf 'REMOVED worktree-prune %s (0 B)\n' "$target"
        fi
        ;;
      husk)
        if husk_recheck=$(validate_husk_still "$target"); then
          if find "$target" -depth -type d -empty -delete 2>/dev/null && [ ! -e "$target" ]; then
            OK=$((OK + 1))
            FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
            printf 'REMOVED husk %s (%s)\n' "$target" "$(fmt_bytes "$bytes")"
          else
            FAIL=$((FAIL + 1))
            printf 'FAILED husk %s\n' "$target" >&2
          fi
        else
          revalidation_keep "$kind" "$target" "$husk_recheck"
        fi
        ;;
      branch)
        if branch_recheck=$(validate_branch_still "$target" "$meta1"); then
          if git -C "$REPO_ROOT" branch -D "$target" >/dev/null 2>&1; then
            OK=$((OK + 1))
            printf 'REMOVED branch %s (0 B)\n' "$target"
          else
            FAIL=$((FAIL + 1))
            printf 'FAILED branch %s\n' "$target" >&2
          fi
        else
          revalidation_keep "$kind" "$target" "$branch_recheck"
        fi
        ;;
      process)
        if process_recheck=$(validate_process_still "$target" "$extra" "$meta1"); then
          proc_comm=$(awk -F '\t' -v p="$target" '$1 == p { print $4; exit }' "$PS_FILE")
          stop_status=0
          stop_process_gracefully "$target" "$meta1" || stop_status=$?
          case "$stop_status" in
            0)
              OK=$((OK + 1))
              printf 'REMOVED process %s (0 B)\n' "$target"
              ;;
            2)
              revalidation_keep "$kind" "$target" "pid reused before TERM"
              ;;
            3)
              revalidation_keep "$kind" "$target" "could not send TERM (${proc_comm:-unknown})"
              ;;
            *)
              revalidation_keep "$kind" "$target" "did not exit after TERM (${proc_comm:-unknown})"
              ;;
          esac
        else
          revalidation_keep "$kind" "$target" "$process_recheck"
        fi
        ;;
      temp-group|gate-tmp-group)
        group_fail=0
        group_removed=0
        group_freed=0
        while IFS= read -r victim; do
          [ -n "$victim" ] || continue
          case "$victim" in
            "$target"/*) ;;
            *)
              group_fail=1
              printf 'FAILED %s %s (outside root)\n' "$kind" "$victim" >&2
              continue
              ;;
          esac
          victim_recheck=""
          if [ "$kind" = "temp-group" ]; then
            if victim_recheck=$(validate_temp_victim_still "$victim" "$meta1"); then
              victim_valid=1
            else
              victim_valid=0
            fi
          else
            if victim_recheck=$(validate_gate_victim_still "$victim" "$meta1" "$meta2"); then
              victim_valid=1
            else
              victim_valid=0
            fi
          fi
          if [ "$victim_valid" != "1" ]; then
            revalidation_keep "$kind" "$victim" "$victim_recheck"
            continue
          fi
          victim_bytes=$(dir_bytes "$victim")
          if ! rm -rf -- "$victim" 2>/dev/null || [ -e "$victim" ]; then
            group_fail=1
            printf 'FAILED %s %s\n' "$kind" "$victim" >&2
          else
            group_removed=$((group_removed + 1))
            group_freed=$(add_bytes "$group_freed" "$victim_bytes")
          fi
        done < "$extra"
        if [ "$group_removed" -gt 0 ]; then
          OK=$((OK + 1))
          FREED_BYTES=$(add_bytes "$FREED_BYTES" "$group_freed")
          printf 'REMOVED %s %s (%s)\n' "$kind" "$target" "$(fmt_bytes "$group_freed")"
        fi
        if [ "$group_fail" -gt 0 ]; then
          FAIL=$((FAIL + 1))
        fi
        ;;
      remote-ref)
        ref_valid=0
        ref_reason="changed since plan"
        if [ "$FETCH_OK" != "1" ]; then
          ref_reason="fetch failed"
        elif ! grep -qxF "$target" "$APPLY_REMOTE_REFS" 2>/dev/null; then
          ref_reason="upstream state changed since plan"
        elif git -C "$REPO_ROOT" show-ref --verify --quiet "refs/remotes/$target"; then
          ref_valid=1
        else
          ref_reason="already gone"
        fi
        if [ "$ref_valid" = "1" ] \
          && git -C "$REPO_ROOT" update-ref -d "refs/remotes/$target" "$extra" >/dev/null 2>&1; then
          OK=$((OK + 1))
          printf 'REMOVED remote-ref %s (0 B)\n' "$target"
        else
          revalidation_keep "$kind" "$target" "$ref_reason"
        fi
        ;;
      target|chrome|lock|shared-target|cache-item)
        simple_valid=0
        simple_recheck=""
        case "$kind" in
          target)
            if simple_recheck=$(validate_target_still "$target" "$meta1" "$meta2" "$meta3"); then
              simple_valid=1
            fi
            ;;
          chrome)
            if simple_recheck=$(validate_chrome_still "$target" "$meta1"); then
              simple_valid=1
            fi
            ;;
          lock)
            if simple_recheck=$(validate_lock_still "$target" "$meta1"); then
              simple_valid=1
            fi
            ;;
          shared-target)
            if simple_recheck=$(validate_shared_target_still "$target" "$meta1"); then
              simple_valid=1
            fi
            ;;
          cache-item)
            if simple_recheck=$(validate_cache_item_still "$target" "$meta1"); then
              simple_valid=1
            fi
            ;;
        esac
        if [ "$simple_valid" != "1" ]; then
          revalidation_keep "$kind" "$target" "$simple_recheck"
          continue
        fi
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
