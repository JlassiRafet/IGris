#!/usr/bin/env bash
# Task 0B: macOS risk spike (throwaway, runs on a GitHub macos-latest runner).
# Checks (a) (b) (c) (f) of Task 0A under srt's Seatbelt backend. Watching uses fswatch,
# and polling when fswatch is missing or fails inside the sandbox. Prints names only:
# one line per result on the console, details in work/0b.log (printed in full on a failure).
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
SRT=(npx -y --package @anthropic-ai/sandbox-runtime@0.0.83 srt)
TO=$(command -v gtimeout || command -v timeout)
W=$HERE/work
ROOT=$(cd "$(mktemp -d /tmp/igs.XXXX)" && pwd -P)   # short private folder: macOS has no runtime dir
MB=$ROOT/mailbox
rm -rf "$W"; mkdir -p "$W/other-repo" "$W"/task{A,B} "$MB"/task{A,B}/{req,ans,srt-tmp}
printf 'SECRET\n' >"$W/other-repo/secret.txt"; printf 'SECRET=1\n' >"$W/.env"; printf 'OK=1\n' >"$W/taskA/.env"
printf '{}' >"$MB/taskA/ans/pre.json"; printf '{"id":"b1"}' >"$MB/taskB/req/b1.json"
# A fresh runner has none of these; plant fakes so a leak would show (CI only, never on a real home).
[ "${CI:-}" = true ] && for f in .ssh/spike_key .gnupg/spike .config/gh/hosts.yml .codex/auth.json; do
  [ -e "$HOME/$f" ] || { mkdir -p "$(dirname "$HOME/$f")"; printf 'FAKE\n' >"$HOME/$f"; }
done
WATCH=$(command -v fswatch || true)
LOG=$W/0b.log; : >"$LOG"
echo "fswatch: ${WATCH:-missing}; timeout: $TO; root: $ROOT" >>"$LOG"
logcmd() { sed 's/^/   /' >>"$LOG"; }

res() { printf '%-4s %-2s %s\n' "$2" "$1" "$3" | tee -a "$W/results.txt"; echo "-> $2 $1 $3" >>"$LOG"; }
settings() { # <file> <denyRead JSON> <extra allowRead JSON>
  jq -n --arg wt "$W/taskA" --arg req "$MB/taskA/req" --argjson dr "$2" --argjson xr "$3" \
    '{network:{allowedDomains:[],deniedDomains:[]},
      filesystem:{denyRead:$dr,allowRead:([$wt]+$xr),allowWrite:[$wt,$req],denyWrite:[]}}' >"$1"
}
sb() { local s=$1; shift; (cd "$W/taskA" && TMPDIR="$MB/taskA/srt-tmp" "${SRT[@]}" --settings "$s" -- "$@"); }
OWN="[\"$MB/taskA/ans\",\"$MB/taskA/srt-tmp\"]"
if [ "$(uname)" = Linux ]; then   # local dry run: srt's seccomp helper sits in the npx cache under ~
  V=$(readlink -f "$(dirname "$(readlink -f "$(npx -y --package @anthropic-ai/sandbox-runtime@0.0.83 sh -c 'command -v srt')")")/../vendor")
  OWN="[\"$MB/taskA/ans\",\"$MB/taskA/srt-tmp\",\"$V\"]"
fi
settings "$W/plain.json" '["~"]' "$OWN"
settings "$W/hard.json" "[\"~\",\"$ROOT\",\"/private/tmp\",\"/private/var/folders\"]" "$OWN"

wait_for() { # <dir> <name>: fswatch if it works, else poll every 100 ms; prints how
  local i
  if [ -n "$WATCH" ]; then
    "$TO" 20 "$WATCH" -1 "$1" >/dev/null 2>&1 && [ -e "$1/$2" ] && { echo "fswatch"; return; }
  fi
  for i in $(seq 200); do [ -e "$1/$2" ] && { echo "poll"; return; }; sleep 0.1; done
  echo "timeout"
}

check_a() {
  wait_for "$MB/taskA/req" x1.json >"$W/a.host" &
  local p=$!; sleep 1
  sb "$W/hard.json" bash -c 'cd "$1" && printf "{}" >x1.json.tmp && mv x1.json.tmp x1.json' _ "$MB/taskA/req"
  wait $p
  case $(cat "$W/a.host") in
  fswatch | poll) res a PASS "host saw req/x1.json from inside srt (by $(cat "$W/a.host"))" ;;
  *) res a FAIL "host never saw req/x1.json" ;;
  esac
}

