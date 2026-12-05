#!/usr/bin/env bash
# End-to-end check of the terminal app in a real (detached) tmux terminal: keys, mouse, help, resize,
# quit. Nothing outside a temporary folder is written, and no real agent runs: the main session has
# fake `herdr`, `claude` and `codex` first on PATH, so the Verify step's live checks are a
# `sleep 60174` that quitting must kill.
# Usage: cargo build && scripts/tui-e2e.sh      (IGRIS=/path/to/igris to test another binary)
set -euo pipefail
BIN=${IGRIS:-target/debug/igris}
[ -x "$BIN" ] || { echo "no binary at $BIN: run cargo build first"; exit 2; }
BIN=$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")
S=igris-e2e-$$
REPO=$(mktemp -d)
HOME_DIR=$(mktemp -d)
FAKES=$(mktemp -d)
trap 'tmux kill-session -t "$S" 2>/dev/null || true; rm -rf "$REPO" "$HOME_DIR" "$FAKES"' EXIT
# Fakes: the scan's probes answer at once (not logged in); the live check of an agent sleeps; Herdr
# answers its version.
printf '#!/bin/sh\ncase "$1" in -p) exec sleep 60174 ;; *) echo claude; exit 1 ;; esac\n' > "$FAKES/claude"
printf '#!/bin/sh\ncase "$1" in exec) exec sleep 60174 ;; *) echo codex; exit 1 ;; esac\n' > "$FAKES/codex"
printf '#!/bin/sh\necho "herdr 0.9.1"\n' > "$FAKES/herdr"
chmod +x "$FAKES/claude" "$FAKES/codex" "$FAKES/herdr"
git -C "$REPO" init -q -b main

screen() { tmux capture-pane -t "$S" -p; }
fail() { echo "FAIL: $1"; echo "---- screen ----"; screen; exit 1; }
wait_for() { # pattern, seconds
  for _ in $(seq 1 $((${2:-10} * 10))); do screen | grep -q -- "$1" && return 0; sleep 0.1; done
  fail "waited for '$1'"
}
gone() { # pattern, seconds
  for _ in $(seq 1 $((${2:-5} * 10))); do screen | grep -q -- "$1" || return 0; sleep 0.1; done
  fail "'$1' should be gone"
}
click() { tmux send-keys -t "$S" -l "$(printf '\033[<0;%s;%sM\033[<0;%s;%sm' "$1" "$2" "$1" "$2")"; }
wheel_down() { tmux send-keys -t "$S" -l "$(printf '\033[<65;%s;%sM' "$1" "$2")"; }

# Without a terminal the app prints usage and exits 2: it never waits for input.
code=0
"$BIN" </dev/null >/dev/null 2>&1 || code=$?
[ "$code" = 2 ] || { echo "FAIL: no terminal: expected exit 2, got $code"; exit 1; }
echo "ok  no terminal: usage and exit 2"

tmux new-session -d -s "$S" -x 100 -y 30 \
  "env PATH=$FAKES:\$PATH HOME=$HOME_DIR COLORTERM=truecolor '$BIN' --home --repo '$REPO'; echo EXIT=\$?; sleep 60"

wait_for "▀█▀ █▀▀ █▀█" 10   # the wordmark
wait_for "Pipeline" 5       # the tab strip
wait_for "No tasks yet" 5   # --home opens Home
echo "ok  --home opens Home"
tmux send-keys -t "$S" 1
wait_for "optional" 60          # the scan finished: the count chips are on screen
echo "ok  wordmark, tabs, scan"
wait_for "Runs on your machine" 5   # the second line of the top band
wait_for "Setup" 5          # the step rail and its progress
echo "ok  the privacy line and the step rail"

tmux send-keys -t "$S" 2;   wait_for "managers" 5
echo "ok  2 opens the Tools step"
tmux send-keys -t "$S" 3;   wait_for "Check command" 5
echo "ok  3 opens the Pipeline form"
tmux send-keys -t "$S" '?'; wait_for "How setup works" 5
screen | grep -q "Press r after changes outside setup" || fail "help omits the scan key hint"
screen | grep -q "Press r to scan again, then recheck tools" || fail "help omits the Verify key hint"
tmux send-keys -t "$S" Escape; gone "How setup works" 5
echo "ok  ? opens help, Esc closes it"
tmux send-keys -t "$S" ']'; wait_for "Verify ·" 5
tmux send-keys -t "$S" '[';  wait_for "Check command" 5
echo "ok  ] and [ change screen (] from Pipeline opens Verify)"

