#!/bin/sh
# Dev utilities for appbook. Plain sh + git + gh — never builds anything.
#
#   ./dev clean [--yes]   one pass that frees everything stale:
#                         1. merged and idle worktrees via `agent-fleet retire --worktree` (named only if absent)
#                         2. merged local branches (`git branch -D` after refs/remotes/origin/main ancestor or merged-PR proof + tip recheck)
#                         3. target/ in every idle worktree and main checkout
#                         4. old Chrome for Testing builds except the version pinned in src/thumbs.rs
#                         5. stale appbook temp entries (24 h), shared cargo targets (7 d), dead locks
#                         6. stale remote-tracking refs (`git branch -d -r` on apply only)
#                         7. names (never deletes/stops) leftover processes, cache checkouts, gate-tmp entries
#                         Prints every action, reason, bytes, and total. On a terminal it asks
#                         before applying; --yes skips the question. Piped without --yes it removes nothing.
#   ./dev ls              list repository-owned leftovers that belong to no existing worktree,
#                         one line as "<bytes or -> <name>"; deletes nothing
#   ./dev help            show this usage block
set -eu
export LC_ALL=C
unset LANGUAGE PS_FORMAT PS_PERSONALITY COLUMNS \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES \
  GIT_COMMON_DIR GIT_CONFIG GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT GIT_IMPLICIT_WORK_TREE \
  GIT_GRAFT_FILE GIT_NO_REPLACE_OBJECTS GIT_REPLACE_REF_BASE GIT_PREFIX GIT_SHALLOW_FILE
for _gv in $(git rev-parse --local-env-vars 2>/dev/null || true); do
  case "$_gv" in [A-Za-z_]*[!A-Za-z0-9_]*) ;; [A-Za-z_]*) unset "$_gv" ;; esac
done
UTF8_LOCALE=""
for _loc in C.UTF-8 en_US.UTF-8; do
  if [ "$(LC_ALL="$_loc" locale charmap 2>/dev/null || true)" = "UTF-8" ]; then
    UTF8_LOCALE="$_loc"
    break
  fi
done

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname "$0")" && pwd -P)
US=$(printf '\037')
TMP_MIN_AGE=86400
TARGET_MIN_AGE=604800

usage() { awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; }
die() { printf '%s\n' "$*" >&2; exit 2; }
TO=$(command -v timeout 2>/dev/null || command -v gtimeout 2>/dev/null || true)
bounded() { if [ -n "$TO" ]; then "$TO" "$@"; else shift; "$@"; fi; }
phys_path() { if [ -d "$1" ]; then (CDPATH='' cd -- "$1" 2>/dev/null && pwd -P) || printf '%s\n' "$1"; else printf '%s\n' "$1"; fi; }
dir_bytes() { if [ -e "$1" ]; then du -sk "$1" 2>/dev/null | awk 'NR == 1 { printf "%.0f\n", $1 * 1024 }'; else printf '0\n'; fi; }
add_bytes() { awk -v a="${1:-0}" -v b="${2:-0}" 'BEGIN { printf "%.0f\n", a + b }'; }
url_slug() { printf '%s\n' "$1" | sed -n 's/\.git$//; s#.*[:/]\([^/:][^/:]*/[^/][^/]*\)$#\1#p'; }
path_list_has() { awk -v p="$1" '$0 == p || index($0, p "/") == 1 { f = 1; exit } END { exit !f }' "$2"; }
proc_comm() { awk -F '\t' -v p="$1" '$1 == p { print $4; exit }' "$PS_FILE"; }

# A cargo target directory must be a non-symlink directory with CACHEDIR.TAG or .rustc_info.json
# at its top, and must contain no .git (file or dir) and no registered worktree anywhere below it.
is_cargo_target_dir() {
  ict_d="$1"
  [ -d "$ict_d" ] && [ ! -L "$ict_d" ] || return 1
  [ -f "$ict_d/CACHEDIR.TAG" ] || [ -f "$ict_d/.rustc_info.json" ] || return 1
  ict_phys=$(phys_path "$ict_d")
  while IFS= read -r ict_wt; do
    if [ -n "$ict_wt" ] && path_contains "$ict_phys" "$ict_wt"; then return 1; fi
  done < "$SEEN_WTS"
  ict_git=$(find "$ict_d" -name .git 2>/dev/null) || return 1
  [ -z "$ict_git" ]
}

inside_registered_worktree() {
  irw_p=$(phys_path "$1")
  while IFS= read -r irw_wt; do
    if [ -n "$irw_wt" ] && path_contains "$irw_wt" "$irw_p"; then return 0; fi
  done < "$SEEN_WTS"
  return 1
}

inside_git_checkout_up_to() {
  igc_cur=$(phys_path "$1")
  igc_stop=$(phys_path "$2")
  path_contains "$igc_stop" "$igc_cur" || return 1
  while :; do
    if [ -e "$igc_cur/.git" ] || [ -L "$igc_cur/.git" ]; then return 0; fi
    [ "$igc_cur" = "$igc_stop" ] && break
    igc_next=$(dirname "$igc_cur")
    [ "$igc_next" = "$igc_cur" ] && break
    igc_cur="$igc_next"
  done
  return 1
}

fmt_bytes() {
  awk -v b="${1:-0}" 'BEGIN {
    if (b >= 1073741824) printf "%.1f GB\n", b / 1073741824
    else if (b >= 1048576) printf "%.1f MB\n", b / 1048576
    else if (b >= 1024) printf "%.1f KB\n", b / 1024
    else printf "%.0f B\n", b
  }'
}

fmt_age() {
  awk -v s="${1:-0}" 'BEGIN {
    if (s < 0) s = 0
    if (s >= 86400) printf "%dd\n", int(s / 86400)
    else if (s >= 3600) printf "%dh\n", int(s / 3600)
    else if (s >= 60) printf "%dm\n", int(s / 60)
    else printf "%ds\n", int(s)
  }'
}

path_contains() {
  pc_anc=${1%/}; pc_tgt=${2%/}; [ -n "$pc_anc" ] || pc_anc="/"; [ -n "$pc_tgt" ] || pc_tgt="/"
  [ "$pc_anc" = "/" ] && return 0
  case "$pc_tgt" in "$pc_anc"|"$pc_anc"/*) return 0 ;; esac
  return 1
}

# ── Roots & sandbox guard ────────────────────────────────────────────────────────────────────

resolve_repo_root() {
  if [ -n "${APPBOOK_REPO_ROOT:-}" ]; then
    [ -d "$APPBOOK_REPO_ROOT" ] || die "error: APPBOOK_REPO_ROOT is not a directory: $APPBOOK_REPO_ROOT"
    r=$(git -C "$APPBOOK_REPO_ROOT" rev-parse --show-toplevel 2>/dev/null) \
      || die "error: APPBOOK_REPO_ROOT is not inside a git repository: $APPBOOK_REPO_ROOT"
    phys_path "$r"; return 0
  fi
  r=$(git rev-parse --show-toplevel 2>/dev/null) \
    || die "error: not inside a git repository (run from a repository or set APPBOOK_REPO_ROOT)"
  phys_path "$r"
}

real_user_home() {
  ruh_u=$(id -un 2>/dev/null || true); [ -n "$ruh_u" ] || return 0
  if [ -r /etc/passwd ]; then
    ruh_d=$(awk -F: -v u="$ruh_u" '$1 == u { print $6; exit }' /etc/passwd 2>/dev/null || true)
    [ -n "$ruh_d" ] && { phys_path "$ruh_d"; return 0; }
  fi
  if command -v dscl >/dev/null 2>&1; then
    ruh_d=$(dscl . -read "/Users/$ruh_u" NFSHomeDirectory 2>/dev/null | awk '{ print $2; exit }' || true)
    [ -n "$ruh_d" ] && { phys_path "$ruh_d"; return 0; }
  fi
}

refuse_clean() {
  printf 'REFUSED %s %s\n' "$REPO_ROOT" "$1"
  printf 'Total: 0 actions, 0 B (0 bytes) — refused; nothing will be removed\n'
  if [ "$APPLY" -eq 1 ]; then printf 'error: refusing to remove anything: %s\n' "$1" >&2; fi
  exit 2
}

check_sandbox_guard() {
  TEST_ROOT=""
  csg_real=$(real_user_home)
  csg_home=$(phys_path "${HOME:-}")
  csg_sc=""
  if sc=$(git -C "$SCRIPT_DIR/.." rev-parse --path-format=absolute --git-common-dir 2>/dev/null); then
    csg_sc=$(phys_path "$sc")
  fi
  csg_rc=$(phys_path "$(git -C "$REPO_ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)")

  if [ -n "${APPBOOK_CLEAN_TEST_ROOT:-}" ]; then
    [ -d "$APPBOOK_CLEAN_TEST_ROOT" ] \
      || refuse_clean "APPBOOK_CLEAN_TEST_ROOT ($APPBOOK_CLEAN_TEST_ROOT) is not an existing directory"
    TEST_ROOT=$(phys_path "$APPBOOK_CLEAN_TEST_ROOT")
    case "$TEST_ROOT" in /|/tmp|/private/tmp|/var/tmp|/private/var/tmp|/home|/Users)
      refuse_clean "APPBOOK_CLEAN_TEST_ROOT ($TEST_ROOT) is not a throwaway root" ;;
    esac
    if [ -n "$csg_real" ] && path_contains "$TEST_ROOT" "$csg_real"; then
      refuse_clean "APPBOOK_CLEAN_TEST_ROOT ($TEST_ROOT) contains the user's real home"
    fi
    if path_contains "$TEST_ROOT" "$SCRIPT_DIR" || { [ -n "$csg_sc" ] && path_contains "$TEST_ROOT" "$csg_sc"; }; then
      refuse_clean "APPBOOK_CLEAN_TEST_ROOT ($TEST_ROOT) contains this script's checkout"
    fi
    if [ -n "$csg_sc" ] && [ "$csg_rc" = "$csg_sc" ]; then
      refuse_clean "target repository ($REPO_ROOT) shares git metadata with this script's checkout"
    fi
    if [ -z "${HOME:-}" ] || ! path_contains "$TEST_ROOT" "$csg_home"; then
      refuse_clean "HOME (${HOME:-<unset>}) does not lie inside APPBOOK_CLEAN_TEST_ROOT ($TEST_ROOT)"
    fi
    if ! path_contains "$TEST_ROOT" "$REPO_ROOT" || [ "$REPO_ROOT" = "$TEST_ROOT" ]; then
      refuse_clean "target repository ($REPO_ROOT) does not lie inside APPBOOK_CLEAN_TEST_ROOT ($TEST_ROOT)"
    fi
    if [ -z "$csg_rc" ] || ! path_contains "$TEST_ROOT" "$csg_rc"; then
      refuse_clean "target repository git dir ($csg_rc) does not lie inside APPBOOK_CLEAN_TEST_ROOT ($TEST_ROOT)"
    fi
    if [ -n "${XDG_CACHE_HOME:-}" ] && ! path_contains "$TEST_ROOT" "$(phys_path "$XDG_CACHE_HOME")"; then
      refuse_clean "XDG_CACHE_HOME ($XDG_CACHE_HOME) does not lie inside APPBOOK_CLEAN_TEST_ROOT ($TEST_ROOT)"
    fi
    return 0
  fi

  if [ -n "$csg_real" ] && [ "$csg_home" != "$csg_real" ]; then
    refuse_clean "HOME (${HOME:-<unset>}) is not the user's home ($csg_real) and APPBOOK_CLEAN_TEST_ROOT is not set"
  fi
}

os_cache_dir() {
  case "$(uname -s)" in Darwin) printf '%s/Library/Caches\n' "$HOME" ;; *) printf '%s\n' "${XDG_CACHE_HOME:-$HOME/.cache}" ;; esac
}

dot_cache_dir() {
  case "$(uname -s)" in Darwin) printf '%s/.cache\n' "$HOME" ;; *) printf '%s\n' "${XDG_CACHE_HOME:-$HOME/.cache}" ;; esac
}

chrome_cache_dir() { printf '%s/appbook/chrome\n' "$(os_cache_dir)"; }
gate_tmp_base() { printf '%s/gate-tmp\n' "$(dot_cache_dir)"; }
worktrees_root() {
  if [ -n "$TEST_ROOT" ]; then printf '%s/worktrees\n' "$TEST_ROOT"
  else case "$slug" in */appbook) printf '%s/.herdr/worktrees/appbook\n' "$HOME" ;; esac; fi
}
collect_pinned_chrome_versions() {
  cpv_out="$1"; : > "$cpv_out"; CHROME_PINS_OK=0
  [ "$WTS_OK" = "1" ] && [ -s "$WTS_FILE" ] || return 0
  cpv_any=0
  while IFS="$US" read -r cpv_wt _ _ _ _ cpv_prunable; do
    [ -n "$cpv_wt" ] || continue
    cpv_any=1
    if [ "$cpv_prunable" = "1" ] || [ ! -d "$cpv_wt" ] || [ ! -r "$cpv_wt/src/thumbs.rs" ]; then return 0; fi
    cpv_v=$(sed -n 's/.*CHROME_VERSION[^"]*"\([^"]*\)".*/\1/p' "$cpv_wt/src/thumbs.rs" | head -n 1)
    [ -n "$cpv_v" ] || return 0
    printf '%s\n' "$cpv_v" >> "$cpv_out"
  done < "$WTS_FILE"
  if [ "$cpv_any" -eq 1 ]; then
    sort -u "$cpv_out" > "$cpv_out.s" && mv "$cpv_out.s" "$cpv_out"
    CHROME_PINS_OK=1
  fi
}

