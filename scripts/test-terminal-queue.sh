#!/bin/sh
# Run the real scheduler with a single worker and no terminal or compiler.
set -eu
root=$(CDPATH='' cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
cat > "$tmp/bin/python3" <<'STUB'
#!/bin/sh
name=$(basename "$1" .py)
echo "$name" >> "$TRACE"
if [ "$name" = modules_check ]; then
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
echo 'PASS terminal queue and failure propagation'