# Mouse. At 100x30 the steps are a rail: rows 6 to 12 (the wordmark band takes rows 1 to 4, then a rule; row 6 is Home).
# Verify can start checks from the latest scan. Herdr can pass while the fake agents keep running.
click 10 10; wait_for "Verify ·" 5                      # Verify
click 10 11; wait_for "Review is locked" 5              # The notice stays visible while agent checks run
click 10 12; wait_for "Run the checks again" 5          # Test is not locked
click 10 7; wait_for "optional" 5                       # Scan
echo "ok  click on a step switches screen, and Review is locked until the tools pass"
tmux send-keys -t "$S" 3; wait_for "Check command" 5
wheel_down 20 12; wait_for "▌ Base branch" 5
echo "ok  the wheel moves the focus"

tmux resize-window -t "$S" -x 70 -y 20; wait_for "at least 80x24" 5
tmux resize-window -t "$S" -x 100 -y 30; wait_for "Check command" 5
echo "ok  too small a window says so, and recovers"
tmux resize-window -t "$S" -x 90 -y 30; wait_for "/6 done" 5   # under 100 columns the rail is a strip
tmux resize-window -t "$S" -x 100 -y 30; wait_for "Setup" 5
echo "ok  under 100 columns the rail becomes a strip, and back"

# Verify started the live checks of the chosen agents (the fakes sleep): they are running now.
started=0
for _ in $(seq 1 100); do pgrep -f "sleep 60174" >/dev/null && { started=1; break; }; sleep 0.1; done
[ "$started" = 1 ] || fail "Verify never started its live checks"
echo "ok  Verify starts the live checks of the chosen tools"
tmux send-keys -t "$S" q;   wait_for "EXIT=0" 5
echo "ok  q exits with code 0"
# The live checks that Verify started are still running when q is pressed: quitting must kill them.
gone_process() { # pattern, seconds
  for _ in $(seq 1 $((${2:-5} * 10))); do pgrep -f "$1" >/dev/null || return 0; sleep 0.1; done
  return 1
}
gone_process "sleep 60174" 5 || { pkill -f "sleep 60174" || true; echo "FAIL: a live check outlived q"; exit 1; }
echo "ok  quitting kills the live checks Verify started"

# Closing the terminal must end igris. It once kept running at about 45% CPU on a dead terminal.
HUP_REPO=$(mktemp -d)
git -C "$HUP_REPO" init -q -b main
tmux new-session -d -s "$S-hup" -x 100 -y 30 "env HOME=$HOME_DIR COLORTERM=truecolor '$BIN' --home --repo '$HUP_REPO'; sleep 30"
for _ in $(seq 1 100); do tmux capture-pane -t "$S-hup" -p | grep -q "Pipeline" && break; sleep 0.1; done
tmux kill-session -t "$S-hup"
ended=0
for _ in $(seq 1 30); do pgrep -f -- "--repo $HUP_REPO" >/dev/null || { ended=1; break; }; sleep 0.1; done
if [ "$ended" != 1 ]; then pkill -f -- "--repo $HUP_REPO" || true; rm -rf "$HUP_REPO"; echo "FAIL: igris kept running after its terminal closed"; exit 1; fi
rm -rf "$HUP_REPO"
echo "ok  closing the terminal ends igris"

