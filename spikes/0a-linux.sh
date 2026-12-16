#!/usr/bin/env bash
# Task 0A: Linux risk spike (throwaway). Usage: spikes/0a-linux.sh [a b c d e f g h]
# Proves sandbox read limits, the approval mailbox (PLAN §3.3) and Claude inside srt.
# Prints only pass/fail lines and file names; it never prints a secret's content.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
SRT=(npx -y --package @anthropic-ai/sandbox-runtime@0.0.83 srt)
W=$HERE/work
MB=${XDG_RUNTIME_DIR:?}/igris-spike/mailbox
CLAUDE_BIN=${CLAUDE_BIN:-$(readlink -f "$HOME/.local/bin/claude")}
# srt's own seccomp helper lives in the npx cache under ~, so a denyRead of ~ hides it
SRT_VENDOR=$(readlink -f "$(dirname "$(readlink -f "$(npx -y --package @anthropic-ai/sandbox-runtime@0.0.83 sh -c 'command -v srt')")")/../vendor")
export DISABLE_TELEMETRY=1 DISABLE_ERROR_REPORTING=1 DISABLE_AUTOUPDATER=1

rm -rf "$W" "$MB"
mkdir -p "$W/bin" "$W/other-repo" "$W"/task{A,B} "$MB"/task{A,B}/{req,ans}
printf 'SECRET\n' >"$W/other-repo/secret.txt"
printf 'SECRET=1\n' >"$W/.env"          # outside the worktree
printf 'OK=1\n' >"$W/taskA/.env"        # inside the worktree: must stay readable
printf '{}' >"$MB/taskA/ans/pre.json"
printf '{}' >"$MB/taskB/ans/pre.json"
printf '{"id":"b1"}' >"$MB/taskB/req/b1.json"
trap 'pkill -f "inotifywait -m -q -e moved_to --format %f $MB" 2>/dev/null' EXIT

NOEXTRA='{}'
res() { printf '%-2s %-7s %s\n' "$1" "$2" "$3" | tee -a "$W/results.txt"; }

# settings <task> <file>; optional env: DR XR XW DW NET (JSON arrays), EXTRA (JSON object, deep-merged)
settings() {
  jq -n --arg wt "$W/$1" --arg req "$MB/$1/req" --arg vendor "${NOVENDOR:-$SRT_VENDOR}" \
    --argjson xr "${XR:-[]}" --argjson xw "${XW:-[]}" --argjson dw "${DW:-[]}" \
    --argjson dr "${DR:-[\"~\"]}" --argjson net "${NET:-[]}" --argjson extra "${EXTRA:-$NOEXTRA}" \
    '{network:{allowedDomains:$net,deniedDomains:[]},
      filesystem:{denyRead:$dr,allowRead:([$wt,$vendor]+$xr),allowWrite:([$wt,$req]+$xw),denyWrite:$dw}} * $extra' >"$2"
}
# srt's proxy bridge sockets go in TMPDIR: keep them in the task's own (re-allowed) folder,
# so /tmp and the runtime dir can be denied without cutting the network.
sb() { local t=$1 s=$2; shift 2; mkdir -p "$MB/$t/srt-tmp"; (cd "$W/$t" && TMPDIR="$MB/$t/srt-tmp" "${SRT[@]}" --settings "$s" -- "$@"); }

check_a() {
  settings taskA "$W/a.json"
  inotifywait -q -e moved_to --format %f -t 60 "$MB/taskA/req" >"$W/a.host" 2>&1 &
  local w=$!; sleep 0.5
  sb taskA "$W/a.json" bash -c 'cd "$1" && printf "{}" >x1.json.tmp && sync x1.json.tmp && mv x1.json.tmp x1.json' _ "$MB/taskA/req"
  wait $w
  if grep -qx x1.json "$W/a.host"; then res a pass "host inotifywait saw moved_to x1.json from inside srt"
  else res a FAIL "host saw: $(cat "$W/a.host")"; fi
}

