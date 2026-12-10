#!/usr/bin/env bash
# Maintainer tool: review a pull request from someone else without trusting it.
#
#   scripts/review-pr.sh <pr-number> [--repeat N] [--allow-hold]
#   scripts/review-pr.sh --local <base-ref> <head-ref> [--repeat N] [--allow-hold]   (no GitHub)
#
# 1. Reads the diff first and runs nothing. A change to a file that decides what code runs or how
#    it is built (Cargo.toml, Cargo.lock, build.rs, .github, the installers, ...) STOPS the review
#    (exit 3) until a person has read those lines and run it again with --allow-hold.
# 2. Builds and tests the result of merging the PR into the base, inside bubblewrap: no network, a
#    read-only system, an empty home, only a throwaway work tree and target folder writable.
# 3. fmt, clippy -D warnings, the tests N times (default 3, to catch flaky tests), cargo deny.
# 4. Puts the base version of the changed source files back and runs the tests again: they must
#    FAIL. A test that passes without the fix does not test the fix.
# 5. Prints the exact commit it tested. Merge that commit only:
#       gh pr merge N --squash --match-head-commit <sha>
#
# Exit: 0 all gates passed, 1 a gate failed, 3 held for a person, 2 usage or missing tool.
# What it cannot prove is printed at the end (code for another platform, UI looks).
set -euo pipefail

REPEAT=3
ALLOW_HOLD=0
MODE=pr
PR=
BASE=
HEAD=
while [ $# -gt 0 ]; do
  case "$1" in
    --repeat) REPEAT=${2:?--repeat needs a number}; shift 2 ;;
    --allow-hold) ALLOW_HOLD=1; shift ;;
    --local) MODE=local; BASE=${2:?base ref}; HEAD=${3:?head ref}; shift 3 ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *[!0-9]*|'') echo "unknown argument: $1" >&2; exit 2 ;;
    *) PR=$1; shift ;;
  esac
done
[ "$MODE" = local ] || [ -n "$PR" ] || { echo "usage: $0 <pr-number> | --local <base> <head>" >&2; exit 2; }
case "$REPEAT" in ''|*[!0-9]*|0) echo "--repeat needs a number of 1 or more" >&2; exit 2 ;; esac

need() { command -v "$1" >/dev/null || { echo "missing tool: $1 ($2)" >&2; exit 2; }; }
need git "required"; need cargo "required"; need bwrap "bubblewrap runs the PR's code with no network and an empty home"
[ "$MODE" = pr ] && need gh "reads the pull request"

ROOT=$(git rev-parse --show-toplevel)
CACHE=${REVIEW_CACHE:-$HOME/.cache/igris-review}
mkdir -p "$CACHE/cargo"
RUN=$(mktemp -d "$CACHE/run.XXXXXX")
cleanup() {
  git -C "$ROOT" worktree remove --force "$RUN/wt" >/dev/null 2>&1 || true
  [ -z "$PR" ] || git -C "$ROOT" update-ref -d "refs/review/pr-$PR" >/dev/null 2>&1 || true
  rm -rf "$RUN"
}
trap cleanup EXIT

FAILS=(); HOLDS=(); WARNS=(); NOTES=()
say() { printf '\n== %s\n' "$*"; }

# ---- 0. what is being reviewed ------------------------------------------------------------
if [ "$MODE" = pr ]; then
  git -C "$ROOT" fetch -q origin "+pull/$PR/head:refs/review/pr-$PR" "+refs/heads/main:refs/remotes/origin/main"
  HEAD=$(git -C "$ROOT" rev-parse "refs/review/pr-$PR")
  BASE=origin/main
  pr() { gh pr view "$PR" --json "$1" -q "$2" 2>/dev/null || { echo "gh cannot read PR #$PR" >&2; exit 2; }; }
  LIVE=$(pr headRefOid .headRefOid)
  [ "$LIVE" = "$HEAD" ] || { echo "the PR head moved while fetching ($LIVE != $HEAD); run again" >&2; exit 2; }
  TITLE=$(pr title .title); AUTHOR=$(pr author .author.login); BODY=$(pr body .body)