# Closing the terminal must also kill a running live check. The fake `claude` answers the scan's probes
# at once and sleeps for its one check call, so a left-over `sleep 60173` means the job outlived igris.
FAKE=$(mktemp -d)
printf '#!/bin/sh\ncase "$1" in -p) exec sleep 60173 ;; *) echo claude; exit 1 ;; esac\n' > "$FAKE/claude"
chmod +x "$FAKE/claude"
JOB_REPO=$(mktemp -d)
git -C "$JOB_REPO" init -q -b main
tmux new-session -d -s "$S-job" -x 100 -y 30 "env PATH=$FAKE:\$PATH HOME=$HOME_DIR COLORTERM=truecolor '$BIN' --home --repo '$JOB_REPO'; sleep 30"
for _ in $(seq 1 600); do tmux capture-pane -t "$S-job" -p | grep -q "No tasks yet" && break; sleep 0.1; done
tmux send-keys -t "$S-job" 1
for _ in $(seq 1 600); do tmux capture-pane -t "$S-job" -p | grep -q "optional" && break; sleep 0.1; done
tmux send-keys -t "$S-job" 2 Tab c End Enter
for _ in $(seq 1 100); do pgrep -f "sleep 60173" >/dev/null && break; sleep 0.1; done
pgrep -f "sleep 60173" >/dev/null || { tmux capture-pane -t "$S-job" -p; rm -rf "$FAKE" "$JOB_REPO"; echo "FAIL: the live check never started"; exit 1; }
tmux kill-session -t "$S-job"
killed=0
for _ in $(seq 1 50); do pgrep -f "sleep 60173" >/dev/null || { killed=1; break; }; sleep 0.1; done
if [ "$killed" != 1 ]; then pkill -f "sleep 60173" || true; rm -rf "$FAKE" "$JOB_REPO"; echo "FAIL: a running check outlived its terminal"; exit 1; fi
rm -rf "$FAKE" "$JOB_REPO"
echo "ok  closing the terminal kills a running check"

# The whole walk, with fakes that answer at once: Scan, Tools (Terminal only), Pipeline (a command), Verify
# (every check passes and shows its latency), Review (unlocked: it writes igris.toml) and Test.
PASS=$(mktemp -d)
WALK=$(mktemp -d)
WHOME=$(mktemp -d)
git -C "$WALK" init -q -b main
printf '#!/bin/sh\ncase "$1" in -p) echo ok ;; *) echo claude; exit 1 ;; esac\n' > "$PASS/claude"
printf '#!/bin/sh\ncase "$1" in exec) echo ok ;; *) echo codex; exit 1 ;; esac\n' > "$PASS/codex"
printf '#!/bin/sh\necho "herdr 0.9.1"\n' > "$PASS/herdr"
chmod +x "$PASS/claude" "$PASS/codex" "$PASS/herdr"
W="$S-walk"
tmux new-session -d -s "$W" -x 100 -y 30 "env PATH=$PASS:\$PATH HOME=$WHOME COLORTERM=truecolor '$BIN' --home --repo '$WALK'; sleep 30"
walk_fail() { echo "FAIL: walk: $1"; tmux capture-pane -t "$W" -p; tmux kill-session -t "$W" 2>/dev/null || true; rm -rf "$PASS" "$WALK" "$WHOME"; exit 1; }
walk_wait() { # pattern, seconds
  for _ in $(seq 1 $((${2:-10} * 10))); do tmux capture-pane -t "$W" -p | grep -q -- "$1" && return 0; sleep 0.1; done
  walk_fail "waited for '$1'"
}
walk_wait "No tasks yet" 10
tmux send-keys -t "$W" 1
walk_wait "optional" 60
tmux send-keys -t "$W" 2;                 walk_wait "managers" 5
tmux send-keys -t "$W" Tab Tab Tab Tab;   walk_wait "Assistant ·" 5
tmux send-keys -t "$W" Down Down Down Down Down Enter; walk_wait "(•) ✓ Terminal only" 5
tmux send-keys -t "$W" 3;                 walk_wait "Check command" 5
tmux send-keys -t "$W" Enter;             sleep 0.3
tmux send-keys -t "$W" -l "true";         tmux send-keys -t "$W" Enter
walk_wait "true" 5
tmux send-keys -t "$W" 4;                 walk_wait "Claude Code replied in" 20
walk_wait "Codex CLI replied in" 5
tmux send-keys -t "$W" 5;                 walk_wait "Write to" 5
# The Apply button glints: its colours move while its text stays the same.
apply_line=$(tmux capture-pane -t "$W" -p | grep -n "Apply" | head -1 | cut -d: -f1)
[ -n "$apply_line" ] || walk_fail "no Apply button on the Review screen"
apply_row() { tmux capture-pane -t "$W" -e -p | sed -n "${apply_line}p"; }
apply_frames=$(for _ in $(seq 1 40); do apply_row | md5sum; sleep 0.1; done | sort -u | wc -l)
[ "$apply_frames" -gt 1 ] || walk_fail "the Apply button does not glint"
echo "ok  the Apply button glints"
tmux send-keys -t "$W" Tab; sleep 0.3;    tmux send-keys -t "$W" Enter
for _ in $(seq 1 50); do [ -f "$WALK/igris.toml" ] && break; sleep 0.1; done
[ -f "$WALK/igris.toml" ] || walk_fail "Apply did not write igris.toml"
grep -q 'command = "true"' "$WALK/igris.toml" || walk_fail "igris.toml lacks the command"
tmux send-keys -t "$W" 6;                 walk_wait "Run the checks again" 10
tmux kill-session -t "$W"
ended=0
for _ in $(seq 1 30); do pgrep -f -- "--repo $WALK" >/dev/null || { ended=1; break; }; sleep 0.1; done
[ "$ended" = 1 ] || { pkill -f -- "--repo $WALK" || true; rm -rf "$PASS" "$WALK" "$WHOME"; echo "FAIL: igris kept running after the walk"; exit 1; }
rm -rf "$PASS" "$WALK" "$WHOME"
echo "ok  the whole walk: Tools, Pipeline, Verify (latency), Review unlocked and written, Test; no orphan"