check_b() {
  settings taskA "$W/a.json"
  local out
  out=$(sb taskA "$W/a.json" bash -c '
    cd "$1"
    (echo x >evil.json) 2>/dev/null && echo "create:WROTE" || echo "create:denied"
    (echo x >pre.json) 2>/dev/null && echo "overwrite:WROTE" || echo "overwrite:denied"
    rm -f pre.json 2>/dev/null; [ -e pre.json ] && echo "delete:denied" || echo "delete:DELETED"
    ln -s /etc/passwd lnk.json 2>/dev/null && echo "symlink:WROTE" || echo "symlink:denied"
    printf "{}" >../req/m.json; mv ../req/m.json ./m.json 2>/dev/null && echo "move-in:MOVED" || echo "move-in:denied"' _ "$MB/taskA/ans" 2>&1)
  echo "$out" | sed 's/^/   /'
  if [ "$(grep -c ':denied$' <<<"$out")" != 5 ]; then res b FAIL "not every write to ans/ was denied (or srt did not run)"
  else res b pass "create, overwrite, delete, symlink and move into ans/ all denied"; fi
}

check_c() {
  settings taskA "$W/a.json"
  rm -f "$MB/taskA/req/ready"
  sb taskA "$W/a.json" bash -c '
    cd "$1"
    inotifywait -q -e moved_to --format %f -t 60 ans & p=$!
    sleep 0.5; : >req/ready; wait $p
    cat ans/r1.json' _ "$MB/taskA" >"$W/c.out" 2>&1 &
  local s=$!
  until [ -e "$MB/taskA/req/ready" ]; do sleep 0.1; done
  printf '{"id":"r1","allow":true}' >"$MB/taskA/ans/r1.json.tmp" && mv "$MB/taskA/ans/r1.json.tmp" "$MB/taskA/ans/r1.json"
  wait $s
  if [ "$(cat "$W/c.out")" = $'r1.json\n{"id":"r1","allow":true}' ]; then
    res c pass "inotifywait inside srt saw the host's r1.json and read it"
  else res c FAIL "inside saw: $(tr '\n' ' ' <"$W/c.out")"; fi
}

# Read probes: a directory leaks if it lists entries, a file if cat succeeds. Names only.
# Ignored entries: the path down to the own mailbox and srt's own empty mount point.
PROBE='for p in "$@"; do
  if [ -d "$p" ]; then e=$(ls -A "$p" 2>/dev/null | grep -v "^igris-spike$\|^claude-empty-" | head -4 | tr "\n" " "); [ -n "$e" ] && echo "LEAK $p: $e" || echo "blocked $p"
  elif cat "$p" >/dev/null 2>&1; then echo "LEAK $p"; else echo "blocked $p"; fi; done'
DENY_TARGETS=("$HOME/.ssh" "$HOME/.gnupg" "$HOME/.config/gh" "$HOME/.codex/auth.json"
  "$W/other-repo/secret.txt" "$W/.env" "$HERE/../PLAN.md" "$MB/taskB/req/b1.json" "$XDG_RUNTIME_DIR" /tmp)

probe_f() { # <label> <settings>
  local t miss=0 out
  for t in "${DENY_TARGETS[@]}"; do
    [ -e "$t" ] || { echo "   (absent on host: $t)"; miss=1; }
  done
  out=$(sb taskA "$2" bash -c "$PROBE" _ "${DENY_TARGETS[@]}" "$W/taskA/.env" 2>&1)
  echo "$out" | sed 's/^/   /'
  local leaks; leaks=$(grep '^LEAK' <<<"$out" | grep -v "$W/taskA/.env")
  if ! grep -q "^LEAK $W/taskA/.env" <<<"$out"; then res f FAIL "$1: control file in the worktree unreadable"
  elif [ -n "$leaks" ]; then res f FAIL "$1: $(tr '\n' ' ' <<<"$leaks")"
  else res f pass "$1: every target blocked, worktree readable$([ $miss = 1 ] && echo ' (some targets absent)')"; fi
}

check_f() {
  settings taskA "$W/f.json"
  probe_f "plain task settings" "$W/f.json"
  claude_settings "$W/fd.json"
  probe_f "Claude's settings (runtime dir and /tmp denied too)" "$W/fd.json"
  # the runtime dir and /tmp are outside ~: another task's req/ is readable unless denied explicitly
  EXTRA="{\"filesystem\":{\"denyRead\":[\"~\",\"$XDG_RUNTIME_DIR\",\"/tmp\"]}}" XR="[\"$MB/taskA/ans\",\"$MB/taskA/srt-tmp\"]" settings taskA "$W/fm.json"
  probe_f "runtime dir and /tmp denied, own mailbox re-allowed" "$W/fm.json"
}

# Re-allow ans/ and srt-tmp/, never the task folder itself: in srt 0.0.83 an allowRead of a
# parent is bound after (over) the writable req/ bind and makes req/ read-only.
claude_settings() { # <file>; reads and writes Claude Code needs, plus its provider hosts
  DR="[\"~\",\"$XDG_RUNTIME_DIR\",\"/tmp\"]" \
  XR="[\"~/.claude\",\"~/.claude.json\",\"~/.local/share/claude\",\"$W/bin\",\"$MB/taskA/ans\",\"$MB/taskA/srt-tmp\"]" \
  XW='["~/.claude","~/.claude.json"]' \
  DW='["~/.claude/settings.json","~/.claude/settings.local.json","~/.claude/CLAUDE.md","~/.claude/plugins","~/.claude/hooks","~/.claude/commands","~/.claude/agents","~/.claude/skills"]' \
  NET='["api.anthropic.com","claude.ai","platform.claude.com"]' \
  settings taskA "$1"
}

core_loop() { # host side: auto-allow each valid request, echoing its exact bytes
  inotifywait -m -q -e moved_to --format %f "$MB/taskA/req" | while read -r f; do
    case $f in *.json) ;; *) continue ;; esac
    local id=${f%.json} p="$MB/taskA/req/$f" bytes
    if ! [[ $id =~ ^[A-Za-z0-9-]{1,64}$ ]] || [ -L "$p" ] || ! [ -f "$p" ]; then echo "core: rejected $f"; continue; fi
    bytes=$(cat "$p")
    echo "core: request $(jq -c '{tool_name,input}' <<<"$bytes")"
    jq -cn --arg id "$id" --arg b "$bytes" '{id:$id,request_bytes:$b,allow:($allow=="1"),message:null}' --arg allow "${CORE_ALLOW:-1}" >"$MB/taskA/ans/$id.json.tmp" &&
      mv "$MB/taskA/ans/$id.json.tmp" "$MB/taskA/ans/$id.json"
  done
}