else
  HEAD=$(git -C "$ROOT" rev-parse "$HEAD"); BASE=$(git -C "$ROOT" rev-parse "$BASE")
  TITLE=local; AUTHOR=local; BODY="AI: none"
fi
MB=$(git -C "$ROOT" merge-base "$BASE" "$HEAD")
say "reviewing ${PR:+#$PR }$TITLE (by $AUTHOR)"
echo "head $HEAD"; echo "base $(git -C "$ROOT" rev-parse --short "$BASE")"
mapfile -t FILES < <(git -C "$ROOT" diff --name-only "$MB" "$HEAD")
[ "${#FILES[@]}" -gt 0 ] || { echo "the PR changes nothing"; exit 1; }
git -C "$ROOT" diff --shortstat "$MB" "$HEAD"

# ---- 1. static gate: the diff is read, nothing is run ---------------------------------------
# A path that changes what code runs, how it is built, or what the project trusts.
is_hold_path() {
  case "$1" in
    Cargo.toml|*/Cargo.toml|Cargo.lock|*/Cargo.lock|build.rs|*/build.rs|deny.toml|rust-toolchain*|\
    .cargo/*|.github/*|.claude/*|.gitattributes|.gitmodules|AGENTS.md|CONTRIBUTING.md|\
    scripts/*|*.pth|Makefile|*/Makefile) return 0 ;;
  esac
  return 1
}
say "static gate (nothing is run)"
for f in "${FILES[@]}"; do
  if is_hold_path "$f"; then HOLDS+=("$f"); fi
done
[ "${#HOLDS[@]}" -eq 0 ] || printf 'HOLD  needs a person to read these lines: %s\n' "${HOLDS[*]}"

if git -C "$ROOT" diff --numstat "$MB" "$HEAD" | grep -q '^-	-	'; then
  WARNS+=("a binary file is added or changed"); fi
printf '%s\n' "${FILES[@]}" | grep -qx CHANGELOG.md && WARNS+=("CHANGELOG.md is edited; CONTRIBUTING says the PR title is the release note")
CHANGED_LINES=$(git -C "$ROOT" diff --numstat "$MB" "$HEAD" | awk '{a+=$1;d+=$2} END{print a+d}')
[ "$CHANGED_LINES" -le 800 ] || WARNS+=("$CHANGED_LINES changed lines: ask for smaller pull requests")
printf '%s' "$BODY" | grep -qiE '(^|[^a-z])(ai|llm|claude|codex|copilot|chatgpt|gpt)([^a-z]|$)' \
  || WARNS+=("the PR text does not say whether AI wrote the code (CONTRIBUTING asks for it)")