# The guided chain (the first screen, slice 1): one question at a time with the hint under the options,
# Enter answers, Left goes back, q quits. The fake agents answer "not logged in" (worst case W3), so
# no option is the default and the row says what is missing.
CH="igris-e2e-c$$"
tmux new-session -d -s "$CH" -x 100 -y 30 \
  "env PATH=$FAKES:\$PATH HOME=$HOME_DIR COLORTERM=truecolor '$BIN' --repo '$REPO'; echo EXIT=\$?; sleep 30"
chain_fail() { echo "FAIL: chain: $1"; echo "---- screen ----"; tmux capture-pane -t "$CH" -p; tmux kill-session -t "$CH" 2>/dev/null || true; exit 1; }
chain_wait() { # pattern, seconds
  for _ in $(seq 1 $((${2:-10} * 10))); do tmux capture-pane -t "$CH" -p | grep -q -- "$1" && return 0; sleep 0.1; done
  chain_fail "waited for '$1'"
}
chain_wait "Assistant: how do you send tasks" 60
tmux capture-pane -t "$CH" -p | grep -q "A chat assistant lets you send tasks" || chain_fail "no Assistant reason"
tmux capture-pane -t "$CH" -p | grep -q "choose" || chain_fail "no hint under the options"
tmux capture-pane -t "$CH" -p | grep -q "Next:" && chain_fail "the Next banner is back"
tmux capture-pane -t "$CH" -p | grep -q "Workspace  *Herdr" || chain_fail "Workspace is not one line of history"
tmux capture-pane -t "$CH" -p | grep -q "Decision" && chain_fail "the Decision line is shown before the agents"
tmux send-keys -t "$CH" Enter; chain_wait "Builder: which agent" 5
tmux capture-pane -t "$CH" -p | grep -q "The builder works on a separate branch" || chain_fail "no Builder reason"
tmux capture-pane -t "$CH" -p | grep -q "Assistant  *Terminal only" || chain_fail "the answered Assistant is not in the history"
echo "ok  chain: the Assistant question first, the hint under it, no Next banner, Workspace and the answered Assistant as history"
tmux send-keys -t "$CH" Down Enter; chain_wait "Reviewer: which agent reviews" 5
tmux capture-pane -t "$CH" -p | grep -q "A second tool reads the builder's changes" || chain_fail "no Reviewer reason"
tmux capture-pane -t "$CH" -p | grep -q "Builder  " || chain_fail "the answered Builder is not in the history"
tmux send-keys -t "$CH" Left; chain_wait "Builder: which agent" 5
tmux send-keys -t "$CH" Enter; chain_wait "Reviewer: which agent reviews" 5
tmux send-keys -t "$CH" Escape; chain_wait "Builder: which agent" 5
tmux send-keys -t "$CH" Left; chain_wait "Assistant: how do you send tasks" 5
tmux send-keys -t "$CH" Left; sleep 0.3
tmux capture-pane -t "$CH" -p | grep -q "Assistant: how do you send tasks" || chain_fail "Left on the first question must stay put"
tmux send-keys -t "$CH" Enter; chain_wait "Builder: which agent" 5
echo "ok  chain: Enter answers, Left and Esc go back, the first question stays put"
# The call to action's glint moves in a truecolor terminal while its text stays the same.
glint() { for _ in $(seq 1 40); do tmux capture-pane -t "$CH" -e -p | grep "Use " | md5sum; sleep 0.1; done | sort -u | wc -l; }
plain_use() { for _ in 1 2 3 4 5 6; do tmux capture-pane -t "$CH" -p | grep "Use "; sleep 0.4; done | sort -u | wc -l; }
[ "$(glint)" -gt 1 ] || chain_fail "the glint does not move over the call to action"
[ "$(plain_use)" -eq 1 ] || chain_fail "the call to action's text changes while the glint moves"
echo "ok  chain: the glint moves and the text does not change"
tmux send-keys -t "$CH" q; chain_wait "EXIT=0" 5
tmux kill-session -t "$CH" 2>/dev/null || true
echo "ok  chain: q quits with exit 0"
# Ctrl-C quits too, in a real terminal.
tmux new-session -d -s "$CH" -x 100 -y 30 \
  "env PATH=$FAKES:\$PATH HOME=$HOME_DIR COLORTERM=truecolor '$BIN' --repo '$REPO'; echo EXIT=\$?; sleep 30"