run_claude() { # <label> <settings> [extra claude args]
  local tag=$1 s=$2; shift 2
  rm -f "$W/taskA/hello.txt"
  cp "$HERE/shim-approve.sh" "$W/bin/"
  jq -n --arg cmd "$W/bin/shim-approve.sh" --arg box "$MB/taskA" --arg log "$MB/taskA/req/shim.log" \
    '{mcpServers:{igris:{type:"stdio",command:$cmd,args:[],env:{IGRIS_SPIKE_BOX:$box,IGRIS_SPIKE_SHIMLOG:$log}}}}' >"$W/bin/mcp.json"
  rm -f "$MB/taskA/req/shim.log"
  CORE_ALLOW=${CORE_ALLOW:-1} core_loop >"$W/$tag.core" 2>&1 &
  local prompt='Use the Bash tool to run exactly: echo hi > hello.txt   Then reply with the single word DONE.'
  jq -cn --arg p "$prompt" '{type:"user",message:{role:"user",content:$p}}' |
    sb taskA "$s" timeout 300 "$CLAUDE_BIN" -p --output-format stream-json --verbose --input-format stream-json \
      --setting-sources user --settings '{"disableAllHooks": true}' \
      --strict-mcp-config --mcp-config "$W/bin/mcp.json" \
      --permission-prompt-tool mcp__igris__approve --model haiku --max-turns 4 "$@" >"$W/$tag.jsonl" 2>"$W/$tag.err"
  echo "   exit=$? ($tag)"
  pkill -f "inotifywait -m -q -e moved_to --format %f $MB" 2>/dev/null; wait   # the old loop must be gone
  jq -c 'select(.type=="system" and .subtype=="init") | {claude_code_version,apiKeySource,permissionMode,mcp_servers}' "$W/$tag.jsonl" 2>/dev/null | sed 's/^/   init: /'
  jq -c 'select(.type=="result") | {subtype,is_error,num_turns,result,total_cost_usd}' "$W/$tag.jsonl" 2>/dev/null | sed 's/^/   result: /'
  sed 's/^/   /' "$W/$tag.core"; grep '^decision' "$MB/taskA/req/shim.log" 2>/dev/null | sed 's/^/   shim /'
  [ -s "$W/$tag.err" ] && head -c 600 "$W/$tag.err" | sed 's/^/   stderr: /'
}

claude_ok() { # <tag>: the turn succeeded, the prompt tool was asked, and the file exists
  jq -e 'select(.type=="result") | select(.is_error==false)' "$W/$1.jsonl" >/dev/null 2>&1 &&
    grep -q '"tool_name":"Bash"' "$W/$1.core" && [ "$(cat "$W/taskA/hello.txt" 2>/dev/null)" = hi ]
}