# ── System & git inventory snapshot ──────────────────────────────────────────────────────────

procfs_available() { [ "$(uname -s)" != "Darwin" ] && [ -d "/proc/$$" ]; }

pid_alive() {
  if procfs_available; then
    [ -r "/proc/$1/stat" ] || return 1
    st=$(sed 's/^.*) //' "/proc/$1/stat" 2>/dev/null | awk '{ print $1 }')
    [ -n "$st" ] && [ "$st" != "Z" ]
    return
  fi
  st=$(ps -p "$1" -o stat= 2>/dev/null | tr -d ' \t\r\n') || return 1
  case "$st" in ''|Z*) return 1 ;; esac
  return 0
}

elapsed_seconds() {
  printf '%s\n' "$1" | awk -F: '{
    d = 0; h = 0; m = 0; s = $NF
    if (NF >= 2) m = $(NF - 1)
    if (NF >= 3) { split($1, dh, "-"); if (dh[2] != "") { d = dh[1]; h = dh[2] } else h = $1 }
    printf "%.0f\n", d * 86400 + h * 3600 + m * 60 + s
  }'
}

newest_mtime() {
  [ -e "$1" ] || { printf '0\n'; return 0; }
  if find "$1" -maxdepth 0 -printf '%T@\n' >/dev/null 2>&1; then
    find "$1" -printf '%T@\n' 2>/dev/null | awk 'NR == 1 || $1 > m { m = $1 } END { printf "%.0f\n", m + 0 }'
  else
    find "$1" -exec stat -f '%m' {} + 2>/dev/null | awk 'NR == 1 || $1 > m { m = $1 } END { printf "%.0f\n", m + 0 }'
  fi
}

collect_ps() {
  out="$1"; raw="$out.raw"; PS_OK=0; : > "$out"
  [ -n "$UTF8_LOCALE" ] || return 0
  if bounded 10 env LC_ALL="$UTF8_LOCALE" ps -A -ww -o pid=,ppid=,etime=,args= </dev/null > "$raw" 2>/dev/null; then
    awk '{
      sub(/^[ \t]+/, ""); if ($0 == "") next
      pid = $1; ppid = $2; etime = $3
      sub(/^[0-9]+[ \t]+[0-9]+[ \t]+[^ \t]+[ \t]+/, "")
      args = $0; cmd = args; sub(/[ \t].*$/, "", cmd); sub(/^.*\//, "", cmd)
      printf "%s\t%s\t%s\t%s\t%s\n", pid, ppid, etime, cmd, args
    }' "$raw" > "$out" || { : > "$out"; return 0; }
    if [ -s "$out" ]; then PS_OK=1; fi
  fi
}

# lsof exit status note:
# Without file-path search arguments (`lsof -w -nP -Fpfn`), inaccessible mounts or other-user
# entries produce warnings and still exit 0; `-w` suppresses `/dev` warnings. One pass captures
# both `fcwd` (process working dirs) and all `n/...` open paths (`ftxt`, open fds). A non-zero
# exit (1 on error, 124/137/143 on timeout/signal) means the inventory may be truncated or failed,
# so we NEVER pipe lsof and ALWAYS check its exit status directly before trusting its output.
run_lsof_to_file() {
  rl_out="$1"; shift
  [ -n "$UTF8_LOCALE" ] || return 1
  command -v lsof >/dev/null 2>&1 || return 1
  bounded 20 env LC_ALL="$UTF8_LOCALE" lsof -w "$@" </dev/null > "$rl_out" 2>/dev/null
}

collect_proc_cwds() {
  out="$1"; ps_file="$2"; raw="$SNAP_DIR/raw_cwds.tsv"; CWDS_OK=0; : > "$raw"; : > "$out"
  if procfs_available; then
    find /proc -maxdepth 2 -name cwd -printf '%h\t%l\n' 2>/dev/null \
      | awk -F '\t' '$1 ~ /^\/proc\/[0-9]+$/ && $2 != "" { sub(/^\/proc\//, "", $1); sub(/ \(deleted\)$/, "", $2); printf "%s\t%s\n", $1, $2 }' \
      > "$raw" || true
    norm="$raw"
  else
    [ "$LSOF_OK" = "1" ] || return 0
    awk '
      /^p/ { pid = substr($0, 2); fd = ""; next }
      /^f/ { fd = substr($0, 2); next }
      /^n/ { if (fd == "cwd" && pid != "") { cwd = substr($0, 2); sub(/ \(deleted\)$/, "", cwd); if (cwd != "") printf "%s\t%s\n", pid, cwd } }
    ' "$LSOF_FILE" > "$raw" || return 0
    norm="$SNAP_DIR/norm_cwds.tsv"; map="$SNAP_DIR/cwd_map.tsv"; : > "$map"
    awk -F '\t' '$2 != "" && !seen[$2]++ { print $2 }' "$raw" | while IFS= read -r cwd; do printf '%s\t%s\n' "$cwd" "$(phys_path "$cwd")" >> "$map"; done
    awk -F '\t' 'NR == FNR { phys[$1] = $2; next } { printf "%s\t%s\n", $1, (($2 in phys) ? phys[$2] : $2) }' "$map" "$raw" > "$norm"
  fi
  awk -F '\t' -v self="$$" '
    NR == FNR { ppid[$1] = $2; comm[$1] = $4; next }
    { if ($1 == self || ppid[$1] == self) next; printf "%s\t%s\t%s\t%s\n", $1, (ppid[$1] ? ppid[$1] : "0"), (comm[$1] ? comm[$1] : "unknown"), $2 }
  ' "$ps_file" "$norm" > "$out" || return 0
  if [ -s "$out" ]; then CWDS_OK=1; fi
}

collect_open_paths() {
  out="$1"; : > "$out"; OPEN_PATHS_OK=0
  if procfs_available; then
    find /proc -maxdepth 3 \( -path '/proc/[0-9]*/fd/*' -o -path '/proc/[0-9]*/exe' \) -printf '%l\n' 2>/dev/null \
      | awk '/^\// { sub(/ \(deleted\)$/, ""); print }' > "$out" || true
    awk -F '\t' '$4 ~ /^\// { print $4 }' "$CWDS_FILE" >> "$out"
    if [ -s "$out" ] && [ "$CWDS_OK" = "1" ]; then awk '!seen[$0]++' "$out" > "$out.d" && mv "$out.d" "$out"; OPEN_PATHS_OK=1; fi
  else
    [ "$LSOF_OK" = "1" ] || return 0
    awk '/^n\// { sub(/ \(deleted\)$/, "", $0); print substr($0, 2) }' "$LSOF_FILE" > "$out" || return 0
    if [ -s "$out" ]; then awk '!seen[$0]++' "$out" > "$out.d" && mv "$out.d" "$out"; OPEN_PATHS_OK=1; fi
  fi
}