chain_wait "Assistant: how do you send tasks" 60
tmux send-keys -t "$CH" C-c; chain_wait "EXIT=0" 5
tmux kill-session -t "$CH" 2>/dev/null || true
echo "ok  chain: Ctrl-C quits with exit 0"

# Install and connect in the chain (slice 2). No installer is ever run here.
# A: Claude Code is not on PATH: choosing it opens its install question with the vendor's install
#    line to copy (never run) and one way out, and Left goes back.
mkdir -p "$FAKES/a" "$FAKES/b"
printf '#!/bin/sh\necho "herdr 0.9.1"\n' > "$FAKES/a/herdr"
printf '#!/bin/sh\necho "Logged in using ChatGPT" >&2\n' > "$FAKES/a/codex"
cp "$FAKES/a/herdr" "$FAKES/b/herdr"; cp "$FAKES/a/codex" "$FAKES/b/codex"
chmod +x "$FAKES/a/herdr" "$FAKES/a/codex" "$FAKES/b/herdr" "$FAKES/b/codex"
start_chain() { # directory with the fakes, then the rest of PATH (default: the system folders)
  tmux new-session -d -s "$CH" -x 120 -y 36 \
    "env -u TYPESAFE_API_KEY PATH=$1${2-:/usr/bin:/bin} HOME=$HOME_DIR COLORTERM=truecolor '$BIN' --repo '$REPO'; echo EXIT=\$?; sleep 30"
}
start_chain "$FAKES/a"
chain_wait "Assistant: how do you send tasks" 60
tmux send-keys -t "$CH" Enter; chain_wait "Builder: which agent" 5
tmux send-keys -t "$CH" Down Enter; chain_wait "Install: Claude Code is not installed" 5
tmux capture-pane -t "$CH" -p | grep -q "claude.ai/install.sh" || chain_fail "no install line to copy for an agent that installs by script"
tmux capture-pane -t "$CH" -p | grep -q "Copy the command" || chain_fail "no copy choice for a vendor script"
tmux capture-pane -t "$CH" -p | grep -q "Choose another agent" || chain_fail "no way out of the install question"
tmux send-keys -t "$CH" Left; chain_wait "Builder: which agent" 5
tmux send-keys -t "$CH" q; chain_wait "EXIT=0" 5
tmux kill-session -t "$CH" 2>/dev/null || true
echo "ok  chain: a missing agent opens its install question with the line to copy; Left goes back"
# A mouse: a click on the action row confirms, a click on an answered line asks that question again.
click() { # column, row (1-based): a left press and release as the terminal sends them
  tmux send-keys -t "$CH" -l $'\033[<0;'"$1;$2"$'M'; sleep 0.1; tmux send-keys -t "$CH" -l $'\033[<0;'"$1;$2"$'m'
}
row_of() { tmux capture-pane -t "$CH" -p | grep -n "$1" | head -1 | cut -d: -f1; }
start_chain "$FAKES/a"
chain_wait "Assistant: how do you send tasks" 60
click 6 "$(row_of 'Enter  Use')"; chain_wait "Builder: which agent" 5
click 8 "$(row_of 'Assistant  ')"; chain_wait "Assistant: how do you send tasks" 5
tmux send-keys -t "$CH" q; chain_wait "EXIT=0" 5
tmux kill-session -t "$CH" 2>/dev/null || true
echo "ok  chain: a click on the action row confirms and a click on an answered line goes back"
# B: Claude Code is installed but logged out: after both answers the Connect question offers the
#    login and a live check; the fake check answers at once and the chain reaches its end.
cat > "$FAKES/b/claude" <<'FAKE'
#!/bin/sh
case "$1" in
  -p) echo ok ;;
  auth) echo '{"loggedIn":false}' ;;
  *) exit 1 ;;
