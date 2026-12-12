#!/bin/sh
# Fixtures for .github/workflows/workflow-guard.yml: its shell step runs as
# written there, against a stand-in `gh` that answers from a small state
# folder and filters workflow runs the way the REST API does (by workflow
# file, head_sha, event and status). Needs jq, which GitHub's runners have.
set -eu
root=$(CDPATH='' cd "$(dirname "$0")/.." && pwd)
command -v jq > /dev/null || { echo "FAIL: scripts/test-workflow-guard.sh needs jq"; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' 0
awk '/^  workflow-guard:/ { job = 1; next }
     job && /^  [^ ]/ { job = 0 }
     job && /^        run: \|$/ { body = 1; text = ""; next }
     body && /^          / { text = text substr($0, 11) "\n"; next }
     body && /^ *$/ { text = text "\n"; next }
     body { body = 0 }
     END { printf "%s", text }' "$root/.github/workflows/workflow-guard.yml" > "$tmp/guard.sh"
grep -q workflows-reviewed "$tmp/guard.sh" || { echo "FAIL: cannot find the guard step in workflow-guard.yml"; exit 1; }

mkdir "$tmp/bin"
cat > "$tmp/bin/gh" <<'STUB'
#!/bin/bash
set -euo pipefail
[ "$1" = api ] || { echo "stub gh: only api" >&2; exit 2; }
shift
method=GET expr= endpoint=
while [ $# -gt 0 ]; do
  case $1 in
    -X) method=$2; shift 2 ;;
    --jq) expr=$2; shift 2 ;;
    --paginate) shift ;;
    *) endpoint=$1; shift ;;
  esac
done
path=${endpoint%%\?*}
query=
[ "$path" = "$endpoint" ] || query=${endpoint#*\?}
param() { tr '&' '\n' <<< "$query" | sed -n "s/^$1=//p"; }
runs() {
  jq --arg wf "$1" --arg sha "$(param head_sha)" --arg event "$(param event)" --arg status "$(param status)" \
    '{workflow_runs: [.[] | select(($wf == "" or .path == $wf) and ($sha == "" or .head_sha == $sha)
       and ($event == "" or .event == $event) and ($status == "" or .status == $status or .conclusion == $status))]}' \
    "$STATE/runs.json"
}
case "$method $path" in
  "GET repos/o/r/pulls/7")
    jq -n --arg base "$(cat "$STATE/base")" --arg head "$(cat "$STATE/head")" --argjson n "$(grep -c . "$STATE/files")" \
      '{base: {ref: $base}, head: {sha: $head}, changed_files: $n}' ;;
  "GET repos/o/r/pulls/7/files") jq -R '{filename: .}' "$STATE/files" | jq -s . ;;
  "GET repos/o/r/issues/7/labels") jq -R '{name: .}' "$STATE/labels" | jq -s . ;;
  "DELETE repos/o/r/issues/7/labels/"*) echo "${path##*/}" >> "$STATE/deleted"; echo '{}' ;;
  "GET repos/o/r/collaborators/"*/permission) jq -n --arg p "$(cat "$STATE/perm")" '{permission: $p}' ;;
  "GET repos/o/r/issues/7/events") cat "$STATE/events.json" ;;
  "GET repos/o/r/actions/workflows/workflow-guard.yml/runs") runs .github/workflows/workflow-guard.yml ;;
  "GET repos/o/r/actions/runs") runs "" ;;
  "GET repos/o/r/commits/"*/check-runs) cat "$STATE/checks.json" ;;
  *) echo "stub gh: no answer for $method $endpoint" >&2; exit 2 ;;
esac > "$STATE/out"
if [ -n "$expr" ]; then jq -r "$expr" "$STATE/out"; else cat "$STATE/out"; fi
STUB
chmod +x "$tmp/bin/gh"

