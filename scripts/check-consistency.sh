#!/bin/sh
# Checks the parts of the release that can drift apart on a pull request:
# the version in Cargo.toml, the changelog, the Homebrew formula, the names
# of the release assets and the old repository name. Everything is read from
# the checkout; nothing is fetched and nothing is built, so it can run on any
# pull request.
#
#   sh scripts/check-consistency.sh
set -eu
cd "$(dirname "$0")/.."

fail() {
  echo "consistency: $*" >&2
  exit 1
}

# The workspace version, read the way scripts/release-notes.sh reads it.
version=$(sh scripts/release-notes.sh --version)

# The newest released version: the first "## [x.y.z]" heading in the
# changelog, which is written newest first.
latest=$(sed -n 's/^## \[\([^][]*\)\].*/\1/p' CHANGELOG.md | head -1)
[ -n "$latest" ] || fail "CHANGELOG.md has no \"## [x.y.z]\" section"

# 1. The version in Cargo.toml has a section in the changelog, or is the one
#    already released.
pattern=$(printf '%s' "$version" | sed 's/\./\\./g')
if grep -q "^## \[$pattern\]" CHANGELOG.md; then
  echo "consistency: Cargo.toml is $version and CHANGELOG.md has its section"
elif [ "$version" = "$latest" ]; then
  echo "consistency: Cargo.toml is $version, the version already released"
else
  fail "Cargo.toml says $version but CHANGELOG.md has no \"## [$version]\" section (the newest released version is $latest)"
fi

# 2. The Homebrew formula names the newest released version, and every
#    GitHub URL in it points at this repository. The formula needs the
#    release's SHA256SUMS, so it follows in its own pull request
#    (docs/releasing.md): from the release pull request until then, it may
#    still name the version before.
formula=Formula/axio.rb
[ -f "$formula" ] || fail "$formula is missing"
formula_version=$(sed -n 's/^  version "\(.*\)"$/\1/p' "$formula")
[ -n "$formula_version" ] || fail "$formula has no version line"
# Only release headings count: "## [x.y.z]", never "## [Unreleased]".
previous=$(sed -n 's/^## \[\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)\].*/\1/p' CHANGELOG.md | sed -n 2p)
[ "$formula_version" = "$latest" ] || [ "$formula_version" = "$previous" ] ||
  fail "$formula says $formula_version but the newest released version is $latest"
# Every download is that version's release asset, so the version line and
# what Homebrew installs cannot disagree.
urls=$(grep -c '^ *url "' "$formula" || true)
[ "$urls" -gt 0 ] || fail "$formula has no download url"
wrong=$(grep '^ *url "' "$formula" | grep -vF "/releases/download/v$formula_version/axio-" || true)
[ -z "$wrong" ] || fail "$formula says $formula_version but downloads another release: $wrong"
other=$(grep -o 'https://github.com/[A-Za-z0-9_.-]*/[A-Za-z0-9_.-]*' "$formula" |
  grep -v '^https://github.com/axio-sh/axio$' || true)
[ -z "$other" ] || fail "$formula points at another repository: $other"
echo "consistency: $formula is $formula_version and points at axio-sh/axio"

# 3. The release assets are named the same way everywhere: the release
#    builds (build-binaries.yml, shared by releases, dev releases and pull
#    requests) make them, `axio update` downloads them, the installers and
#    the formula point at them.
builds=.github/workflows/build-binaries.yml
targets=$(sed -n 's/.*"target": "\([A-Za-z0-9_.-]*\)".*/\1/p' "$builds" | sort -u)
[ -n "$targets" ] || fail "$builds has no build targets"
# The naming rule the builds follow: axio-<target>, .exe on
# Windows.
assets=$(echo "$targets" | tr ' ' '\n' |
  sed -e 's/^\(.*\)$/axio-\1/' -e 's/\(.*windows.*\)$/\1.exe/' | sort -u)
unix_assets=$(echo "$assets" | grep -v windows || true)
windows_assets=$(echo "$assets" | grep windows || true)

# crates/axio-core/src/update.rs: the name for this platform.
update_assets=$(sed -n '/pub fn asset()/,/^}/p' crates/axio-core/src/update.rs |
  grep -o 'axio-[A-Za-z0-9_.-]*' | sort -u)
[ "$update_assets" = "$assets" ] ||
  fail "crates/axio-core/src/update.rs names [$update_assets], the release builds [$assets]"

# scripts/get.sh: the release binary for macOS and Linux.
sh_targets=$(grep -o 'download [a-z0-9][a-z0-9_-]*' scripts/get.sh | sed 's/^download //' | sort -u)
sh_assets=$(echo "$sh_targets" | tr ' ' '\n' | sed 's/^\(.*\)$/axio-\1/' | sort -u)
[ "$sh_assets" = "$unix_assets" ] ||
  fail "scripts/get.sh names [$sh_assets], the release builds [$unix_assets] for macOS and Linux"