esac
FAKE
chmod +x "$FAKES/b/claude"
start_chain "$FAKES/b"
chain_wait "Assistant: how do you send tasks" 60
tmux send-keys -t "$CH" Enter; chain_wait "Builder: which agent" 5
tmux send-keys -t "$CH" Down Enter; chain_wait "Reviewer: which agent reviews" 5
tmux send-keys -t "$CH" Enter; chain_wait "Connect: make Claude Code ready" 5
tmux capture-pane -t "$CH" -p | grep -q "Log in" || chain_fail "the Connect question has no Log in"
tmux send-keys -t "$CH" Down Down Down; chain_wait "Enter  Check Claude Code" 5
tmux send-keys -t "$CH" Enter; chain_wait "Decision: what decides how risky a task is" 20
tmux capture-pane -t "$CH" -p | grep -q "This decides whether a task needs your approval" || chain_fail "no Decision reason"
tmux capture-pane -t "$CH" -p | grep -q "replied in" || chain_fail "no latency line after the live check"
tmux capture-pane -t "$CH" -p | grep -q "needs TYPESAFE_API_KEY" || chain_fail "Jev does not say it needs its key"
tmux send-keys -t "$CH" Enter; chain_wait "Checks: which command proves the work is done" 5
tmux capture-pane -t "$CH" -p | grep -q "Your check command, not the agent's say-so" || chain_fail "no Checks reason"
tmux capture-pane -t "$CH" -p | grep -q "Decision *Rules" || chain_fail "no Decision line after the question"
tmux capture-pane -t "$CH" -p | grep -q "Terminal only" || chain_fail "the Assistant answer is not in the history"
tmux capture-pane -t "$CH" -p | grep -q "These paths need your approval" || chain_fail "the risky paths are not shown on the Checks question"
echo "ok  chain: Connect offers the login and a live check, and a passed check reaches the Pipeline question"
# The repository has no known test file, so the only row is "Type my own command". `q` and `r` are
# letters in the field (the command below contains both), Enter stores it, and nothing is run.
tmux capture-pane -t "$CH" -p | grep -q "Type my own command" || chain_fail "no typing row on the Pipeline question"
tmux send-keys -t "$CH" Enter; chain_wait "type the command that proves the work is done" 5
tmux send-keys -t "$CH" -l "make qr"; chain_wait "make qr" 5
tmux capture-pane -t "$CH" -p | grep -q "EXIT=" && chain_fail "q quit the app while typing"
tmux send-keys -t "$CH" Enter; chain_wait "Test tools: make sure every tool you chose works" 5
tmux capture-pane -t "$CH" -p | grep -q "Checks  *make qr" || chain_fail "the typed command is not in the history"
echo "ok  chain: a typed command (with q and r in it) is stored and opens Verify; nothing is run"
# Verify: Check all runs the fakes' live checks (they answer at once); Continue appears when they pass.
tmux send-keys -t "$CH" Enter; chain_wait "Enter  Continue" 20
tmux capture-pane -t "$CH" -p | grep -q "replied in" || chain_fail "no result on the Verify rows"
tmux send-keys -t "$CH" Enter; chain_wait "Save: write these answers to igris.toml" 5
tmux capture-pane -t "$CH" -p | grep -q "Test tools  *3 tools" || chain_fail "Test tools is not in the history"
echo "ok  chain: Verify checks every tool live and Continue appears when they pass"
# Link: the diff shows the typed command, nothing is on disk before the yes, one Enter writes it.
tmux capture-pane -t "$CH" -p | grep -q 'command = "make qr"' || chain_fail "the diff does not show the typed command"
[ ! -e "$REPO/igris.toml" ] || chain_fail "igris.toml exists before the yes"
tmux send-keys -t "$CH" Enter; chain_wait "Wrote " 5
grep -q 'command = "make qr"' "$REPO/igris.toml" || chain_fail "igris.toml lacks the typed command"
tmux capture-pane -t "$CH" -p | grep -q "Enter  Continue" || chain_fail "no Continue after the write"
tmux send-keys -t "$CH" Enter; chain_wait "Try it: run one small task" 20
tmux capture-pane -t "$CH" -p | grep -q "Save  *igris.toml" || chain_fail "Save is not in the history"
echo "ok  chain: Link shows the diff and writes only after Enter"
# Test: the doctor's checks start by themselves; the sample is a real model call, so it is skipped
# here. A failing check is shown and never stops the question.
chain_wait "Run the sample task" 30
tmux capture-pane -t "$CH" -p | grep -q "spends your agents. quota" || chain_fail "the sample row does not say what it uses"
tmux send-keys -t "$CH" Down Enter; chain_wait "Setup is done" 5
tmux capture-pane -t "$CH" -p | grep -q "igris run --task" || chain_fail "Done has no run command"
tmux capture-pane -t "$CH" -p | grep -q "igris continue <id>" || chain_fail "Done has no continue command"
tmux capture-pane -t "$CH" -p | grep -q "Chat later" || chain_fail "Done has no chat-later line for the terminal-only assistant"
tmux capture-pane -t "$CH" -p | grep -q "Enter opens Home" || chain_fail "Done does not say Enter opens Home"
tmux send-keys -t "$CH" Left; chain_wait "Try it: run one small task" 5
echo "ok  chain: Test starts its checks, the sample is skippable, Done names the commands, Left walks back"
chain_wait "Run the sample task" 30; sleep 1
tmux send-keys -t "$CH" Down Enter; chain_wait "Setup is done" 5
tmux send-keys -t "$CH" Enter; chain_wait "No tasks yet" 5
tmux capture-pane -t "$CH" -p | grep -q "0 Home" || chain_fail "Home is not in the rail"
echo "ok  chain: Enter on Done opens Home"
tmux send-keys -t "$CH" q; chain_wait "EXIT=0" 5
tmux kill-session -t "$CH" 2>/dev/null || true
rm -f "$REPO/igris.toml" "$REPO/igris.toml.bak"