collect_cargo_target_envs() {
  out="$1"; : > "$out"; ENV_SCAN_OK=0
  [ "$PS_OK" = "1" ] || return 0
  cargo_pids=$(awk -F '\t' -v self="$$" '
    $1 != self && $2 != self &&
    ($4 == "cargo" || $4 == "rustc" || $4 == "cargo-clippy" || $4 == "clippy-driver" || $4 == "rustdoc") { print $1 }
  ' "$PS_FILE")
  ENV_SCAN_OK=1
  for cpid in $cargo_pids; do
    value=""
    if procfs_available; then
      if [ -r "/proc/$cpid/environ" ]; then
        value=$(tr '\0' '\n' 2>/dev/null < "/proc/$cpid/environ" | sed -n 's/^CARGO_TARGET_DIR=//p' | head -n 1)
      elif pid_alive "$cpid"; then ENV_SCAN_OK=0; return 0; fi
    else
      # Best-effort on macOS (no procfs); cwd, args, and lsof open files still guard targets.
      if env_out=$(env LC_ALL="$UTF8_LOCALE" ps eww -p "$cpid" -o args= 2>/dev/null); then
        value=$(printf '%s\n' "$env_out" | tr ' \t' '\n' | sed -n 's/^CARGO_TARGET_DIR=//p' | head -n 1)
      fi
    fi
    [ -n "$value" ] || continue
    value=${value%/}; [ -n "$value" ] || value=/
    case "$value" in
      /*) env_target="$value" ;;
      *) env_cwd=$(awk -F '\t' -v p="$cpid" '$1 == p { print $4; exit }' "$CWDS_FILE"); [ -n "$env_cwd" ] || continue; env_target="$env_cwd/$value" ;;
    esac
    printf '%s\t%s\n' "$cpid" "$(phys_path "$env_target")" >> "$out"
  done
}

collect_live_agents() {
  out="$1"; raw="$out.raw"; : > "$out"; AGENTS_OK=0
  command -v agent-fleet >/dev/null 2>&1 || { AGENTS_OK=1; return 0; }
  if bounded 10 agent-fleet ps </dev/null > "$raw" 2>/dev/null; then
    AGENTS_OK=1
    awk '/^HOSTS/ || /^RESOURCE/ || /^QUOTA/ { exit }
      /^agent:/ { if ($2 == "dead" || $2 == "gone" || $2 == "stopped" || $2 == "retired") next; name = $1; sub(/^.*\//, "", name); if (name != "") print name }' \
      "$raw" | sort -u > "$out" || true
  fi
}

collect_merged_prs() {
  out="$1"; : > "$out"; GH_OK=0
  [ -n "$slug" ] && command -v gh >/dev/null 2>&1 || return 0
  if bounded 30 gh pr list -R "$slug" --state merged --base main --limit 1000 --json headRefName,headRefOid,number \
    -q '.[] | "\(.headRefName)\t\(.headRefOid)\t\(.number)"' </dev/null 2>/dev/null > "$out"; then
    GH_OK=1
  fi
}

collect_worktrees() {
  cw_out="$1"; cw_raw="$cw_out.raw"; : > "$cw_out"; WTS_OK=0
  git -C "$REPO_ROOT" worktree list --porcelain </dev/null > "$cw_raw" 2>/dev/null || return 0
  awk '
    function flush() {
      if (wt != "") { idx++; printf "%s\037%s\037%s\037%s\037%s\037%s\n", wt, head, branch, (idx == 1 || bare == 1 ? 1 : 0), locked, prunable }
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
  ' "$cw_raw" > "$cw_out" || { : > "$cw_out"; return 0; }
  if [ -s "$cw_out" ]; then WTS_OK=1; fi
}

refresh_worktrees() {
  collect_worktrees "$WTS_FILE"
  : > "$SEEN_WTS"
  if [ "$WTS_OK" = "1" ]; then
    awk -F "$US" 'NF { print $1 }' "$WTS_FILE" | while IFS= read -r swt; do
      if [ -n "$swt" ]; then phys_path "$swt" >> "$SEEN_WTS"; fi
    done
  fi
  collect_pinned_chrome_versions "$CHROME_PINS_FILE"
}

collect_runtime_snapshot() {
  LSOF_FILE="$SNAP_DIR/lsof.raw"; LSOF_OK=0
  if ! procfs_available && run_lsof_to_file "$LSOF_FILE" -nP -Fpfn; then LSOF_OK=1; fi
  collect_ps "$PS_FILE"
  collect_proc_cwds "$CWDS_FILE" "$PS_FILE"
  collect_live_agents "$AGENTS_FILE"
  collect_open_paths "$OPEN_PATHS"
  collect_cargo_target_envs "$ENV_TARGETS_FILE"
}

collect_git_snapshot() {
  SNAP_DIR="$1"; mkdir -p "$SNAP_DIR"
  PS_FILE="$SNAP_DIR/ps.tsv"; CWDS_FILE="$SNAP_DIR/cwds.tsv"; AGENTS_FILE="$SNAP_DIR/agents.txt"
  PRS_FILE="$SNAP_DIR/prs.tsv"; WTS_FILE="$SNAP_DIR/worktrees.tsv"; SEEN_WTS="$SNAP_DIR/seen_wts.txt"
  OPEN_PATHS="$SNAP_DIR/open_paths.txt"; ENV_TARGETS_FILE="$SNAP_DIR/cargo_target_envs.tsv"
  REMOTE_REFS_FILE="$SNAP_DIR/remote_refs.txt"; CHROME_PINS_FILE="$SNAP_DIR/chrome_pins.txt"
  : > "$SEEN_WTS"; : > "$REMOTE_REFS_FILE"; : > "$CHROME_PINS_FILE"

  FETCH_OK=0; FETCH_ERR=""; PRUNE_PROBE_OK=0
  if [ -n "$origin_url" ]; then
    fetch_err_file="$SNAP_DIR/fetch.err"
    if bounded 30 git -C "$REPO_ROOT" -c fetch.pruneTags=false -c remote.origin.pruneTags=false -c fetch.prune=false fetch -q --no-prune origin </dev/null >/dev/null 2>"$fetch_err_file"; then
      FETCH_OK=1
    else
      FETCH_ERR=$(awk 'NF { print; exit }' "$fetch_err_file" 2>/dev/null || true)
    fi
    if cs_probe=$(bounded 30 git -C "$REPO_ROOT" remote prune origin --dry-run </dev/null 2>/dev/null); then
      PRUNE_PROBE_OK=1
      printf '%s\n' "$cs_probe" | awk '/\[would prune\]/ { print $NF }' > "$REMOTE_REFS_FILE"
    fi
  fi
  if git -C "$REPO_ROOT" rev-parse --verify refs/remotes/origin/main </dev/null >/dev/null 2>&1; then HAS_ORIGIN_MAIN=1; else HAS_ORIGIN_MAIN=0; fi

  collect_merged_prs "$PRS_FILE"
  refresh_worktrees
}

collect_snapshot() {
  collect_git_snapshot "$1"
  collect_runtime_snapshot
}

# ── Shared liveness, process, and git predicates ─────────────────────────────────────────────

live_agent_for() {
  [ -s "$AGENTS_FILE" ] || return 1
  grep -qxF "$1" "$AGENTS_FILE" 2>/dev/null && { printf '%s\n' "$1"; return 0; }
  [ -n "$2" ] && grep -qxF "$2" "$AGENTS_FILE" 2>/dev/null && { printf '%s\n' "$2"; return 0; }
  return 1
}

proc_in_dir() { awk -F '\t' -v w="$1" '$4 == w || index($4, w "/") == 1 { printf "pid %s (%s)\n", $1, $3; exit }' "$CWDS_FILE"; }

proc_args_in_dir() {
  awk -F '\t' -v w="$1" -v only_cargo="${2:-0}" -v self="$$" '
    $1 == self || $2 == self { next }
    only_cargo == 1 && !($4 == "cargo" || $4 == "rustc" || $4 == "cargo-clippy" || $4 == "clippy-driver" || $4 == "rustdoc") { next }
    {
      pos = index($5, w)
      while (pos > 0) {
        after = substr($5, pos + length(w), 1)
        if (after == "" || after == "/" || after == " " || after == "\t" || after == "\"" || after == "'"'"'" || after == ":" || after == "," || after == "=") {
          printf "pid %s (%s)\n", $1, $4; exit
        }
        rest = substr($5, pos + 1); npos = index(rest, w); if (npos == 0) break; pos += npos
      }
    }
  ' "$PS_FILE"
}

any_process_hold_reason() {
  aph=$(phys_path "$1")
  [ "$PS_OK" = "1" ] || { printf 'process table unreadable\n'; return 0; }
  [ "$CWDS_OK" = "1" ] || { printf 'process cwd table unreadable\n'; return 0; }
  hit=$(proc_in_dir "$aph"); [ -n "$hit" ] && { printf '%s\n' "$hit"; return 0; }
  hit=$(proc_args_in_dir "$aph" 0); [ -n "$hit" ] && { printf '%s\n' "$hit"; return 0; }
  [ "$OPEN_PATHS_OK" = "1" ] || { printf 'open files unreadable\n'; return 0; }
  path_list_has "$aph" "$OPEN_PATHS" && { printf 'open file\n'; return 0; }
  return 1
}

proc_env_targets_dir() {
  pet_dir="$1"; [ -s "$ENV_TARGETS_FILE" ] || return 1
  while IFS="$(printf '\t')" read -r pet_pid pet_tgt; do
    [ -n "$pet_pid" ] || continue
    if path_contains "$pet_tgt" "$pet_dir" || path_contains "$pet_dir" "$pet_tgt"; then
      printf 'pid %s (%s)\n' "$pet_pid" "$(proc_comm "$pet_pid")"; return 0
    fi
  done < "$ENV_TARGETS_FILE"
  return 1
}

cargo_target_hold_reason() {
  cth_tgt=$(phys_path "$1"); cth_wt=$(phys_path "${2:-$1}")
  if [ "$OPEN_PATHS_OK" = "1" ] && path_list_has "$cth_tgt" "$OPEN_PATHS"; then printf 'open file\n'; return 0; fi
  [ "$PS_OK" = "1" ] || { printf 'process table unreadable\n'; return 0; }
  [ "$CWDS_OK" = "1" ] || { printf 'process cwd table unreadable\n'; return 0; }
  [ "$OPEN_PATHS_OK" = "1" ] || { printf 'open files unreadable\n'; return 0; }
  [ "$ENV_SCAN_OK" = "1" ] || { printf 'cargo target environments unreadable\n'; return 0; }
  if hit=$(proc_env_targets_dir "$cth_tgt") && [ -n "$hit" ]; then printf '%s\n' "$hit"; return 0; fi
  hit=$(awk -F '\t' -v w="$cth_wt" '
    ($3 == "cargo" || $3 == "rustc" || $3 == "cargo-clippy" || $3 == "clippy-driver" || $3 == "rustdoc") &&
    ($4 == w || index($4, w "/") == 1) { printf "pid %s (%s)\n", $1, $3; exit }
  ' "$CWDS_FILE")
  if [ -n "$hit" ]; then printf '%s\n' "$hit"; return 0; fi
  hit=$(proc_args_in_dir "$cth_wt" 1)
  if [ -n "$hit" ]; then printf '%s\n' "$hit"; return 0; fi
  if [ "$cth_tgt" != "$cth_wt" ]; then
    hit=$(proc_args_in_dir "$cth_tgt" 1)
    if [ -n "$hit" ]; then printf '%s\n' "$hit"; return 0; fi
  fi
  return 1
}

# Sets MERGE_REASON; returns 0 iff merged (ancestor of refs/remotes/origin/main or merged PR tip).
check_merged() {
  cm_tip="$1"; MERGE_REASON=""
  [ "$HAS_ORIGIN_MAIN" = "1" ] && [ "$FETCH_OK" = "1" ] && [ -n "$cm_tip" ] || return 1
  case "$cm_tip" in 0000000000000000000000000000000000000000) return 1 ;; esac
  if git -C "$REPO_ROOT" merge-base --is-ancestor "$cm_tip" refs/remotes/origin/main 2>/dev/null; then
    MERGE_REASON="tip is on origin/main"; return 0
  fi
  if [ -s "$PRS_FILE" ]; then
    cm_pr=$(awk -F '\t' -v t="$cm_tip" '$2 == t { print $3; exit }' "$PRS_FILE")
    if [ -n "$cm_pr" ]; then
      MERGE_REASON="PR #$cm_pr merged at this tip"; return 0
    fi
  fi
  return 1
}

owned_temp_entry_name() {
  case "$1" in
    appbook-dev-clean.?*) return 0 ;;
    appbook-chrome-*) case "${1#appbook-chrome-}" in ''|*[!0-9]*) return 1 ;; *) return 0 ;; esac ;;
  esac
  return 1
}

git_dirty_count() {
  gdc_out=$(git --no-optional-locks -c status.showUntrackedFiles=normal -C "$1" status --porcelain --ignore-submodules=none 2>/dev/null) || return 1
  printf '%s\n' "$gdc_out" | awk 'NF { n++ } END { print n + 0 }'
}

# ── Single-source-of-truth item judges (called by both plan and apply) ───────────────────────

set_keep() { VERDICT="KEEP"; VERDICT_REASON="$1"; return 1; }
set_stale() { VERDICT="STALE"; VERDICT_REASON="$1"; return 0; }

judge_worktree() {
  jw_wt="$1"; jw_exp_head="${2:-}"; jw_exp_br="${3:-}"
  [ "$WTS_OK" = "1" ] || { set_keep "worktree list unreadable"; return 1; }
  [ -d "$jw_wt" ] || { set_keep "already gone"; return 1; }
  jw_phys=$(phys_path "$jw_wt")
  jw_row=$(awk -F "$US" -v w="$jw_wt" '$1 == w { print; exit }' "$WTS_FILE")
  [ -n "$jw_row" ] || grep -qxF "$jw_phys" "$SEEN_WTS" 2>/dev/null || { set_keep "no longer a registered worktree"; return 1; }
  IFS="$US" read -r _ jw_head jw_br jw_main jw_locked _ <<EOF
$jw_row
EOF
  [ "$jw_main" = "1" ] && { set_keep "main checkout"; return 1; }
  jw_gd=$(git -C "$jw_wt" rev-parse --absolute-git-dir </dev/null 2>/dev/null || true)
  [ -n "$jw_gd" ] && [ -d "$jw_gd" ] || { set_keep "git metadata unreadable"; return 1; }
  jw_cd=$(git -C "$jw_wt" rev-parse --path-format=absolute --git-common-dir </dev/null 2>/dev/null || true)
  if [ -n "$jw_cd" ] && [ "$(phys_path "$jw_gd")" = "$(phys_path "$jw_cd")" ]; then set_keep "main checkout"; return 1; fi
  [ "$jw_locked" = "1" ] && { set_keep "worktree locked"; return 1; }
  while IFS= read -r jw_other; do
    if [ -n "$jw_other" ] && [ "$jw_other" != "$jw_phys" ] && path_contains "$jw_phys" "$jw_other"; then
      set_keep "contains another registered worktree"; return 1
    fi
  done < "$SEEN_WTS"
  if [ -e "$jw_gd/rebase-merge" ] || [ -e "$jw_gd/rebase-apply" ] \
    || [ -e "$jw_gd/BISECT_LOG" ] || [ -e "$jw_gd/MERGE_HEAD" ] \
    || [ -e "$jw_gd/CHERRY_PICK_HEAD" ] || [ -e "$jw_gd/REVERT_HEAD" ]; then
    set_keep "git operation in progress"; return 1
  fi
  if [ -n "$jw_exp_head" ]; then
    jw_ch=$(git -C "$jw_wt" rev-parse HEAD 2>/dev/null || true)
    [ -n "$jw_ch" ] || { set_keep "git metadata unreadable"; return 1; }
    [ "$jw_ch" = "$jw_exp_head" ] || { set_keep "HEAD changed since plan"; return 1; }
    jw_cb=$(git -C "$jw_wt" symbolic-ref --short -q HEAD 2>/dev/null || true)
    [ "$jw_cb" = "$jw_exp_br" ] || { set_keep "branch changed since plan"; return 1; }
    jw_head="$jw_ch"; jw_br="$jw_cb"
  fi
  [ "$AGENTS_OK" = "1" ] || { set_keep "live agents unknown"; return 1; }
  [ "$PS_OK" = "1" ] || { set_keep "process table unreadable"; return 1; }
  if jw_ag=$(live_agent_for "$(basename "$jw_wt")" "$jw_br"); then set_keep "live agent $jw_ag"; return 1; fi
  jw_dirty=$(git_dirty_count "$jw_wt") || { set_keep "status unreadable"; return 1; }
  if [ "$jw_dirty" -gt 0 ]; then
    if [ -n "$jw_exp_head" ]; then set_keep "uncommitted work since plan"
    elif [ "$jw_dirty" -eq 1 ]; then set_keep "1 uncommitted file"
    else set_keep "$jw_dirty uncommitted files"; fi
    return 1
  fi
  [ "$CWDS_OK" = "1" ] || { set_keep "process cwd table unreadable"; return 1; }
  [ "$OPEN_PATHS_OK" = "1" ] || { set_keep "open files unreadable"; return 1; }
  if jw_hit=$(any_process_hold_reason "$jw_phys"); then set_keep "active process $jw_hit"; return 1; fi
  if check_merged "$jw_head"; then
    jw_nf="$TMP_WORK/nested_git.txt"
    if ! find "$jw_phys" -mindepth 2 \( -name .git -o -name HEAD \) 2>/dev/null > "$jw_nf"; then
      set_keep "contents unreadable"; return 1
    fi
    while IFS= read -r jw_ne; do
      [ -n "$jw_ne" ] || continue
      case "$(basename "$jw_ne")" in
        .git) set_keep "contains another git checkout"; return 1 ;;
        HEAD)
          jw_nd=$(dirname "$jw_ne")
          if [ -f "$jw_ne" ] && [ -d "$jw_nd/objects" ] && [ -d "$jw_nd/refs" ]; then
            set_keep "contains another git checkout"; return 1
          fi
          ;;
      esac
    done < "$jw_nf"
    set_stale "$MERGE_REASON"; return 0
  fi
  if [ "$HAS_ORIGIN_MAIN" != "1" ]; then set_keep "origin/main not found"
  elif [ "$FETCH_OK" != "1" ]; then set_keep "merge status unknown"
  elif [ -n "$jw_br" ]; then set_keep "unmerged ($jw_br)"
  else set_keep "unmerged (detached HEAD)"; fi
  return 1
}

judge_branch() {
  jb_br="$1"; jb_exp="${2:-}"
  case "$jb_br" in main|master) set_keep "default branch"; return 1 ;; esac
  [ "$WTS_OK" = "1" ] || { set_keep "worktree list unreadable"; return 1; }
  jb_tip=$(git -C "$REPO_ROOT" rev-parse --verify "refs/heads/$jb_br" </dev/null 2>/dev/null) || { set_keep "already gone"; return 1; }
  if [ -n "$jb_exp" ]; then
    [ "$jb_tip" = "$jb_exp" ] || { set_keep "tip changed since plan"; return 1; }
    jb_wt=$(awk -F "$US" -v b="$jb_br" '$3 == b { print $1; exit }' "$WTS_FILE")
    [ -z "$jb_wt" ] || { set_keep "checked out in $jb_wt"; return 1; }
  fi
  if check_merged "$jb_tip"; then set_stale "$MERGE_REASON"; return 0; fi
  if [ "$HAS_ORIGIN_MAIN" != "1" ]; then set_keep "origin/main not found"
  elif [ "$FETCH_OK" != "1" ]; then set_keep "merge status unknown"
  else set_keep "unmerged"; fi
  return 1
}

judge_target() {
  jt_wt="$1"; jt_br="$2"; jt_main="$3"; jt_p="$jt_wt/target"
  [ "$WTS_OK" = "1" ] || { set_keep "worktree list unreadable"; return 1; }
  [ -d "$jt_p" ] || { set_keep "already gone"; return 1; }
  is_cargo_target_dir "$jt_p" || { set_keep "not a safe cargo target directory"; return 1; }
  [ "$AGENTS_OK" = "1" ] || { set_keep "live agents unknown"; return 1; }
  [ "$PS_OK" = "1" ] || { set_keep "process table unreadable"; return 1; }
  if jt_ag=$(live_agent_for "$(basename "$jt_wt")" "$jt_br"); then set_keep "live agent $jt_ag"; return 1; fi
  if [ "$jt_main" != "1" ]; then
    [ "$CWDS_OK" = "1" ] || { set_keep "process cwd table unreadable"; return 1; }
    jt_proc=$(proc_in_dir "$(phys_path "$jt_wt")")
    if [ -n "$jt_proc" ]; then set_keep "active process $jt_proc"; return 1; fi
  fi
  if jt_hold=$(cargo_target_hold_reason "$jt_p" "$jt_wt"); then
    case "$jt_hold" in *"unreadable") set_keep "$jt_hold" ;; *) set_keep "running cargo/rustc $jt_hold" ;; esac
    return 1
  fi
  if [ "$jt_main" = "1" ]; then set_stale "rebuildable cargo target/ (main checkout)"; else set_stale "rebuildable cargo target/"; fi
}

judge_chrome() {
  jc_e="$1"
  [ -e "$jc_e" ] || { set_keep "already gone"; return 1; }
  [ ! -L "$jc_e" ] || { set_keep "symlink"; return 1; }
  [ "$WTS_OK" = "1" ] || { set_keep "worktree list unreadable"; return 1; }
  [ "$CHROME_PINS_OK" = "1" ] || { set_keep "pinned Chrome version unknown"; return 1; }
  jc_ver=$(basename "$jc_e")
  if grep -qxF "$jc_ver" "$CHROME_PINS_FILE" 2>/dev/null; then
    set_keep "pinned Chrome version ($jc_ver)"; return 1
  fi
  if jc_hold=$(any_process_hold_reason "$jc_e"); then set_keep "Chrome process running or unreadable ($jc_hold)"; return 1; fi
  jc_pins=$(tr '\n' ',' < "$CHROME_PINS_FILE" | sed 's/,$//; s/,/, /g')
  set_stale "old Chrome for Testing build (pinned $jc_pins)"
}

judge_temp_entry() {
  jte_p="$1"; jte_re="${2:-0}"
  [ -e "$jte_p" ] || { set_keep "already gone"; return 1; }
  owned_temp_entry_name "$(basename "$jte_p")" || { set_keep "unexpected name"; return 1; }
  [ ! -L "$jte_p" ] || { set_keep "symlink temp entry"; return 1; }
  jte_m=$(newest_mtime "$jte_p"); [ "$jte_m" -gt 0 ] || { set_keep "age unreadable"; return 1; }
  if [ $(( $(date +%s) - jte_m )) -lt "$TMP_MIN_AGE" ]; then
    [ "$jte_re" = "1" ] && { set_keep "modified since plan"; return 1; }
    VERDICT="YOUNG"; VERDICT_REASON="younger than ${TMP_MIN_AGE}s"; return 1
  fi
  [ "$OPEN_PATHS_OK" = "1" ] || { set_keep "open files unreadable"; return 1; }
  if jte_h=$(any_process_hold_reason "$jte_p"); then set_keep "held by process ($jte_h)"; return 1; fi
  set_stale "old appbook temp entry"
}

judge_shared_target() {
  jst_p="$1"; jst_re="${2:-0}"
  [ "$WTS_OK" = "1" ] || { set_keep "worktree list unreadable"; return 1; }
  [ -e "$jst_p" ] || { set_keep "already gone"; return 1; }
  [ ! -L "$jst_p" ] || { set_keep "symlink"; return 1; }
  inside_registered_worktree "$jst_p" && { set_keep "inside registered worktree"; return 1; }
  inside_git_checkout_up_to "$jst_p" "$(dot_cache_dir)" && { set_keep "inside a git checkout"; return 1; }
  is_cargo_target_dir "$jst_p" || { set_keep "not a cargo target directory"; return 1; }
  jst_m=$(newest_mtime "$jst_p"); [ "$jst_m" -gt 0 ] || { set_keep "age unreadable"; return 1; }
  jst_age=$(( $(date +%s) - jst_m ))
  if [ "$jst_age" -lt "$TARGET_MIN_AGE" ]; then
    if [ "$jst_re" = "1" ]; then set_keep "modified since plan"
    else set_keep "shared cargo target younger than 7d (age $(fmt_age "$jst_age"), $(fmt_bytes "$(dir_bytes "$jst_p")"))"; fi
    return 1
  fi
  if jst_h=$(cargo_target_hold_reason "$jst_p"); then set_keep "shared cargo target held by process ($jst_h)"; return 1; fi
  set_stale "shared cargo target untouched for ${TARGET_MIN_AGE}s and rebuildable"
}

judge_lock() {
  jl_p="$1"; jl_exp="${2:-}"
  [ -e "$jl_p" ] || { set_keep "already gone"; return 1; }
  [ "$PS_OK" = "1" ] || { set_keep "process table unreadable"; return 1; }
  if [ -f "$jl_p/owner" ]; then jl_src="$jl_p/owner"
  elif [ -f "$jl_p/pid" ]; then jl_src="$jl_p/pid"
  elif [ -f "$jl_p" ]; then jl_src="$jl_p"
  else set_keep "no holder pid"; return 1; fi
  jl_pid=$(head -n 1 "$jl_src" 2>/dev/null | tr -d ' \t\r\n')
  case "$jl_pid" in ''|*[!0-9]*|0*) set_keep "unreadable holder pid"; return 1 ;; esac
  [ -n "$jl_exp" ] && [ "$jl_pid" != "$jl_exp" ] && { set_keep "holder pid changed"; return 1; }
  pid_alive "$jl_pid" && { set_keep "held by pid $jl_pid"; return 1; }
  JUDGE_LOCK_PID="$jl_pid"
  set_stale "holder pid $jl_pid is gone"
}

# ── Plan helpers (one function per kind) ─────────────────────────────────────────────────────

add_plan() {
  printf '%s%s%s%s%s%s%s%s%s%s%s%s%s%s%s\n' \
    "$1" "$US" "$2" "$US" "$3" "$US" "$4" "$US" "$5" "$US" "${6:-}" "$US" "${7:-}" "$US" "${8:-}" >> "$PLAN_FILE"
  printf 'STALE %s %s — %s (%s)\n' "$1" "$2" "$5" "$(fmt_bytes "$4")"
  PLAN_COUNT=$((PLAN_COUNT + 1))
  PLAN_BYTES=$(add_bytes "$PLAN_BYTES" "$4")
}

plan_worktrees() {
  if [ "$WTS_OK" != "1" ]; then printf 'KEEP worktrees worktree list unreadable\n'; return 0; fi
  has_fleet=0; command -v agent-fleet >/dev/null 2>&1 && has_fleet=1
  while IFS="$US" read -r wt head branch _ _ prunable; do
    [ -n "$wt" ] || continue
    if [ "$prunable" = "1" ] || [ ! -d "$wt" ]; then
      printf 'LEAVE worktree %s — registration folder is missing\n' "$wt"
      if [ -n "$branch" ]; then
        printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"
        printf '%s\n' "$branch" >> "$MISSING_WT_BRANCHES"
      fi
      continue
    fi
    if judge_worktree "$wt" "" ""; then
      wt_phys=$(phys_path "$wt"); bytes=$(dir_bytes "$wt")
      if [ "$has_fleet" -eq 1 ]; then
        add_plan "worktree" "$wt" "$wt_phys" "$bytes" "$VERDICT_REASON" "$head" "$branch"
        printf '%s\n' "$wt_phys" >> "$STALE_WTS"
        if [ -n "$branch" ] && [ "$branch" != "main" ] && [ "$branch" != "master" ]; then
          printf '%s%s%s\n' "$branch" "$US" "$wt_phys" >> "$STALE_WT_BRANCHES"
        fi
      else
        printf 'LEAVE worktree %s — %s; agent-fleet not found (%s)\n' "$wt" "$VERDICT_REASON" "$(fmt_bytes "$bytes")"
        if [ -n "$branch" ]; then printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"; fi
      fi
    else
      printf 'KEEP %s %s\n' "$wt" "$VERDICT_REASON"
      if [ -n "$branch" ]; then printf '%s\n' "$branch" >> "$KEPT_WT_BRANCHES"; fi
    fi
  done < "$WTS_FILE"

  [ -n "$HERDR_DIR" ] && [ -d "$HERDR_DIR" ] || return 0
  for d in "$HERDR_DIR"/*; do
    [ -d "$d" ] || continue
    grep -qxF "$(phys_path "$d")" "$SEEN_WTS" 2>/dev/null && continue
    printf 'LEAVE %s — unregistered folder under worktrees root (%s)\n' "$d" "$(fmt_bytes "$(dir_bytes "$d")")"
  done
}

plan_branches() {
  bf="$TMP_WORK/branches.tsv"
  git -C "$REPO_ROOT" for-each-ref --format='%(refname:lstrip=2)%1f%(objectname)' refs/heads > "$bf" 2>/dev/null || : > "$bf"
  while IFS="$US" read -r br tip; do
    [ -n "$br" ] || continue
    case "$br" in main|master) continue ;; esac
    if grep -qxF "$br" "$MISSING_WT_BRANCHES" 2>/dev/null; then
      printf 'KEEP branch %s worktree registration folder is missing\n' "$br"
      continue
    fi
    grep -qxF "$br" "$KEPT_WT_BRANCHES" 2>/dev/null && continue
    if judge_branch "$br" ""; then
      wt_tied=$(awk -F "$US" -v b="$br" '$1 == b { print $2; exit }' "$STALE_WT_BRANCHES")
      if [ -n "$wt_tied" ]; then add_plan "branch" "$br" "$wt_tied" "0" "$VERDICT_REASON; worktree retired" "$tip"
      else add_plan "branch" "$br" "" "0" "$VERDICT_REASON" "$tip"; fi
    elif [ "$WTS_OK" != "1" ] || [ "$HAS_ORIGIN_MAIN" = "1" ]; then
      printf 'KEEP branch %s %s\n' "$br" "$VERDICT_REASON"
    fi
  done < "$bf"
}

plan_targets() {
  if [ "$WTS_OK" != "1" ]; then printf 'KEEP targets worktree list unreadable\n'; return 0; fi
  while IFS="$US" read -r wt _ branch is_main _ prunable; do
    [ -n "$wt" ] && [ "$prunable" != "1" ] && [ -d "$wt/target" ] || continue
    grep -qxF "$(phys_path "$wt")" "$STALE_WTS" 2>/dev/null && continue
    if judge_target "$wt" "$branch" "$is_main"; then
      add_plan "target" "$wt/target" "" "$(dir_bytes "$wt/target")" "$VERDICT_REASON" "$wt" "$branch" "$is_main"
    else printf 'KEEP %s/target %s\n' "$wt" "$VERDICT_REASON"; fi
  done < "$WTS_FILE"
}

plan_chrome() {
  cdir=$(chrome_cache_dir); [ -d "$cdir" ] || return 0
  if [ "$WTS_OK" != "1" ]; then printf 'KEEP %s worktree list unreadable\n' "$cdir"; return 0; fi
  if [ "$CHROME_PINS_OK" != "1" ]; then printf 'KEEP %s pinned Chrome version unknown\n' "$cdir"; return 0; fi
  for entry in "$cdir"/*; do
    [ -e "$entry" ] || continue
    if judge_chrome "$entry"; then add_plan "chrome" "$entry" "" "$(dir_bytes "$entry")" "$VERDICT_REASON"
    else printf 'KEEP %s %s\n' "$entry" "$VERDICT_REASON"; fi
  done
}

# Processes are NEVER stopped. Only leftovers whose cwd lies under a gone worktree are named.
plan_processes() {
  [ -n "$HERDR_DIR" ] || return 0
  if [ "$PS_OK" != "1" ] || [ "$CWDS_OK" != "1" ]; then printf 'KEEP ghost-processes process or cwd table unreadable\n'; return 0; fi
  groot=$(phys_path "$HERDR_DIR")
  gcand="$TMP_WORK/ghost_cwds.tsv"
  awk -F '\t' -v root="$groot" '
    index($4, root "/") == 1 { rest = substr($4, length(root) + 2); split(rest, p, "/"); if (p[1] != "") printf "%s\t%s\t%s\n", $1, $3, p[1] }
  ' "$CWDS_FILE" > "$gcand"
  while IFS="$(printf '\t')" read -r pid comm gname; do
    [ -n "$pid" ] || continue
    gtree="$groot/$gname"
    grep -qxF "$(phys_path "$gtree")" "$SEEN_WTS" 2>/dev/null && continue
    [ -e "$gtree" ] && continue
    pid_alive "$pid" || continue
    if [ "$AGENTS_OK" = "1" ] && ag=$(live_agent_for "$gname" ""); then
      printf 'KEEP process %s live agent %s\n' "$pid" "$ag"
      continue
    fi
    elapsed=$(awk -F '\t' -v p="$pid" '$1 == p { print $3; exit }' "$PS_FILE")
    age=$(elapsed_seconds "$elapsed")
    printf 'LEAVE process %s (%s) age %s — cwd belongs to removed worktree %s\n' "$pid" "${comm:-unknown}" "$(fmt_age "$age")" "$gtree"
  done < "$gcand"
}

plan_temp_entries() {
  troots="$TMP_WORK/tmp_roots.txt"; : > "$troots"
  if [ -n "$TEST_ROOT" ]; then printf '%s/tmp\n' "$TEST_ROOT" >> "$troots"
  else
    printf '/tmp\n' >> "$troots"
    if [ -n "${TMPDIR:-}" ]; then
      etmp=${TMPDIR%/}; [ -n "$etmp" ] || etmp="/"
      if [ -d "$etmp" ] && [ "$(phys_path "$etmp")" != "$(phys_path /tmp)" ]; then printf '%s\n' "$etmp" >> "$troots"; fi
    fi
  fi
  tidx=0
  while IFS= read -r troot; do
    [ -n "$troot" ] && [ -d "$troot" ] || continue
    tidx=$((tidx + 1)); tsweep="$TMP_WORK/tmp_sweep_${tidx}.txt"; : > "$tsweep"; : > "$tsweep.sizes"
    ycount=0; ybytes=0; scount=0; sbytes=0
    for entry in "$troot"/appbook-chrome-* "$troot"/appbook-dev-clean.*; do
      [ -e "$entry" ] || [ -L "$entry" ] || continue
      [ "$(phys_path "$entry")" != "$TMP_WORK_PHYS" ] || continue
      owned_temp_entry_name "$(basename "$entry")" || continue
      if judge_temp_entry "$entry" 0; then
        vb=$(dir_bytes "$entry")
        printf '%s\n' "$entry" >> "$tsweep"; printf '%s\t%s\n' "$vb" "$entry" >> "$tsweep.sizes"
        scount=$((scount + 1)); sbytes=$(add_bytes "$sbytes" "$vb")
      elif [ "$VERDICT" = "YOUNG" ]; then
        ycount=$((ycount + 1)); ybytes=$(add_bytes "$ybytes" "$(dir_bytes "$entry")")
      else printf 'KEEP %s %s\n' "$entry" "$VERDICT_REASON"; fi
    done
    if [ "$ycount" -gt 0 ]; then
      yw="entries"; [ "$ycount" -eq 1 ] && yw="entry"
      printf 'KEEP %s %s young appbook temp %s younger than %ss (%s)\n' "$troot" "$ycount" "$yw" "$TMP_MIN_AGE" "$(fmt_bytes "$ybytes")"
    fi
    if [ "$scount" -gt 0 ]; then
      if [ "$scount" -eq 1 ]; then tr="1 appbook temp entry untouched for ${TMP_MIN_AGE}s; no process holds it"
      else tr="$scount appbook temp entries untouched for ${TMP_MIN_AGE}s; no process holds them"; fi
      add_plan "temp-group" "$troot" "$tsweep" "$sbytes" "$tr"
    fi
  done < "$troots"
}

plan_shared_targets() {
  SHARED_TARGETS_SEEN="$TMP_WORK/shared_targets_outer.txt"; raw_sdirs="$TMP_WORK/shared_target_dirs.raw"
  bases="$TMP_WORK/shared_target_bases.txt"; seen_symlinks="$TMP_WORK/shared_target_symlinks.txt"
  : > "$SHARED_TARGETS_SEEN"; : > "$raw_sdirs"; : > "$bases"; : > "$seen_symlinks"
  if [ "$WTS_OK" != "1" ]; then printf 'KEEP shared-targets worktree list unreadable\n'; return 0; fi
  dc=$(dot_cache_dir); [ -d "$dc" ] && [ ! -L "$dc" ] || return 0
  for d in "$dc/appbook-target" "$dc/appbook/target" "$dc/cargo-targets/appbook" "$dc"/*appbook*target* "$dc"/*target*appbook*; do
    [ -e "$d" ] || [ -L "$d" ] || continue
    d_parent=$(dirname "$d")
    if [ -L "$d" ] || [ -L "$d_parent" ]; then
      if ! grep -qxF "$d" "$seen_symlinks" 2>/dev/null; then
        printf '%s\n' "$d" >> "$seen_symlinks"
        printf 'KEEP %s symlink shared-target root\n' "$d"
      fi
      continue
    fi
    [ -d "$d" ] || continue
    printf '%s\n' "$d" >> "$bases"
  done
  [ -s "$bases" ] || return 0
  sort -u "$bases" > "$bases.s" && mv "$bases.s" "$bases"
  while IFS= read -r base; do
    [ -n "$base" ] && [ -d "$base" ] && [ ! -L "$base" ] || continue
    inside_registered_worktree "$base" && continue
    if inside_git_checkout_up_to "$base" "$dc"; then printf 'KEEP %s inside a git checkout\n' "$base"; continue; fi
    if is_cargo_target_dir "$base"; then phys_path "$base" >> "$raw_sdirs"; continue; fi
    for c1 in "$base"/*; do
      [ -d "$c1" ] && [ ! -L "$c1" ] || continue
      inside_registered_worktree "$c1" && continue
      if inside_git_checkout_up_to "$c1" "$dc"; then printf 'KEEP %s inside a git checkout\n' "$c1"; continue; fi
      if is_cargo_target_dir "$c1"; then phys_path "$c1" >> "$raw_sdirs"; continue; fi
      for c2 in "$c1"/*; do
        [ -d "$c2" ] && [ ! -L "$c2" ] || continue
        inside_registered_worktree "$c2" && continue
        if inside_git_checkout_up_to "$c2" "$dc"; then printf 'KEEP %s inside a git checkout\n' "$c2"; continue; fi
        if is_cargo_target_dir "$c2"; then phys_path "$c2" >> "$raw_sdirs"; fi
      done
    done
  done < "$bases"
  [ -s "$raw_sdirs" ] || return 0
  # Keep only the outermost cargo target directory so nested folders are never counted twice.
  sort -u "$raw_sdirs" | awk '
    {
      nested = 0
      for (i = 1; i <= n; i++) {
        if (index($0, kept[i] "/") == 1) { nested = 1; break }
      }
      if (!nested) { kept[++n] = $0; print }
    }
  ' > "$SHARED_TARGETS_SEEN"
  while IFS= read -r tdir; do
    [ -n "$tdir" ] || continue
    if judge_shared_target "$tdir" 0; then add_plan "shared-target" "$tdir" "" "$(dir_bytes "$tdir")" "$VERDICT_REASON"
    else printf 'KEEP %s %s\n' "$tdir" "$VERDICT_REASON"; fi
  done < "$SHARED_TARGETS_SEEN"
}

# Hand-made appbook-* cache entries and unowned gate-tmp entries are only named, never deleted.
plan_named_cache_and_gate() {
  dc=$(dot_cache_dir)
  if [ -d "$dc" ]; then
    for entry in "$dc"/appbook-*; do
      [ -e "$entry" ] || [ -L "$entry" ] || continue
      ephys=$(phys_path "$entry")
      grep -qxF "$ephys" "$SEEN_WTS" 2>/dev/null && continue
      is_st=0
      while IFS= read -r st; do
        if [ -n "$st" ] && path_contains "$st" "$ephys"; then is_st=1; break; fi
      done < "$SHARED_TARGETS_SEEN"
      [ "$is_st" -eq 0 ] || continue
      printf 'LEAVE %s — appbook cache entry (%s)\n' "$entry" "$(fmt_bytes "$(dir_bytes "$entry")")"
    done
  fi

  gbase=$(gate_tmp_base); gbase=${gbase%/}
  [ -d "$gbase" ] || return 0
  for entry in "$gbase"/*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    grep -qxF "$(phys_path "$entry")" "$SEEN_WTS" 2>/dev/null && continue
    printf 'LEAVE %s — gate-tmp entry (%s)\n' "$entry" "$(fmt_bytes "$(dir_bytes "$entry")")"
  done
}

plan_remote_refs() {
  [ -n "$origin_url" ] || return 0
  if [ "$FETCH_OK" != "1" ]; then
    if [ -n "$FETCH_ERR" ]; then printf 'KEEP remote-tracking refs fetch failed: %s\n' "$FETCH_ERR"
    else printf 'KEEP remote-tracking refs fetch failed\n'; fi
    if [ "$PRUNE_PROBE_OK" = "1" ] && [ -s "$REMOTE_REFS_FILE" ]; then
      while IFS= read -r ref; do
        case "$ref" in origin/*) printf 'LEAVE remote-ref %s — would prune on origin (fetch failed)\n' "$ref" ;; esac
      done < "$REMOTE_REFS_FILE"
    fi
    return 0
  fi
  [ "$PRUNE_PROBE_OK" = "1" ] || { printf 'KEEP remote-tracking refs origin unreachable\n'; return 0; }
  while IFS= read -r ref; do
    case "$ref" in origin/*) ;; *) continue ;; esac
    if rr_tip=$(git -C "$REPO_ROOT" rev-parse --verify "refs/remotes/$ref" </dev/null 2>/dev/null); then
      if check_merged "$rr_tip"; then
        add_plan "remote-ref" "$ref" "" "0" "no longer exists on origin"
      else
        rr_short=$(git -C "$REPO_ROOT" rev-parse --short "refs/remotes/$ref" </dev/null 2>/dev/null || printf '%s\n' "$rr_tip")
        add_plan "remote-ref" "$ref" "" "0" "no longer exists on origin; unmerged, last seen at $rr_short"
      fi
    fi
  done < "$REMOTE_REFS_FILE"
}

plan_locks() {
  lfile="$TMP_WORK/locks.txt"; : > "$lfile"
  if [ -n "$TEST_ROOT" ] && [ -d "$TEST_ROOT/locks" ]; then
    for lk in "$TEST_ROOT/locks"/*.lock; do if [ -e "$lk" ]; then printf '%s\n' "$lk" >> "$lfile"; fi; done
  fi
  for lbase in "$(os_cache_dir)/appbook" "$(dot_cache_dir)/appbook"; do
    if [ -d "$lbase" ]; then
      for lk in "$lbase"/*.lock; do if [ -e "$lk" ]; then printf '%s\n' "$lk" >> "$lfile"; fi; done
    fi
  done
  if [ -z "$TEST_ROOT" ]; then
    tbase="${TMPDIR:-/tmp}"; tbase="${tbase%/}"
    for lk in "$tbase"/appbook*.lock; do if [ -e "$lk" ]; then printf '%s\n' "$lk" >> "$lfile"; fi; done
  fi
  [ -s "$lfile" ] || return 0
  sort -u "$lfile" > "$lfile.s" && mv "$lfile.s" "$lfile"
  while IFS= read -r lk; do
    [ -n "$lk" ] || continue
    if judge_lock "$lk" ""; then add_plan "lock" "$lk" "" "$(dir_bytes "$lk")" "$VERDICT_REASON" "$JUDGE_LOCK_PID"
    else printf 'KEEP %s %s\n' "$lk" "$VERDICT_REASON"; fi
  done < "$lfile"
}

# ── Apply (re-runs the same judge right before every removal) ────────────────────────────────

recheck_keep() { printf 'KEEP %s %s recheck: %s\n' "$1" "$2" "$3"; }

apply_plan() {
  collect_git_snapshot "$TMP_WORK/apply-state"
  RETIRED_WTS="$TMP_WORK/retired_wts.txt"; : > "$RETIRED_WTS"
  OK=0; FAIL=0; FREED_BYTES=0

  exec 3< "$PLAN_FILE"
  while IFS="$US" read -r kind target extra bytes _ meta1 meta2 meta3 <&3; do
    [ -n "$kind" ] || continue
    case "$kind" in
      worktree)
        refresh_worktrees
        collect_runtime_snapshot
        if judge_worktree "$target" "$meta1" "$meta2"; then
          if command -v agent-fleet >/dev/null 2>&1; then
            wt_out_file="$TMP_WORK/retire.out"
            wt_rc=0
            agent-fleet retire --worktree "$target" </dev/null >"$wt_out_file" 2>&1 || wt_rc=$?
            wt_last=$(awk 'NF { last = $0 } END { print last }' "$wt_out_file" 2>/dev/null || true)
            if [ ! -e "$target" ]; then
              OK=$((OK + 1)); FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
              printf '%s\n' "$extra" >> "$RETIRED_WTS"
              if [ "$wt_rc" -eq 0 ]; then
                printf 'REMOVED worktree %s (%s)\n' "$target" "$(fmt_bytes "$bytes")"
              else
                printf 'REMOVED worktree %s (%s) — retire said: %s\n' "$target" "$(fmt_bytes "$bytes")" "${wt_last:-exit $wt_rc}"
              fi
            elif [ "$wt_rc" -eq 0 ]; then
              recheck_keep "$kind" "$target" "${wt_last:-retire exited 0 but folder still exists}"
            else
              recheck_keep "$kind" "$target" "${wt_last:-retire refused}"
            fi
          else
            recheck_keep "$kind" "$target" "agent-fleet not found"
          fi
        else recheck_keep "$kind" "$target" "$VERDICT_REASON"; fi
        ;;
      branch)
        refresh_worktrees
        if judge_branch "$target" "$meta1"; then
          if berr=$(git -C "$REPO_ROOT" branch -D "$target" </dev/null 2>&1); then
            OK=$((OK + 1)); printf 'REMOVED branch %s (0 B)\n' "$target"
          else
            case "$berr" in
              *"used by worktree"*|*"checked out at"*)
                recheck_keep "$kind" "$target" "branch in use" ;;
              *) FAIL=$((FAIL + 1)); printf 'FAILED branch %s\n' "$target" >&2 ;;
            esac
          fi
        elif [ "$VERDICT_REASON" = "already gone" ] && [ -n "$extra" ] && grep -qxF "$extra" "$RETIRED_WTS" 2>/dev/null; then
          OK=$((OK + 1)); printf 'REMOVED branch %s (0 B) — already removed with worktree\n' "$target"
        else recheck_keep "$kind" "$target" "$VERDICT_REASON"; fi
        ;;
      temp-group)
        collect_runtime_snapshot
        gfail=0; grem=0; gfreed=0
        while IFS= read -r victim; do
          [ -n "$victim" ] || continue
          case "$victim" in "$target"/*) ;; *) gfail=1; printf 'FAILED %s %s (outside root)\n' "$kind" "$victim" >&2; continue ;; esac
          if ! judge_temp_entry "$victim" 1; then recheck_keep "$kind" "$victim" "$VERDICT_REASON"; continue; fi
          vb=$(dir_bytes "$victim")
          if rm -rf -- "$victim" 2>/dev/null && [ ! -e "$victim" ]; then grem=$((grem + 1)); gfreed=$(add_bytes "$gfreed" "$vb")
          else gfail=1; printf 'FAILED %s %s\n' "$kind" "$victim" >&2; fi
        done < "$extra"
        if [ "$grem" -gt 0 ]; then
          OK=$((OK + 1)); FREED_BYTES=$(add_bytes "$FREED_BYTES" "$gfreed")
          printf 'REMOVED %s %s (%s)\n' "$kind" "$target" "$(fmt_bytes "$gfreed")"
        fi
        if [ "$gfail" -gt 0 ]; then FAIL=$((FAIL + 1)); fi
        ;;
      remote-ref)
        if [ "$FETCH_OK" != "1" ]; then recheck_keep "$kind" "$target" "fetch failed"
        elif [ "$PRUNE_PROBE_OK" != "1" ]; then recheck_keep "$kind" "$target" "origin unreachable"
        elif ! git -C "$REPO_ROOT" show-ref --verify --quiet "refs/remotes/$target" </dev/null 2>/dev/null; then
          recheck_keep "$kind" "$target" "already gone"
        elif ! grep -qxF "$target" "$REMOTE_REFS_FILE" 2>/dev/null; then
          recheck_keep "$kind" "$target" "upstream ref returned"
        elif git -C "$REPO_ROOT" branch -d -r "$target" </dev/null >/dev/null 2>&1; then
          OK=$((OK + 1)); printf 'REMOVED remote-ref %s (0 B)\n' "$target"
        else
          FAIL=$((FAIL + 1)); printf 'FAILED remote-ref %s\n' "$target" >&2
        fi
        ;;
      target|chrome|lock|shared-target)
        refresh_worktrees
        collect_runtime_snapshot
        case "$kind" in
          target)        judge_target "$meta1" "$meta2" "$meta3" && ok_s=1 || ok_s=0 ;;
          chrome)        judge_chrome "$target" && ok_s=1 || ok_s=0 ;;
          lock)          judge_lock "$target" "$meta1" && ok_s=1 || ok_s=0 ;;
          shared-target) judge_shared_target "$target" 1 && ok_s=1 || ok_s=0 ;;
        esac
        [ "$ok_s" = "1" ] || { recheck_keep "$kind" "$target" "$VERDICT_REASON"; continue; }
        if rm -rf -- "$target" 2>/dev/null && [ ! -e "$target" ]; then
          OK=$((OK + 1)); FREED_BYTES=$(add_bytes "$FREED_BYTES" "$bytes")
          printf 'REMOVED %s %s (%s)\n' "$kind" "$target" "$(fmt_bytes "$bytes")"
        else FAIL=$((FAIL + 1)); printf 'FAILED %s %s\n' "$kind" "$target" >&2; fi
        ;;
    esac
  done
  exec 3<&-

  printf 'Freed: %s/%s %s, %s (%s bytes)\n' "$OK" "$PLAN_COUNT" "$act_word" "$(fmt_bytes "$FREED_BYTES")" "$FREED_BYTES"
  [ "$FAIL" -eq 0 ]
}

cmd_clean() {
  APPLY=0
  while [ $# -gt 0 ]; do
    case "$1" in --yes) APPLY=1 ;; -h|--help) usage; exit 0 ;; *) die "unknown option for clean: $1 (try ./dev help)" ;; esac
    shift
  done

  REPO_ROOT=$(resolve_repo_root)
  check_sandbox_guard
  origin_url=$(git -C "$REPO_ROOT" remote get-url origin </dev/null 2>/dev/null || true)
  slug=$(url_slug "$origin_url")
  if [ -z "$TEST_ROOT" ]; then
    case "$slug" in
      */appbook) ;;
      *)
        if [ -z "$origin_url" ]; then
          refuse_clean "origin remote is missing or unreadable (expected */appbook)"
        elif [ -n "$slug" ]; then
          refuse_clean "origin remote ($slug) is not an */appbook repository"
        else
          refuse_clean "origin remote slug is not an */appbook repository"
        fi
        ;;
    esac
  fi

  tw_base=${TMPDIR:-/tmp}; [ "$tw_base" = "/" ] || tw_base=${tw_base%/}
  TMP_WORK=$(mktemp -d "${tw_base}/appbook-dev-clean.XXXXXX")
  TMP_WORK_PHYS=$(phys_path "$TMP_WORK")
  trap 'rm -rf "$TMP_WORK"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  PLAN_FILE="$TMP_WORK/plan.tsv"; STALE_WTS="$TMP_WORK/stale_wts.txt"
  KEPT_WT_BRANCHES="$TMP_WORK/kept_branches.txt"; MISSING_WT_BRANCHES="$TMP_WORK/missing_branches.txt"
  STALE_WT_BRANCHES="$TMP_WORK/stale_branches.tsv"
  : > "$PLAN_FILE"; : > "$STALE_WTS"; : > "$KEPT_WT_BRANCHES"; : > "$MISSING_WT_BRANCHES"; : > "$STALE_WT_BRANCHES"
  PLAN_COUNT=0; PLAN_BYTES=0

  HERDR_DIR=$(worktrees_root)

  collect_snapshot "$TMP_WORK/plan-state"
  if [ -n "$slug" ] && [ "$GH_OK" != "1" ]; then printf 'KEEP merged-pull-request lookup unknown\n'; fi

  plan_worktrees; plan_branches; plan_targets; plan_chrome; plan_processes
  plan_temp_entries; plan_shared_targets; plan_named_cache_and_gate
  plan_remote_refs; plan_locks

  if [ "$PLAN_COUNT" -eq 0 ]; then printf 'Nothing stale (0 B).\n'; return 0; fi
  act_word="actions"; if [ "$PLAN_COUNT" -eq 1 ]; then act_word="action"; fi

  if [ "$APPLY" -eq 0 ]; then
    if [ -t 0 ] && [ -t 1 ]; then
      printf 'Apply %s %s, %s (%s bytes)? [y/N] ' "$PLAN_COUNT" "$act_word" "$(fmt_bytes "$PLAN_BYTES")" "$PLAN_BYTES"
      answer=""; read -r answer || answer=""
      case "$answer" in
        y|Y|yes|YES|Yes) APPLY=1 ;;
        *) printf 'Not applied; run ./dev clean --yes to apply without asking\n'; return 0 ;;
      esac
    else
      printf 'Total: %s %s, %s (%s bytes) — dry run; run ./dev clean --yes to apply\n' \
        "$PLAN_COUNT" "$act_word" "$(fmt_bytes "$PLAN_BYTES")" "$PLAN_BYTES"
      return 0
    fi
  fi

  apply_plan
}