# scripts/get.ps1: the release binary for Windows.
ps_assets=$(sed -n "s/^ *\$asset *= *'\(axio-[A-Za-z0-9_.-]*\)'.*/\1/p" scripts/get.ps1 | sort -u)
[ "$ps_assets" = "$windows_assets" ] ||
  fail "scripts/get.ps1 names [$ps_assets], the release builds [$windows_assets] for Windows"

# scripts/formula.sh: the release binary for macOS and Linux, and the sums
# it reads for them.
# shellcheck disable=SC2016 # the "$url" here is the literal text in the script
formula_assets=$(sed -n 's/.*url "\$url\/\(axio-[A-Za-z0-9_.-]*\)".*/\1/p' scripts/formula.sh | sort -u)
[ "$formula_assets" = "$unix_assets" ] ||
  fail "scripts/formula.sh names [$formula_assets], the release builds [$unix_assets] for macOS and Linux"
sha_targets=$(sed -n 's/.*sha \([a-z0-9_-]*\)).*/\1/p' scripts/formula.sh | sort -u)
[ "$sha_targets" = "$sh_targets" ] ||
  fail "scripts/formula.sh reads the sums of [$sha_targets], scripts/get.sh installs [$sh_targets]"
# Releases and dev releases build every target: only pull request builds
# may pass build-binaries.yml a shorter list.
for caller in .github/workflows/release.yml .github/workflows/dev-release.yml; do
  ! grep -Eq '^ *targets:' "$caller" ||
    fail "$caller overrides the targets of $builds"
done
echo "consistency: the release assets are $(echo "$assets" | tr '\n' ' ')"

# 4. The repository was renamed; the old name is only allowed in the
#    changelog, which keeps the history of the old links. The name is
#    written with a character class so that this script does not name it
#    itself.
stale=$(
  git ls-files | while read -r f; do
    if [ "$f" = "CHANGELOG.md" ]; then
      continue
    fi
    if grep -q 'umbra-me[/]axio' "$f" 2>/dev/null; then
      printf '%s\n' "$f"
    fi
  done
)
[ -z "$stale" ] || fail "these files still name the old repository: $(echo "$stale" | tr '\n' ' ')"
echo "consistency: no file outside CHANGELOG.md names the old repository"

# 5. e2e stub servers skip the reverse lookup http.server does on bind: on
#    hosted macOS it waits 35 s per script for a DNS answer that never comes.
#    e2e/loopback.py does that; every script that uses a server class
#    imports it first (scripts/check-e2e-loopback.py resolves aliases).
slow=$(python3 -I scripts/check-e2e-loopback.py e2e) || fail "scripts/check-e2e-loopback.py failed"
[ -z "$slow" ] || fail "these e2e scripts start a stub server without importing loopback: $slow"
echo "consistency: every e2e stub server skips the reverse lookup"
sh scripts/test-terminal-queue.sh || fail "terminal queue fixtures failed"
# 6. Development releases publish only commits ci passed: they start when a
#    ci run on a push to main succeeds (or, run by hand, take the newest
#    such commit), and they build and tag that commit, never the branch tip.
dev=.github/workflows/dev-release.yml
grep -q '^name: ci$' .github/workflows/ci.yml ||
  fail ".github/workflows/ci.yml is no longer named ci, which $dev waits for"
! grep -Eq '^  (push|pull_request|pull_request_target|schedule):' "$dev" ||
  fail "$dev starts on an event other than a finished ci run or a manual run"
grep -q "workflows: \[ci\]" "$dev" ||
  fail "$dev does not wait for the ci workflow"
grep -q "github.event.workflow_run.conclusion == 'success'" "$dev" ||
  fail "$dev does not check that ci passed"
grep -q "github.event.workflow_run.event == 'push'" "$dev" ||
  fail "$dev does not check that ci ran on a push"
[ "$(grep -l '^name: ci$' .github/workflows/*.yml | wc -l | tr -d ' ')" = 1 ] ||
  fail "more than one workflow is named ci, so $dev could wait for the wrong one"
grep -q "github.event.workflow_run.path == '.github/workflows/ci.yml'" "$dev" ||
  fail "$dev does not check which workflow file passed"
# The release steps run from the newest main commit's workflow files, so
# they may only publish that commit (a newer one publishes when it passes).
grep -q "github.event.workflow_run.head_sha == github.workflow_sha" "$dev" ||
  fail "$dev can publish a commit older than the workflow it runs"
grep -q -- '--commit "$commit"' "$dev" ||
  fail "$dev, run by hand, does not check that ci passed its own commit"
grep -q -- '--verify-tag' "$dev" ||
  fail "$dev can attach a release to an existing tag on another commit"
! grep -q -- '--target "$GITHUB_SHA"' "$dev" ||
  fail "$dev tags the branch tip instead of the commit ci passed"
echo "consistency: development releases publish only commits ci passed"

