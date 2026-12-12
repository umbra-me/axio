#!/bin/sh
# Fixtures for the gate job in .github/workflows/ci.yml: its shell step runs
# as written there, with the job results GitHub passes in. A stand-in for the
# base branch's .github/scripts/ci-unacquired.py says yes or no.
set -eu
root=$(CDPATH='' cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' 0
# The gate is the last job; its step's script is the last "run: |" block.
awk '/^  gate:/ { gate = 1; next }
     gate && /^  [^ ]/ { gate = 0 }
     gate && /^        run: \|$/ { body = 1; text = ""; next }
     body && /^          / { text = text substr($0, 11) "\n"; next }
     body && /^ *$/ { text = text "\n"; next }
     body { body = 0 }
     END { printf "%s", text }' "$root/.github/workflows/ci.yml" > "$tmp/gate.sh"
grep -q MACOS_RESULTS "$tmp/gate.sh" || { echo "FAIL: cannot find the gate step in ci.yml"; exit 1; }
# Check the workflow passes the Windows terminal result to the tested loop.
if ! awk '
  /^  gate:/ { gate = 1 }
  gate && /^    needs:/ && /terminal-windows/ { needs = 1 }
  gate && /^          FULL_RESULTS: >-/ { full = 1; next }
  full && /^            / && /needs[.]terminal-windows[.]result/ { result = 1 }
  full && !/^            / { full = 0 }
  END { exit !(needs && result) }
' "$root/.github/workflows/ci.yml"; then
  echo "FAIL gate must consume terminal-windows in FULL_RESULTS"
  exit 1
fi
mkdir -p "$tmp/run/base/.github/scripts"
printf 'import os, sys\nprint("classifier asked")\nsys.exit(int(os.environ["VERDICT"]))\n' > "$tmp/run/base/.github/scripts/ci-unacquired.py"

failures=0
# The full jobs default to passing; a draft sets FULL=false.
gate() {
  want=$1 name=$2 event=$3 code=$4 macos=$5 results=$6 macos_results=$7 verdict=${8:-1}
  if out=$(cd "$tmp/run" && EVENT=$event CODE=$code MACOS=$macos CHANGES=success \
      FULL=${FULL:-true} FULL_RESULTS=${FULL_RESULTS:-success success success} \
      RESULTS=$results MACOS_RESULTS=$macos_results REPO=o/r RUN=7 VERDICT=$verdict \
      bash --noprofile --norc -eo pipefail "$tmp/gate.sh" 2>&1); then
    got=pass
  else
    got=fail
  fi
  if [ "$got" = "$want" ]; then
    echo "PASS $name"
  else
    echo "FAIL $name: wanted $want, got $got"
    printf '%s\n' "$out"
    failures=$((failures + 1))
  fi
}
ok4="success success"

# A draft supplies the actual Linux dependency step's outcome as result two.
# Failed, cancelled and absent audits must all hold a code change.
for outcome in failure cancelled skipped; do
  FULL=false FULL_RESULTS="skipped skipped" gate fail "draft dependency audit $outcome" pull_request true true "success $outcome" "skipped skipped"
done
unset FULL FULL_RESULTS

gate pass "everything passed" pull_request true true "$ok4" "success success"
gate pass "macOS skipped by scope" pull_request true false "$ok4" "skipped skipped"
gate fail "macOS skipped without scope saying so" pull_request true true "$ok4" "skipped success"
# Run 48814819033: GitHub hands the gate "abandoned" for a job it never ran.
gate pass "a macOS job GitHub never ran, on a pull request" pull_request true true "$ok4" "success abandoned" 0
gate pass "a cancelled macOS job the classifier excuses" pull_request true true "$ok4" "cancelled success" 0
gate fail "a macOS job the classifier does not excuse" pull_request true true "$ok4" "success abandoned" 1
gate fail "a failed macOS job the classifier does not excuse" pull_request true true "$ok4" "failure success" 1
gate fail "a macOS job GitHub never ran, on main" push true true "$ok4" "success abandoned" 0
gate fail "a macOS job GitHub never ran, nightly" schedule true true "$ok4" "success abandoned" 0
gate fail "a failed Linux job" pull_request true true "failure success" "success abandoned" 0
FULL_RESULTS="failure success success" gate fail "a failed Windows job" pull_request true true "$ok4" "success success"
FULL_RESULTS="skipped skipped skipped" gate fail "Windows and terminal skipped on a ready PR" pull_request true true "$ok4" "success success"

FULL_RESULTS="success success failure" gate fail "Windows terminal failed" pull_request true true "$ok4" "success success"
FULL_RESULTS="success success cancelled" gate fail "Windows terminal cancelled" pull_request true true "$ok4" "success success"
FULL_RESULTS="success success skipped" gate fail "Windows terminal skipped on a full run" pull_request true true "$ok4" "success success"

# A draft runs the Linux check and supply-chain only.
FULL=false FULL_RESULTS="skipped skipped skipped" gate pass "a draft" pull_request true true "$ok4" "skipped skipped"
FULL=false FULL_RESULTS="skipped skipped skipped" gate fail "a draft whose Linux check failed" pull_request true true "failure success" "skipped skipped"
FULL=false FULL_RESULTS="skipped skipped skipped" gate fail "a draft whose Linux check was skipped for code" pull_request true true "skipped success" "skipped skipped"
FULL=false FULL_RESULTS="skipped skipped skipped" gate pass "a docs-only draft" pull_request false true "skipped skipped" "skipped skipped"
FULL=false FULL_RESULTS="skipped skipped skipped" gate fail "the short path on main" push true true "$ok4" "skipped skipped"
FULL=false FULL_RESULTS="skipped skipped skipped" gate fail "the short path nightly" schedule true true "$ok4" "skipped skipped"
rm "$tmp/run/base/.github/scripts/ci-unacquired.py"
gate fail "no classifier on the base branch" pull_request true true "$ok4" "success abandoned" 0

[ "$failures" -eq 0 ] || { echo "$failures case(s) failed"; exit 1; }
echo "all cases pass"
