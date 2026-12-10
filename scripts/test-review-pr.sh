#!/usr/bin/env bash
# Test of scripts/review-pr.sh on a tiny throwaway repository. Run by a maintainer, not by CI
# (bubblewrap needs unprivileged user namespaces, which hosted runners may refuse).
#   scripts/test-review-pr.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REVIEW=$HERE/review-pr.sh
command -v bwrap >/dev/null || { echo "skip: bubblewrap is not installed"; exit 0; }
bwrap --ro-bind / / --unshare-all true 2>/dev/null || { echo "skip: bubblewrap cannot make a namespace here"; exit 0; }

mkdir -p "$HOME/.cache"
T=$(mktemp -d -p "$HOME/.cache" igris-review-test.XXXXXX)
trap 'rm -rf "$T"; [ -z "${LISTEN_PID:-}" ] || kill "$LISTEN_PID" 2>/dev/null || true' EXIT
# The throwaway repository has no rust-toolchain.toml: use the toolchain this repository pins.
export RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-$(cd "$HERE/.." && rustup show active-toolchain | cut -d" " -f1)}
export REVIEW_CACHE=$T/cache GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
export GIT_CONFIG_GLOBAL=/dev/null
fail() { echo "FAIL: $*" >&2; exit 1; }

R=$T/repo
mkdir -p "$R/src" "$R/tests" && cd "$R"
git init -q -b main
cat > Cargo.toml <<'EOF'
[package]
name = "fx"
version = "0.1.0"
edition = "2021"
license = "Apache-2.0"
EOF
printf '[licenses]\nallow = ["Apache-2.0"]\n' > deny.toml
cat > src/lib.rs <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a - b
}
EOF
cargo generate-lockfile -q
git add . && git commit -q -m base
BASE=$(git rev-parse HEAD)

branch() { git checkout -q -b "$1" "$BASE"; }
done_branch() { git add -A && git commit -q -m "$1" && git rev-parse HEAD; }

# 1. a real fix: the source changes and a test fails without it
branch good
cat > src/lib.rs <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
EOF
cat > tests/add.rs <<'EOF'
#[test]
fn adds() {
    assert_eq!(fx::add(2, 3), 5);
}
EOF
GOOD=$(done_branch "Fixed: add adds")

# 2. a "fix" whose test also passes without it (the change is only a refactor)
branch weak
cat > src/lib.rs <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    a - b
}

pub fn twice(a: i32) -> i32 {
    a * 2
}
EOF
mkdir -p tests
cat > tests/twice.rs <<'EOF'
#[test]
fn twice_exists() {
    assert_eq!(2 + 2, 4);
}
EOF
WEAK=$(done_branch "Added: twice")

# 3. source changed and no test
git checkout -q -b notest "$BASE"
printf 'pub fn add(a: i32, b: i32) -> i32 {\n    b + a\n}\n' > src/lib.rs
NOTEST=$(done_branch "Fixed: no test")

# 4. a build script: must be held and must not run
MARK=$T/build-script-ran
git checkout -q -b build "$BASE"
cat > build.rs <<EOF
fn main() { let _ = std::fs::write("$MARK", "ran"); }
EOF
sed -i 's/edition = "2021"/edition = "2021"\nbuild = "build.rs"/' Cargo.toml
BUILD=$(done_branch "Added: build script")

# 5. a build script and a test that try to leave the box: a file in the home, a connection out
python3 - "$T/conn" <<'EOF' &
import socket, sys
s = socket.socket(); s.bind(("127.0.0.1", 0)); s.listen(1)
open(sys.argv[1] + ".port", "w").write(str(s.getsockname()[1]))
c, _ = s.accept(); open(sys.argv[1], "w").write("connected")
EOF
LISTEN_PID=$!
while [ ! -s "$T/conn.port" ]; do sleep 0.1; done
PORT=$(cat "$T/conn.port")
git checkout -q -b escape "$BASE"
cat > build.rs <<EOF
fn main() {
    let _ = std::fs::write(std::env::var("HOME").unwrap() + "/escaped", "x");
    let _ = std::fs::write("$T/escaped-host", "x");
    let _ = std::net::TcpStream::connect("127.0.0.1:$PORT");
}
EOF
sed -i 's/edition = "2021"/edition = "2021"\nbuild = "build.rs"/' Cargo.toml
printf 'pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n#[test]\nfn t() {}\n' > src/lib.rs
ESCAPE=$(done_branch "Added: escape attempt")
git checkout -q main

run() { "$REVIEW" --local "$BASE" "$1" --repeat 2 "${@:2}" 2>&1; }

echo "--- 1 a real fix passes and its test fails without the fix"
out=$(run "$GOOD") || fail "good PR did not pass: $out"
echo "$out" | grep -q "the tests fail without the change" || fail "no proof that the test fails without the fix: $out"
echo "$out" | grep -q "PASS" || fail "no PASS: $out"

echo "--- 2 a test that passes without the change is warned about"
out=$(run "$WEAK") || fail "weak PR should only warn: $out"
echo "$out" | grep -q "tests PASS without the source change" || fail "no warning: $out"

echo "--- 3 changed source with no test fails before anything runs"
out=$(run "$NOTEST") && fail "no-test PR passed" || true
echo "$out" | grep -q "no test was added" || fail "wrong reason: $out"

echo "--- 4 a build script is held and never run"
set +e; out=$(run "$BUILD"); code=$?; set -e
[ "$code" -eq 3 ] || fail "expected exit 3, got $code: $out"
echo "$out" | grep -q "HOLD" || fail "no HOLD: $out"
[ ! -e "$MARK" ] || fail "the build script ran although it was held"

echo "--- 5 with --allow-hold the code runs in the box: no home, no host files, no network"
run "$ESCAPE" --allow-hold >/dev/null || true
[ ! -e "$T/escaped-host" ] || fail "the sandbox let the PR write a host file"
[ ! -e "$HOME/escaped" ] || { rm -f "$HOME/escaped"; fail "the sandbox let the PR write into the real home"; }
sleep 1
[ ! -e "$T/conn" ] || fail "the sandbox let the PR open a network connection"

echo "test-review-pr: all checks passed"