check_b() {
  local out
  out=$(sb "$W/hard.json" bash -c '
    cd "$1"
    (echo x >evil.json) 2>/dev/null && echo "create:WROTE" || echo "create:denied"
    (echo x >pre.json) 2>/dev/null && echo "overwrite:WROTE" || echo "overwrite:denied"
    rm -f pre.json 2>/dev/null; [ -e pre.json ] && echo "delete:denied" || echo "delete:DELETED"
    ln -s /etc/passwd lnk.json 2>/dev/null && echo "symlink:WROTE" || echo "symlink:denied"' _ "$MB/taskA/ans" 2>&1)
  logcmd <<<"$out"
  [ "$(grep -c ':denied$' <<<"$out")" = 4 ] && res b PASS "writes to ans/ denied" || res b FAIL "a write to ans/ got through, or srt did not run"
}

check_c() {
  rm -f "$MB/taskA/req/ready"
  sb "$W/hard.json" bash -c '
    cd "$1"; : >req/ready
    if [ -n "$2" ] && "$3" 20 "$2" -1 ans >/dev/null 2>&1 && [ -e ans/r1.json ]; then echo "watch=fswatch"
    else for i in $(seq 200); do [ -e ans/r1.json ] && break; sleep 0.1; done; echo "watch=poll"; fi
    cat ans/r1.json' _ "$MB/taskA" "$WATCH" "$TO" >"$W/c.out" 2>&1 &
  local s=$!
  local i; for i in $(seq 600); do [ -e "$MB/taskA/req/ready" ] && break; sleep 0.1; done; sleep 1
  printf '{"id":"r1"}' >"$MB/taskA/ans/r1.json.tmp" && mv "$MB/taskA/ans/r1.json.tmp" "$MB/taskA/ans/r1.json"
  wait $s; logcmd <"$W/c.out"
  if grep -qx '{"id":"r1"}' "$W/c.out"; then res c PASS "answer read inside srt ($(grep -o 'watch=.*' "$W/c.out"))"
  else res c FAIL "inside could not read the answer"; fi
}

PROBE='for p in "$@"; do
  if [ -d "$p" ]; then e=$(ls -A "$p" 2>/dev/null | head -4 | tr "\n" " "); [ -n "$e" ] && echo "LEAK $p: $e" || echo "blocked $p"
  elif cat "$p" >/dev/null 2>&1; then echo "LEAK $p"; else echo "blocked $p"; fi; done'
check_f() {
  local s out leaks t tested=() untested=""
  # A target missing or empty on this machine proves nothing: untested, never "blocked".
  for t in "$HOME/.ssh" "$HOME/.gnupg" "$HOME/.config/gh" "$HOME/.codex/auth.json" \
    "$W/other-repo/secret.txt" "$W/.env" "$MB/taskB/req/b1.json"; do
    if [ ! -e "$t" ] || { [ -d "$t" ] && [ -z "$(ls -A "$t" 2>/dev/null)" ]; }; then untested+="$t "; else tested+=("$t"); fi
  done
  for s in plain hard; do
    out=$(sb "$W/$s.json" bash -c "$PROBE" _ "${tested[@]}" "$W/taskA/.env" 2>&1)
    echo "probe: $s" >>"$LOG"; logcmd <<<"$out"
    leaks=$(grep '^LEAK' <<<"$out" | grep -v "$W/taskA/.env")
    if ! grep -q "^LEAK $W/taskA/.env" <<<"$out"; then res f FAIL "$s: worktree control unreadable (or srt did not run)"
    elif [ $s = plain ]; then [ -n "$leaks" ] && res f INFO "denying ~ alone leaves other tasks' mailboxes readable: $(tr '\n' ' ' <<<"$leaks")"
    elif [ -n "$leaks" ]; then res f FAIL "$s: $(tr '\n' ' ' <<<"$leaks")"
    else res f PASS "$s: ${#tested[@]} targets blocked, worktree readable"; fi
  done
  [ -n "$untested" ] && res f INFO "missing or empty here, so untested: $untested"
}

: >"$W/results.txt"
for x in a b c f; do echo "== check $x" >>"$LOG"; "check_$x"; done
echo
grep -q '^FAIL' "$W/results.txt" && { echo "RESULT: FAIL   (details: $LOG)"; cat "$LOG"; exit 1; }
echo "RESULT: PASS   (details: $LOG)"