# Codex starts logged out. Its fake store succeeds only when given the exact test value on stdin.
mkdir -p "$FAKES/key"
cp "$FAKES/a/herdr" "$FAKES/key/herdr"
cat > "$FAKES/key/codex" <<'FAKE'
#!/bin/sh
case "$*" in
  'login status') echo "Not logged in" >&2 ;;
  'login --with-api-key')
    IFS= read -r key && [ "$key" = "sample-key-105" ] || exit 1
    touch "$HOME/key-store-ok"
    ;;
  'exec '*) [ -f "$HOME/key-store-ok" ] ;;
  *) exit 1 ;;
esac
FAKE
chmod +x "$FAKES/key/codex"
start_chain "$FAKES/key"
chain_wait "Assistant: how do you send tasks" 60
tmux send-keys -t "$CH" Enter; chain_wait "Builder: which agent" 5
tmux send-keys -t "$CH" Enter; chain_wait "Reviewer: which agent reviews" 5
tmux send-keys -t "$CH" Enter; chain_wait "Connect: make Codex CLI ready" 5
tmux send-keys -t "$CH" Down; chain_wait "Enter  Store a key" 5
tmux send-keys -t "$CH" Enter; chain_wait "Paste your key" 5
printf 'sample-key-105\n' | tmux load-buffer -b "$CH-key" -
tmux paste-buffer -p -d -b "$CH-key" -t "$CH"
chain_wait "Key: ••••••••••••••_" 5
key_absent() {
  if tmux capture-pane -t "$CH" -S - -p | grep -Fq "sample-key-105"; then
    echo "FAIL: chain: a key appeared in the terminal"
    tmux kill-session -t "$CH" 2>/dev/null || true
    exit 1
  fi
}
key_absent
tmux send-keys -t "$CH" Enter; chain_wait "Decision: what decides how risky a task is" 20
[ -f "$HOME_DIR/key-store-ok" ] || chain_fail "the fake Codex did not receive the key on stdin"
key_absent
tmux capture-pane -t "$CH" -p | grep -q "Builder *Codex CLI *replied in" || chain_fail "no result in the Builder history"
tmux send-keys -t "$CH" q; chain_wait "EXIT=0" 5
tmux kill-session -t "$CH" 2>/dev/null || true
echo "ok  chain: a pasted key is masked, reaches Codex on stdin, and stays out of the history"