SRC=(); TESTS_TOUCHED=0
for f in "${FILES[@]}"; do
  case "$f" in
    crates/*/tests/*|tests/*) TESTS_TOUCHED=1 ;;
    crates/*/src/*.rs|crates/*/src/*/*.rs|src/*.rs) SRC+=("$f") ;;
  esac
done
if [ "${#SRC[@]}" -gt 0 ] && [ "$TESTS_TOUCHED" -eq 0 ]; then
  git -C "$ROOT" diff -U0 "$MB" "$HEAD" -- "${SRC[@]}" | grep -q '^+.*#\[test\]' \
    || FAILS+=("source changed and no test was added")
fi

# Lines to read with care. Information, not a verdict: a person decides.
ADDED=$(git -C "$ROOT" diff -U0 "$MB" "$HEAD" -- . ':!*.md' | grep -E '^\+[^+]' || true)
WATCH='unsafe|Command::new|process::Command|curl |wget |Invoke-WebRequest|Invoke-Expression|(^|[^a-z])(iwr|irm) |https?://|base64|(^|[^a-z])eval|chmod|rm -rf|sudo|\.ssh|/etc/|GITHUB_TOKEN|API_KEY|SECRET|TcpStream|UdpSocket|reqwest|ureq|include_bytes'
HITS=$(printf '%s\n' "$ADDED" | grep -E "$WATCH" || true)
if [ -n "$HITS" ]; then echo "READ  added lines that touch the system or the network:"; printf '%s\n' "$HITS" | cut -c1-160 | head -25; fi

if command -v gitleaks >/dev/null; then
  gitleaks git --redact --no-banner --log-opts "$MB..$HEAD" "$ROOT" >/dev/null 2>&1 \
    && echo "ok    gitleaks: no secret in the new commits" || FAILS+=("gitleaks found a secret in the new commits")
else NOTES+=("gitleaks is not installed: secrets were not scanned"); fi

if [ "${#HOLDS[@]}" -gt 0 ] && [ "$ALLOW_HOLD" -eq 0 ]; then
  say "HELD: nothing was built or run"
  echo "Read the HOLD lines in the diff, then run again with --allow-hold."
  [ "${#FAILS[@]}" -eq 0 ] || printf 'also failed: %s\n' "${FAILS[@]}"
  exit 3
fi
[ "${#FAILS[@]}" -eq 0 ] || { say "FAILED before running anything"; printf '  - %s\n' "${FAILS[@]}"; exit 1; }

# ---- 2. the result of the merge, in a throwaway work tree --------------------------------------
say "work tree = base + the PR (what would land)"
WT=$RUN/wt
git -C "$ROOT" worktree add -q --detach "$WT" "$BASE"
GIT_ID=(-c user.name=review -c user.email=review@localhost -c commit.gpgsign=false)
git -C "$WT" "${GIT_ID[@]}" merge -q --no-edit "$HEAD" >/dev/null 2>&1 \
  || { echo "does not merge into the base cleanly: ask the author to rebase"; exit 1; }

# Fetching downloads crates but runs no code. It happens here, with the network, once.
export CARGO_HOME=$CACHE/cargo
( cd "$WT" && cargo fetch --locked ) >/dev/null 2>&1 \
  || { echo "cargo fetch --locked failed (the lockfile does not match the manifests)"; exit 1; }
TC=$(cd "$WT" && rustup which cargo 2>/dev/null || command -v cargo)
RUSTUP_HOME_DIR=${RUSTUP_HOME:-$HOME/.rustup}
export CARGO_TARGET_DIR=$RUN/target

# Run a command in the sandbox: no network, read-only system, empty home, git without the user's
# config and with a fixed identity (the tests make repositories and commit), writable: the work
# tree and the target folder only.
sandbox() {
  local dir=$1; shift
  bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --tmpfs "$HOME" \
    --ro-bind "$RUSTUP_HOME_DIR" "$RUSTUP_HOME_DIR" --ro-bind "$(dirname "$TC")" "$(dirname "$TC")" \
    --ro-bind "$CARGO_HOME" "$CARGO_HOME" --bind "$CARGO_TARGET_DIR" "$CARGO_TARGET_DIR" --bind "$dir" "$dir" \
    --unshare-all --die-with-parent --chdir "$dir" \
    --setenv HOME "$HOME" --setenv PATH "$(dirname "$TC"):/usr/bin:/bin" \
    --setenv CARGO_HOME "$CARGO_HOME" --setenv CARGO_TARGET_DIR "$CARGO_TARGET_DIR" \
    --setenv RUSTUP_HOME "$RUSTUP_HOME_DIR" --setenv CARGO_NET_OFFLINE true \
    --setenv GIT_CONFIG_GLOBAL /dev/null --setenv GIT_CONFIG_SYSTEM /dev/null \
    --setenv GIT_AUTHOR_NAME review --setenv GIT_AUTHOR_EMAIL review@localhost \
    --setenv GIT_COMMITTER_NAME review --setenv GIT_COMMITTER_EMAIL review@localhost \
    "$@"
}
mkdir -p "$CARGO_TARGET_DIR"

gate() { # name, command...: prints the last lines only when it fails
  local name=$1; shift
  say "$name"
  if "$@" >"$RUN/gate.log" 2>&1; then echo "ok    $name"; else tail -40 "$RUN/gate.log"; FAILS+=("$name"); fi
}
gate "cargo fmt --check" sandbox "$WT" cargo fmt --check
gate "cargo clippy -D warnings" sandbox "$WT" cargo clippy --frozen --all-targets -- -D warnings

say "cargo test, $REPEAT run(s)"
PASSED=0
for i in $(seq 1 "$REPEAT"); do
  if sandbox "$WT" cargo test --frozen --workspace --no-fail-fast >"$RUN/test$i.log" 2>&1; then
    PASSED=$((PASSED+1)); echo "run $i: pass"
  else echo "run $i: FAIL"; grep -E '^test .* FAILED|panicked' "$RUN/test$i.log" | sort -u | head -8; fi
done
if [ "$PASSED" -eq "$REPEAT" ]; then echo "ok    tests passed $REPEAT of $REPEAT"
elif [ "$PASSED" -eq 0 ]; then FAILS+=("the tests fail")
else FAILS+=("FLAKY: the tests passed $PASSED of $REPEAT runs"); fi

if command -v cargo-deny >/dev/null; then
  gate "cargo deny check (warnings such as duplicate crates are not failures)" bash -c 'cd "$1" && cargo deny check' _ "$WT"
else NOTES+=("cargo-deny is not installed: licences and advisories were not checked"); fi

# ---- 3. do the new tests fail without the source change? ---------------------------------------
if [ "${#SRC[@]}" -gt 0 ] && [ "$PASSED" -gt 0 ]; then
  say "put the base version of the changed source back: the tests must now fail"
  for f in "${SRC[@]}"; do
    if git -C "$WT" cat-file -e "$MB:$f" 2>/dev/null; then git -C "$WT" checkout -q "$MB" -- "$f"
    else rm -f "$WT/$f"; fi
  done
  if sandbox "$WT" cargo test --frozen --workspace --no-fail-fast >"$RUN/without.log" 2>&1; then
    if [ "$TESTS_TOUCHED" -eq 1 ]; then
      WARNS+=("the tests PASS without the source change: they do not test the fix")
    else
      NOTES+=("the new tests are inside the changed source files (or only run on another platform), so the check that they fail without the fix could not tell: check by hand")
    fi
  else
    echo "ok    the tests fail without the change: $(grep -E '^test .* FAILED' "$RUN/without.log" | sort -u | wc -l | tr -d ' ') failed test(s), or it did not build"
  fi
fi

# ---- 4. result ------------------------------------------------------------------------------
for f in "${FILES[@]}"; do
  case "$f" in *.ps1) NOTES+=("$f runs only on Windows: not proven here; rely on the Windows CI and the author's evidence") ;; esac
done
if git -C "$ROOT" diff -U0 "$MB" "$HEAD" | grep -qE '^\+.*(cfg\(windows\)|cfg!\(windows\)|Os::Windows)'; then
  NOTES+=("some new code runs only on Windows: its tests did not run here; rely on the Windows CI and the author's evidence"); fi
NOTES+=("how a terminal screen looks is not tested here: look at it yourself")

say "result for $HEAD"
[ "${#WARNS[@]}" -eq 0 ] || printf 'WARN  %s\n' "${WARNS[@]}"
printf 'NOTE  %s\n' "${NOTES[@]}"
if [ "${#FAILS[@]}" -gt 0 ]; then printf 'FAIL  %s\n' "${FAILS[@]}"; exit 1; fi
echo "PASS  every gate passed (read the READ and WARN lines before you merge)"
[ "$MODE" = pr ] && echo "merge only what was tested:  gh pr merge $PR --squash --match-head-commit $HEAD"
exit 0