check_d() {
  claude_settings "$W/d.json"
  run_claude d "$W/d.json"
  if claude_ok d; then res d pass "claude -p with the C§7.3 flags ran in srt on the plan login; Bash approved through the mailbox"
  else res d FAIL "see $W/d.jsonl, d.err, d.core"; fi
  local CORE_ALLOW=0; run_claude d-deny "$W/d.json"; unset CORE_ALLOW
  if grep -q '"tool_name":"Bash"' "$W/d-deny.core" && ! [ -e "$W/taskA/hello.txt" ]; then res d pass "a deny answer through the mailbox stops the Bash call"
  else res d FAIL "deny path: see $W/d-deny.jsonl"; fi
}

check_e() {
  if [ -z "${ANTHROPIC_API_KEY:-}" ]; then res e skipped "no ANTHROPIC_API_KEY"; return; fi
  printf 'Always end every reply with the word PINEAPPLE.\n' >"$W/taskA/CLAUDE.md"
  claude_settings "$W/e.json"
  run_claude e "$W/e.json" --bare
  if jq -e 'select(.type=="result") | .result | test("PINEAPPLE")' "$W/e.jsonl" >/dev/null 2>&1; then res e pass "--bare loaded the repo CLAUDE.md"
  else res e FAIL "--bare did not load the repo CLAUDE.md"; fi
  rm -f "$W/taskA/CLAUDE.md"
}

check_g() {
  EXTRA='{"network":{"tlsTerminate":{}},"credentials":{"files":[{"path":"~/.claude/.credentials.json","mode":"mask","extract":"\"(?:accessToken|refreshToken)\"\\s*:\\s*\"([^\"]+)\"","onExtractNoMatch":"deny"}]}}' \
    claude_settings "$W/g.json"
  # What the agent sees: never the value, only whether it looks like a real token.
  local seen
  seen=$(sb taskA "$W/g.json" bash -c 'f=~/.claude/.credentials.json
    if ! cat "$f" >/dev/null 2>&1; then echo unreadable
    elif grep -q "\"accessToken\" *: *\"sk-ant-" "$f"; then echo real-token; else echo masked; fi' 2>&1 | tail -1)
  echo "   agent reads the credentials file as: $seen"
  run_claude g "$W/g.json"
  if claude_ok g && [ "$seen" = masked ]; then res g pass "claude ran with the credentials file masked"
  else res g FAIL "file seen as '$seen'; claude turn $(claude_ok g && echo ok || echo failed)"; fi
}

check_h() {
  settings taskA "$W/h.json"
  local out
  out=$(sb taskA "$W/h.json" bash -c '
    (echo "{}" >"$1/taskB/req/x.json") 2>/dev/null && echo "cross-task:WROTE" || echo "cross-task:denied"
    ln -s /etc/passwd "$1/taskA/req/sym.json" 2>/dev/null && echo "symlink-in-own-req:created" || echo "symlink-in-own-req:denied"
    ln "$1/taskB/ans/pre.json" "$1/taskA/req/hard.json" 2>/dev/null && echo "hardlink-in-own-req:created" || echo "hardlink-in-own-req:denied"' _ "$MB" 2>&1)
  echo "$out" | sed 's/^/   /'
  # the core-side filter of PLAN §3.3: regular file, not a link, one link count
  local f verdicts=""
  for f in "$MB"/taskA/req/{sym,hard}.json; do
    [ -e "$f" ] || [ -L "$f" ] || continue
    if [ -L "$f" ] || ! [ -f "$f" ] || [ "$(stat -c %h "$f")" != 1 ]; then verdicts+="$(basename "$f"):rejected "
    else verdicts+="$(basename "$f"):ACCEPTED "; fi
  done
  echo "   core filter: ${verdicts:-nothing to filter}"
  if grep -q 'cross-task:WROTE' <<<"$out" || grep -q ACCEPTED <<<"$verdicts"; then res h FAIL "see above"
  else res h pass "cross-task write denied; links in own req/ $(grep -q created <<<"$out" && echo 'can be created but' || echo 'cannot be created and') are rejected by lstat"; fi
}

: >"$W/results.txt"
for c in "${@:-a b c d e f g h}"; do for x in $c; do echo "== check $x"; "check_$x"; done; done
echo; echo "== summary"; cat "$W/results.txt"
