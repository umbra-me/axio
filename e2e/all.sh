#!/bin/sh
# Terminal checks: drives one axio binary in pseudo-terminals against local
# stub servers (no model is called) and prints failures and a count.
#   sh e2e/all.sh target/release/axio
# The binary must be named axio: axio-<name> would select a profile.
set -u
D=$(cd "$(dirname "$0")" && pwd)

# Older macOS has no timeout(1); without this every check exits 127.
if ! command -v timeout >/dev/null 2>&1; then
  timeout() {
    python3 -c '
import subprocess, sys
try:
    sys.exit(subprocess.run(sys.argv[2:], timeout=float(sys.argv[1])).returncode)
except subprocess.TimeoutExpired:
    sys.exit(124)
' "$@"
  }
fi

# One script: `all.sh --one <n> <seconds> <name>`, started by xargs below
# with B, P and T exported. Results go to $T/r.<n>, output on failure to
# $T/e.<n>, and the time taken to $T/s.<n>.
check() {
  n=$1 seconds=$2 name=$3
  CASE=$T/case.$n
  set --
  if [ "$name" = ask_check ]; then set -- "$P"; fi
  start=$(date +%s)
  if timeout "$seconds" python3 "$D/$name.py" "$B" "$(mktemp -d "$T/h.XXXXXX")" "$@" > "$CASE" 2>&1; then
    case $name in
      progress) sed -i.bak '/fast toggled/d; /\/model shows both/d' "$CASE" ;;
      fkey) sed -i.bak '/F5/!d' "$CASE" ;;
    esac
    if [ "$name" = modules_check ]; then
      if grep -Fq "minimal tools: ['Read', 'Write', 'Edit', 'Bash']" "$CASE"; then
        echo "PASS modules"
      else
        echo "FAIL modules"
      fi
    else
      grep -E '^(PASS|FAIL)' "$CASE"
      if ! grep -q '^PASS' "$CASE"; then
        echo "FAIL $name reported no passing checks"
        cat "$CASE" >&2
      fi
    fi
  else
    echo "FAIL $name exited with status $?"
    cat "$CASE" >&2
  fi
  echo "$(($(date +%s) - start)) $name" > "$T/s.$n"
}
if [ "${1:-}" = --one ]; then
  shift
  check "$@" > "$T/r.$1" 2> "$T/e.$1"
  exit 0
fi

case $1 in /*) B=$1 ;; *) B=$(pwd)/$1 ;; esac
P=$(cd "$D/.." && pwd)/examples/plugins
# Resolved, because axio's working directory is (macOS: /var is /private/var).
T=$(cd "$(mktemp -d "${TMPDIR:-/tmp}/axio-e2e.XXXXXX")" && pwd -P) || exit 1
trap 'rm -rf "$T"' EXIT
export B P T
# The checks are about features; e2e/permissions.py turns asking back on.
export AXIO_PERMISSION_MODE=bypassPermissions
# Each script has its own home and ports, so they can run side by side.
jobs=${AXIO_E2E_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 2)}

# Timeout in seconds, then the script. Results print in this order.
awk '{ print NR, $0 }' > "$T/list" <<'LIST'
90 pty_check
120 ask_check
60 progress
60 program_status
60 turn_notify
60 firstrun
60 setup
30 tab
40 pickers
60 r4
120 modules_check
60 retry
60 liveout
60 undo
60 resume
60 name
60 resize
60 mention
60 paste
60 file_search
60 escapes
60 compact
60 pick
60 output
60 shell
60 steer
60 followup
60 steer_color
60 fkey
60 stdin_wait
60 hook_banner
60 prompt_after
60 hook_prompt
90 agents_tui
60 fast_mode
90 panels
60 status_line
60 settings_context
30 settings_cli
60 rewind_history
90 permissions
60 acp
60 get
90 mcp_prompt
LIST
cases=$(wc -l < "$T/list" | tr -d ' ')
# Start the long PTY cases first. Keep their original indices so reporting
# and the missing-worker check still use the complete, ordered manifest.
awk '
  $3 == "permissions" { print; next }
  $3 == "panels" || $3 == "settings_context" || $3 == "fast_mode" || $3 == "pick" {
    longcase[++m] = $0; next
  }
  { rest[++n] = $0 }
  END {
    for (i = 1; i <= m; i++) print longcase[i]
    for (i = 1; i <= n; i++) print rest[i]
  }
' "$T/list" > "$T/queue" || exit 1
xargs -L 1 -P "$jobs" sh "$D/all.sh" --one < "$T/queue"
status=$?

# s.<n> is written last, so a script without one did not finish: its worker
# was killed, or xargs stopped before starting it.
while read -r i seconds name; do
  if [ -f "$T/s.$i" ]; then
    cat "$T/r.$i"
    cat "$T/e.$i" >&2
  else
    echo "FAIL $name did not finish"
  fi
done < "$T/list" > "$T/results.txt"
[ "$status" -eq 0 ] || echo "FAIL xargs exited with status $status" >> "$T/results.txt"
echo "slowest: $(cat "$T"/s.* 2>/dev/null | sort -rn | head -5 | awk '{ printf "%s %ss  ", $2, $1 }')" >&2
awk -v cases="$cases" -v jobs="$jobs" '
  /^PASS/ { passed++ }
  /^FAIL/ { failed++; print }
  END {
    printf "%d passed, %d failed across %d scripts, %d at a time\n", passed, failed, cases, jobs
    exit (!passed || failed)
  }
' "$T/results.txt"