# Print only leftovers that are not inside, and do not belong to, any existing worktree.
# The detailed KEEP/STALE noise of the planners is irrelevant here; PLAN_FILE is their contract.
emit_left_plan() {
  while IFS="$US" read -r kind target extra bytes _ meta1 meta2 meta3; do
    [ -n "$kind" ] || continue
    case "$kind" in
      chrome|lock|shared-target)
        case "$bytes" in ''|*[!0-9]*) bytes=- ;; esac
        if [ -e "$target" ]; then printf '%s %s\n' "$bytes" "$target"; fi
        ;;
      temp-group)
        while IFS="$(printf '\t')" read -r vb victim; do
          [ -n "$victim" ] || continue
          case "$vb" in ''|*[!0-9]*) vb=- ;; esac
          if [ -e "$victim" ]; then printf '%s %s\n' "$vb" "$victim"; fi
        done < "$extra.sizes"
        ;;
    esac
  done < "$PLAN_FILE" | awk '!seen[$0]++'
}

left_tmp_root_has_candidates() {
  [ -d "$1" ] || return 1
  for lt_entry in "$1"/appbook-chrome-* "$1"/appbook-dev-clean.*; do
    [ -e "$lt_entry" ] || [ -L "$lt_entry" ] || continue
    return 0
  done
  return 1
}