# 7. Nothing tracked leaks a machine: no Python bytecode (it embeds the path
#    it was compiled at), and no home folder other than the fixture accounts
#    the tests use (dev, ada, u, linuxbrew).
bytecode=$(git ls-files | grep -E '(^|/)__pycache__/|\.py[cod]$' || true)
[ -z "$bytecode" ] || fail "Python bytecode is tracked: $(echo "$bytecode" | tr '\n' ' ')"
home='(/Users/[A-Za-z0-9._-]+|/home/[A-Za-z0-9._-]+|[Cc]:\\+Users\\+[A-Za-z0-9._-]+)'
leaks=$(git ls-files -z | xargs -0 grep -aoE "$home" 2>/dev/null |
  grep -vE ':(/Users/(dev|ada)|/home/(u|linuxbrew))$' | sort -u || true)
[ -z "$leaks" ] || fail "tracked files name a home folder: $(echo "$leaks" | tr '\n' ' ')"
echo "consistency: no tracked bytecode or home folders"

# 8. Pull requests skip macOS only when scripts/ci-scope.sh says so; its
#    fixtures pin which changes count as macOS-specific. ci.yml runs the base
#    branch's copy, so a pull request cannot rewrite the rule for its own run.
sh scripts/test-ci-scope.sh > /dev/null || fail "scripts/test-ci-scope.sh failed: run it to see which case"
grep -q 'git show "$BASE:scripts/ci-scope.sh"' .github/workflows/ci.yml ||
  fail ".github/workflows/ci.yml does not run the base branch's scripts/ci-scope.sh"
! grep -Eq '^ +(bash +)?scripts/ci-scope\.sh' .github/workflows/ci.yml ||
  fail ".github/workflows/ci.yml runs the pull request's own scripts/ci-scope.sh"
echo "consistency: the macOS scope fixtures pass"
# 9. Tests sleep no more than they did: a test waits on a signal, not a
#    sleep. scripts/check-test-sleeps.py says which sleeps count and how the
#    baseline moves; its fixtures run first.
sh scripts/test-check-test-sleeps.sh >/dev/null || fail "scripts/test-check-test-sleeps.sh failed"
python3 -I scripts/check-test-sleeps.py || fail "tests sleep more than scripts/test-sleep-baseline.json allows"

# 10. Pull requests build release artifacts only when scripts/build-scope.sh
#    says so; its fixtures pin which changes count as build inputs.
#    pr-build.yml runs the base branch's copy, so a pull request cannot
#    rewrite the rule for its own run.
sh scripts/test-build-scope.sh > /dev/null || fail "scripts/test-build-scope.sh failed: run it to see which case"
grep -q 'git show "$BASE:scripts/build-scope.sh"' .github/workflows/pr-build.yml ||
  fail ".github/workflows/pr-build.yml does not run the base branch's scripts/build-scope.sh"
! grep -Eq '^ +(bash +)?scripts/build-scope\.sh' .github/workflows/pr-build.yml ||
  fail ".github/workflows/pr-build.yml runs the pull request's own scripts/build-scope.sh"
echo "consistency: the build scope fixtures pass"

# 11. On a pull request, gate passes over a macOS job GitHub never gave a
#    runner only when .github/scripts/ci-unacquired.py says so; its fixtures
#    pin what counts, and the gate's own fixtures run its step from ci.yml.
#    ci.yml runs the base branch's copy and ci-rerun.yml main's, so a pull
#    request cannot rewrite the rule for its own run; under .github/,
#    workflow-guard holds any change to it for review.
sh scripts/test-ci-unacquired.sh > /dev/null || fail "scripts/test-ci-unacquired.sh failed: run it to see which case"
sh scripts/test-ci-gate.sh > /dev/null || fail "scripts/test-ci-gate.sh failed: run it to see which case"
# workflow-guard passes a PR that changes .github/ only on the event of a
# maintainer adding the label at its head; its fixtures run its step from
# workflow-guard.yml against a stand-in gh.
sh scripts/test-workflow-guard.sh > /dev/null || fail "scripts/test-workflow-guard.sh failed: run it to see which case"
grep -q 'python3 -I base/.github/scripts/ci-unacquired.py' .github/workflows/ci.yml &&
  grep -q 'ref: ${{ github.event.pull_request.base.sha }}' .github/workflows/ci.yml ||
  fail ".github/workflows/ci.yml does not run the base branch's .github/scripts/ci-unacquired.py"
! grep -Eq '^ +(python3 +(-I +)?)?\.github/scripts/ci-unacquired\.py' .github/workflows/ci.yml .github/workflows/ci-rerun.yml ||
  fail "a workflow runs the pull request's own .github/scripts/ci-unacquired.py"
[ ! -e scripts/ci-unacquired.py ] || fail "scripts/ci-unacquired.py is outside .github/, where workflow-guard does not hold it"
echo "consistency: the unacquired-runner fixtures pass"

echo "consistency: everything agrees"
