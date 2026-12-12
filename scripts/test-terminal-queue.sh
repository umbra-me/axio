#!/bin/sh
# Run the real scheduler with a single worker and no terminal or compiler.
set -eu
root=$(CDPATH='' cd "$(dirname "$0")/.." && pwd)
# The Windows host repaints the first word, scrolls and moves back to append.
python3 -B - "$root/e2e" <<'PYTHON'
import sys
sys.path.insert(0, sys.argv[1])
from terminal import conpty_rows

first = '\x1b[12;1H› slow reply\r\nthinking'.encode() + b'\r\n' * 17
reply = b'thinking about it'
assert reply in conpty_rows(first + b'\x1b[13;9H about it\r\n')
assert reply in conpty_rows(first + b'\x1b[13;9H about\r\n\x1b[13;15H it\r\n')
for pos in (b'14;9', b'13;8', b'13;10'):
    assert reply not in conpty_rows(first + b'\x1b[' + pos + b'H about it\r\n')
assert reply not in conpty_rows(first + b'\x1b[13;9H about\r\n')
PYTHON

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
cat > "$tmp/bin/python3" <<'STUB'
#!/bin/sh
name=$(basename "$1" .py)
echo "$name" >> "$TRACE"
if [ "$name" = "${NO_CHECKS_CASE:-}" ]; then
  echo "minimal tools: ['Read', 'Write', 'Edit', 'Bash']"
else
  echo "PASS $name F5"
fi
if [ "$name" = "${FAIL_CASE:-}" ]; then exit 3; fi
STUB
# Keep the test independent of timeout(1) and its Python fallback.
printf '%s\n' '#!/bin/sh' 'shift' 'exec "$@"' > "$tmp/bin/timeout"
chmod +x "$tmp/bin/python3" "$tmp/bin/timeout"
export PATH="$tmp/bin:$PATH" TRACE="$tmp/order" AXIO_E2E_JOBS=1
run() { sh "$root/e2e/all.sh" "$tmp/axio" > "$tmp/out" 2>&1; }
run || { cat "$tmp/out"; exit 1; }
[ "$(head -n 1 "$TRACE")" = permissions ] || { echo 'FAIL: longest script started late'; exit 1; }
# Each selected case runs once, including names outside the priority list.
[ "$(wc -l < "$TRACE")" -eq "$(sort -u "$TRACE" | wc -l)" ]
grep -q '^pty_check$' "$TRACE"
grep -q '^mcp_prompt$' "$TRACE"
grep -q "^$(wc -l < "$TRACE" | tr -d ' ') passed, 0 failed" "$tmp/out"
export FAIL_CASE=permissions
if run; then echo 'FAIL: lost a failing script'; exit 1; fi
grep -q '^FAIL permissions exited with status 3' "$tmp/out"
unset FAIL_CASE
export NO_CHECKS_CASE=modules_check
if run; then echo 'FAIL: accepted a script without checks'; exit 1; fi
grep -q '^FAIL modules_check reported no passing checks' "$tmp/out"
echo 'PASS terminal queue and failure propagation'