left_has_candidates() {
  lh_cdir=$(chrome_cache_dir)
  if [ -d "$lh_cdir" ]; then
    for lh_entry in "$lh_cdir"/*; do
      [ -e "$lh_entry" ] || [ -L "$lh_entry" ] || continue
      return 0
    done
  fi

  if [ -n "$TEST_ROOT" ]; then
    left_tmp_root_has_candidates "$TEST_ROOT/tmp" && return 0
  else
    left_tmp_root_has_candidates /tmp && return 0
    if [ -n "${TMPDIR:-}" ]; then
      lh_etmp=${TMPDIR%/}; [ -n "$lh_etmp" ] || lh_etmp="/"
      if [ -d "$lh_etmp" ] && [ "$(phys_path "$lh_etmp")" != "$(phys_path /tmp)" ]; then
        left_tmp_root_has_candidates "$lh_etmp" && return 0
      fi
    fi
  fi

  lh_dc=$(dot_cache_dir)
  if [ -d "$lh_dc" ]; then
    for lh_entry in "$lh_dc/appbook-target" "$lh_dc/appbook/target" "$lh_dc/cargo-targets/appbook" "$lh_dc"/*appbook*target* "$lh_dc"/*target*appbook*; do
      [ -e "$lh_entry" ] || [ -L "$lh_entry" ] || continue
      return 0
    done
  fi
  if [ -n "$TEST_ROOT" ] && [ -d "$TEST_ROOT/locks" ]; then
    for lh_entry in "$TEST_ROOT/locks"/*.lock; do
      [ -e "$lh_entry" ] || [ -L "$lh_entry" ] || continue
      return 0
    done
  fi
  for lh_base in "$(os_cache_dir)/appbook" "$(dot_cache_dir)/appbook"; do
    if [ -d "$lh_base" ]; then
      for lh_entry in "$lh_base"/*.lock; do
        [ -e "$lh_entry" ] || [ -L "$lh_entry" ] || continue
        return 0
      done
    fi
  done
  if [ -z "$TEST_ROOT" ]; then
    lh_tbase=${TMPDIR:-/tmp}; lh_tbase=${lh_tbase%/}
    for lh_entry in "$lh_tbase"/appbook*.lock; do
      [ -e "$lh_entry" ] || [ -L "$lh_entry" ] || continue
      return 0
    done
  fi
  return 1
}

# `ls` is the read-only counterpart of `clean`: same ownership rules, no fetch, no deletion.
# It reports the global caches and temporary files clean can reclaim. Worktree-local targets,
# branches and worktrees themselves are outside the fleet's left-behind contract.
cmd_ls() {
  case "${1:-}" in
    "") ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option for ls: $1 (try ./dev help)" ;;
  esac

  REPO_ROOT=$(resolve_repo_root)
  check_sandbox_guard
  left_has_candidates || exit 0

  tw_base=${TMPDIR:-/tmp}; [ "$tw_base" = "/" ] || tw_base=${tw_base%/}
  TMP_WORK=$(mktemp -d "${tw_base}/appbook-dev-clean.XXXXXX")
  TMP_WORK_PHYS=$(phys_path "$TMP_WORK")
  trap 'rm -rf "$TMP_WORK"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  PLAN_FILE="$TMP_WORK/plan.tsv"
  : > "$PLAN_FILE"
  PLAN_COUNT=0; PLAN_BYTES=0

  SNAP_DIR="$TMP_WORK/left-state"; mkdir -p "$SNAP_DIR"
  PS_FILE="$SNAP_DIR/ps.tsv"; CWDS_FILE="$SNAP_DIR/cwds.tsv"; AGENTS_FILE="$SNAP_DIR/agents.txt"
  WTS_FILE="$SNAP_DIR/worktrees.tsv"; SEEN_WTS="$SNAP_DIR/seen_wts.txt"
  OPEN_PATHS="$SNAP_DIR/open_paths.txt"; ENV_TARGETS_FILE="$SNAP_DIR/cargo_target_envs.tsv"
  CHROME_PINS_FILE="$SNAP_DIR/chrome_pins.txt"
  : > "$SEEN_WTS"; : > "$CHROME_PINS_FILE"

  collect_worktrees "$WTS_FILE"
  refresh_worktrees
  LSOF_FILE="$SNAP_DIR/lsof.raw"; LSOF_OK=0
  if ! procfs_available && run_lsof_to_file "$LSOF_FILE" -nP -Fpfn; then LSOF_OK=1; fi
  CWDS_OK=0; OPEN_PATHS_OK=0
  collect_ps "$PS_FILE"
  if [ "$PS_OK" = "1" ]; then
    collect_proc_cwds "$CWDS_FILE" "$PS_FILE"
    collect_open_paths "$OPEN_PATHS"
    collect_cargo_target_envs "$ENV_TARGETS_FILE"
  fi

  ls_bad=""
  [ "$WTS_OK" = "1" ] || ls_bad="worktree list unreadable"
  [ "$PS_OK" = "1" ] || ls_bad="${ls_bad:+$ls_bad; }process table unreadable"
  [ "$CWDS_OK" = "1" ] || ls_bad="${ls_bad:+$ls_bad; }process cwd table unreadable"
  [ "$OPEN_PATHS_OK" = "1" ] || ls_bad="${ls_bad:+$ls_bad; }open files unreadable"
  if [ -d "$(chrome_cache_dir)" ] && [ "$CHROME_PINS_OK" != "1" ]; then
    ls_bad="${ls_bad:+$ls_bad; }pinned Chrome version unknown"
  fi
  if [ -n "$ls_bad" ]; then printf 'dev ls: cannot prove leftovers: %s\n' "$ls_bad" >&2; exit 1; fi

  (plan_chrome; plan_temp_entries; plan_shared_targets; plan_locks) >/dev/null
  emit_left_plan
}

case "${1:-}" in
  ""|help|-h|--help) usage; exit 0 ;;
  clean) shift; cmd_clean "$@" ;;
  ls) shift; cmd_ls "$@" ;;
  *) usage >&2; exit 2 ;;
esac