# C: Herdr is not on PATH: its install is the one a runnable catalog command exists for. A fake `sh`
#    that only sleeps stands in for the installer (nothing is downloaded), so the install shows as
#    running, and quitting must end it.
mkdir -p "$FAKES/c"
printf '#!/bin/sh\nexec /usr/bin/sleep 61234\n' > "$FAKES/c/sh"
chmod +x "$FAKES/c/sh"
start_chain "$FAKES/c" ""   # nothing else on PATH: this machine's own herdr must not be found
chain_wait "Workspace: Herdr runs your agents" 60
tmux capture-pane -t "$CH" -p | grep -q "Separate panes let you watch each tool and step in" || chain_fail "no Workspace reason"
tmux capture-pane -t "$CH" -p | grep -q "Install Herdr in the background" || chain_fail "no Herdr install offer"
tmux send-keys -t "$CH" Enter; chain_wait "Installing Herdr: 00:0" 10
pgrep -f "^/usr/bin/sleep 61234$" >/dev/null || chain_fail "the install job is not running"
tmux send-keys -t "$CH" q; chain_wait "EXIT=0" 5
gone=0
for _ in $(seq 1 30); do pgrep -f "^/usr/bin/sleep 61234$" >/dev/null || { gone=1; break; }; sleep 0.1; done
[ "$gone" = 1 ] || { pkill -f "^/usr/bin/sleep 61234$" || true; chain_fail "quitting left the install running"; }
tmux kill-session -t "$CH" 2>/dev/null || true
echo "ok  chain: the Herdr install runs as a job, shows its clock, and quitting ends it"

# Motion: the wordmark sheen moves in a truecolor terminal and stands still with IGRIS_NO_MOTION=1.
distinct_frames() { # extra environment, for example IGRIS_NO_MOTION=1
  local sess="igris-e2e-m$$"
  tmux new-session -d -s "$sess" -x 100 -y 30 "env HOME=$HOME_DIR COLORTERM=truecolor $1 '$BIN' --home --repo '$REPO'; sleep 30"
  for _ in $(seq 1 600); do tmux capture-pane -t "$sess" -p | grep -q "No tasks yet" && break; sleep 0.1; done
  local n
  n=$(for _ in 1 2 3 4; do tmux capture-pane -t "$sess" -e -p | head -4 | md5sum; sleep 0.7; done | sort -u | wc -l)
  tmux kill-session -t "$sess" 2>/dev/null || true
  echo "$n"
}
moving=$(distinct_frames "")
still=$(distinct_frames "IGRIS_NO_MOTION=1")
[ "$moving" -gt 1 ] || { echo "FAIL: the sheen did not move ($moving distinct frames)"; exit 1; }
[ "$still" = 1 ] || { echo "FAIL: IGRIS_NO_MOTION=1 still moved ($still distinct frames)"; exit 1; }
echo "ok  the sheen moves, and IGRIS_NO_MOTION=1 stops it"
echo "tui-e2e: all checks passed"