failures=0
reviewed=workflows-reviewed
# run ID EVENT_HEAD CONCLUSION [EVENT] [WORKFLOW FILE] [CREATED]: one workflow run in the fixture.
run() {
  jq --argjson id "$1" --arg sha "$2" --arg c "$3" --arg event "${4:-pull_request_target}" \
    --arg wf "${5:-.github/workflows/workflow-guard.yml}" --arg at "${6:-2026-12-12T00:00:${1}Z}" \
    '. + [{id: $id, head_sha: $sha, status: "completed", conclusion: $c, event: $event, path: $wf,
           name: "workflow-guard", created_at: $at}]' "$state/runs.json" > "$state/runs.tmp"
  mv "$state/runs.tmp" "$state/runs.json"
}
# fresh: a PR into main at head b that changes .github/, no label, no runs.
fresh() {
  # sh keeps VAR=value set before a function call, so each case starts clean.
  unset HEAD BASE BASE_FROM ACTION LABEL SENDER
  state=$(mktemp -d "$tmp/state.XXXX")
  echo main > "$state/base"
  echo b > "$state/head"
  printf '.github/workflows/ci.yml\nsrc/main.rs\n' > "$state/files"
  : > "$state/labels"
  echo write > "$state/perm"
  echo '[]' > "$state/runs.json"
  echo '{"total_count": 0, "check_runs": []}' > "$state/checks.json"
  jq -n '[{event: "labeled", label: {name: "workflows-reviewed"}, actor: {login: "maintainer"}}]' > "$state/events.json"
}
guard() {
  want=$1 name=$2
  if out=$(STATE=$state PATH="$tmp/bin:$PATH" GH_TOKEN=t REPO=o/r PR=7 RUN_ID=99 \
      HEAD=${HEAD:-b} BASE=${BASE:-main} BASE_FROM=${BASE_FROM:-} ACTION=$ACTION LABEL=${LABEL:-} SENDER=${SENDER:-maintainer} \
      bash --noprofile --norc -eo pipefail "$tmp/guard.sh" 2>&1); then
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

fresh; printf 'src/main.rs\n' > "$state/files"
ACTION=edited guard pass "no changes under .github/"

fresh; BASE=release ACTION=opened guard fail "a pull request that does not target main"

fresh; echo $reviewed > "$state/labels"
ACTION=synchronize guard fail "a push fails and removes the label"
grep -qx $reviewed "$state/deleted" || { echo "FAIL a push removes the label: not removed"; failures=$((failures + 1)); }

fresh; echo $reviewed > "$state/labels"; ACTION=labeled LABEL=$reviewed guard pass "labeled by a maintainer at the current head"
fresh; echo $reviewed > "$state/labels"; HEAD=a ACTION=labeled LABEL=$reviewed guard fail "labeled at an old head"
fresh; echo $reviewed > "$state/labels"; echo read > "$state/perm"; ACTION=labeled LABEL=$reviewed guard fail "labeled by someone without write access"
fresh; ACTION=labeled LABEL=$reviewed guard fail "a labeled run re-run after the label was removed"

fresh; run 1 b success
ACTION=unlabeled LABEL=$reviewed guard fail "removing the label fails, after a pass at this head too"

# The label stays when the synchronize run that would remove it is cancelled.
fresh; echo $reviewed > "$state/labels"; run 1 a success; run 2 b cancelled
ACTION=edited guard fail "a stale label after a cancelled synchronize"

# Only adding the label at the current head passes. No other event inherits
# an earlier pass, so cancelling a run can only remove a pass, never make one.
# Daybreak P1 on #310: the unlabeled run that revoked the pass was cancelled
# by an edit, and the edit found the older pass.
fresh; run 1 b success; run 2 b cancelled
ACTION=edited guard fail "an edit after a pass and a cancelled revocation"
fresh; echo $reviewed > "$state/labels"; run 1 b success
ACTION=ready_for_review guard fail "ready for review after a valid label (re-label to pass)"
fresh; echo $reviewed > "$state/labels"; run 1 b success
ACTION=edited guard fail "an edit after a valid label"
fresh; echo $reviewed > "$state/labels"; run 1 b success
ACTION=reopened guard fail "reopening after a valid label"
fresh; echo $reviewed > "$state/labels"; run 1 b success
ACTION=labeled LABEL=ci:macos guard fail "another label after a valid label"

# Things a pull request can create that must not count.
fresh; echo '{"total_count": 1, "check_runs": [{"name": "workflow-guard", "conclusion": "success", "head_sha": "b"}]}' > "$state/checks.json"
ACTION=ready_for_review guard fail "a check run named workflow-guard"
fresh; run 1 b success pull_request
ACTION=ready_for_review guard fail "a workflow-guard run from a pull_request event"

[ "$failures" -eq 0 ] || { echo "$failures case(s) failed"; exit 1; }
echo "all cases pass"
