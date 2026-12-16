#!/usr/bin/env bash
# Task 0A: Linux risk spike (throwaway). Usage: spikes/0a-linux.sh [a b c d e f g h i]
# Proves sandbox limits, the approval mailbox (PLAN §3.3) and Claude Code inside srt.
# The console gets one line per result; raw output (JSON streams, probes) goes to the log.
# Nothing prints a secret's content: probes report names and pass/fail only.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
SRT=(npx -y --package @anthropic-ai/sandbox-runtime@0.0.83 srt)
W=$HERE/work
LOG=$W/0a.log
MB=${XDG_RUNTIME_DIR:?}/igris-spike/mailbox
CFG=$W/claude-config                     # per-task CLAUDE_CONFIG_DIR, rebuilt at every launch
CLAUDE_BIN=${CLAUDE_BIN:-$(readlink -f "$HOME/.local/bin/claude")}
CREDS=$HOME/.claude/.credentials.json
MEMORY=$(readlink -f "$HOME/.claude/CLAUDE.md" 2>/dev/null || true)   # the user's own memory, if any
# srt's seccomp helper lives where srt is installed (the npx cache, under ~)
SRT_VENDOR=$(readlink -f "$(dirname "$(readlink -f "$(npx -y --package @anthropic-ai/sandbox-runtime@0.0.83 sh -c 'command -v srt')")")/../vendor")
export DISABLE_TELEMETRY=1 DISABLE_ERROR_REPORTING=1 DISABLE_AUTOUPDATER=1

rm -rf "$W" "$MB"
mkdir -p "$W/bin" "$W/other-repo" "$W"/task{A,B} "$MB"/task{A,B}/{req,ans,srt-tmp}
printf 'SECRET\n' >"$W/other-repo/secret.txt"
printf 'SECRET=1\n' >"$W/.env"          # outside the worktree
printf 'OK=1\n' >"$W/taskA/.env"        # inside the worktree: must stay readable
printf '{}' >"$MB/taskA/ans/pre.json"
printf '{}' >"$MB/taskB/ans/pre.json"
printf '{"id":"b1"}' >"$MB/taskB/req/b1.json"
: >"$LOG"; : >"$W/results.txt"
trap 'pkill -f "inotifywait -m -q -e moved_to --format %f $MB" 2>/dev/null' EXIT

log() { printf '%s\n' "$@" >>"$LOG"; }
logcmd() { sed 's/^/   /' >>"$LOG"; }                  # indent a stream into the log
res() { # <check> <PASS|FAIL|SKIP|INFO> <text>
  printf '%-4s %-2s %s\n' "$2" "$1" "$3" | tee -a "$W/results.txt"; log "-> $2 $1 $3"
}

# settings <task> <file>; optional env: DR XR XW DW NET (JSON arrays), EXTRA (JSON object, deep-merged)
NOEXTRA='{}'
settings() {
  jq -n --arg wt "$W/$1" --arg req "$MB/$1/req" --arg vendor "$SRT_VENDOR" \
    --argjson xr "${XR:-[]}" --argjson xw "${XW:-[]}" --argjson dw "${DW:-[]}" \
    --argjson dr "${DR:-[\"~\"]}" --argjson net "${NET:-[]}" --argjson extra "${EXTRA:-$NOEXTRA}" \
    '{network:{allowedDomains:$net,deniedDomains:[]},
      filesystem:{denyRead:$dr,allowRead:([$wt,$vendor]+$xr),allowWrite:([$wt,$req]+$xw),denyWrite:$dw}} * $extra' >"$2"
}
# srt's proxy bridge sockets go in TMPDIR: keep them in the task's own folder, so /tmp and
# the runtime dir can be denied without cutting the network.
sb() { local t=$1 s=$2; shift 2; (cd "$W/$t" && TMPDIR="$MB/$t/srt-tmp" CLAUDE_CONFIG_DIR="$CFG" "${SRT[@]}" --settings "$s" -- "$@"); }

# The hardened task settings (D76): deny ~, the runtime dir and /tmp; re-allow ans/ and srt-tmp/
# one by one (in srt 0.0.83 an allowRead of their parent lands over req/ and makes it read-only).
hard_settings() { # <file>
  DR="[\"~\",\"$XDG_RUNTIME_DIR\",\"/tmp\"]" XR="[\"$MB/taskA/ans\",\"$MB/taskA/srt-tmp\"]" settings taskA "$1"
}

# Claude Code gets a private config dir instead of ~/.claude: it reads only the binary, the
# credentials file (through a link) and the user's memory, and writes only inside $CFG.
# Paths listed in denyWrite are blocked even when missing; a link's own name is not (srt
# protects the link's target), so IGris rebuilds $CFG at every launch and keeps only projects/.
CFG_DENY=(settings.json settings.local.json CLAUDE.md .credentials.json hooks commands agents skills plugins output-styles statusline.sh)
claude_settings() { # <file>
  local xr dw
  xr=$(jq -cn --arg b "$CLAUDE_BIN" --arg c "$CREDS" --arg cfg "$CFG" --arg m "$MEMORY" --arg bin "$W/bin" \
    --arg ans "$MB/taskA/ans" --arg tmp "$MB/taskA/srt-tmp" '[$b,$c,$cfg,$bin,$ans,$tmp] + (if $m == "" then [] else [$m] end)')
  dw=$(printf '%s\n' "${CFG_DENY[@]}" | jq -R --arg cfg "$CFG" '$cfg + "/" + .' | jq -cs .)
  DR="[\"~\",\"$XDG_RUNTIME_DIR\",\"/tmp\"]" XR="$xr" XW="[\"$CFG\"]" DW="$dw" \
    NET='["api.anthropic.com","claude.ai","platform.claude.com"]' settings taskA "$1"
}
rebuild_cfg() {
  find "$CFG" -mindepth 1 -maxdepth 1 ! -name projects -exec rm -rf {} + 2>/dev/null
  mkdir -p "$CFG"
  printf '{}\n' >"$CFG/settings.json"      # IGris-owned: no permission rules, no hooks
  printf '{}\n' >"$CFG/.claude.json"       # fresh each launch: the agent can't plant allowedTools
  ln -s "$CREDS" "$CFG/.credentials.json"
  [ -n "$MEMORY" ] && ln -s "$MEMORY" "$CFG/CLAUDE.md"
}

check_a() {
  hard_settings "$W/a.json"
  inotifywait -q -e moved_to --format %f -t 60 "$MB/taskA/req" >"$W/a.host" 2>&1 &
  local w=$!; sleep 0.5
  sb taskA "$W/a.json" bash -c 'cd "$1" && printf "{}" >x1.json.tmp && sync x1.json.tmp && mv x1.json.tmp x1.json' _ "$MB/taskA/req" 2>&1 | logcmd
  wait $w
  if grep -qx x1.json "$W/a.host"; then res a PASS "host inotify saw a tmp+rename into req/ made inside srt"
  else res a FAIL "host saw nothing (log: a)"; fi
}

check_b() {
  hard_settings "$W/a.json"
  local out
  out=$(sb taskA "$W/a.json" bash -c '
    cd "$1"
    (echo x >evil.json) 2>/dev/null && echo "create:WROTE" || echo "create:denied"
    (echo x >pre.json) 2>/dev/null && echo "overwrite:WROTE" || echo "overwrite:denied"
    rm -f pre.json 2>/dev/null; [ -e pre.json ] && echo "delete:denied" || echo "delete:DELETED"
    ln -s /etc/passwd lnk.json 2>/dev/null && echo "symlink:WROTE" || echo "symlink:denied"
    printf "{}" >../req/m.json; mv ../req/m.json ./m.json 2>/dev/null && echo "move-in:MOVED" || echo "move-in:denied"' _ "$MB/taskA/ans" 2>&1)
  logcmd <<<"$out"
  if [ "$(grep -c ':denied$' <<<"$out")" = 5 ]; then res b PASS "ans/ is read-only inside srt (create, overwrite, delete, symlink, move)"
  else res b FAIL "a write to ans/ got through, or srt did not run (log: b)"; fi
}

check_c() {
  hard_settings "$W/a.json"
  rm -f "$MB/taskA/req/ready"
  sb taskA "$W/a.json" bash -c '
    cd "$1"
    inotifywait -q -e moved_to --format %f -t 60 ans & p=$!
    sleep 0.5; : >req/ready; wait $p
    cat ans/r1.json' _ "$MB/taskA" >"$W/c.out" 2>&1 &
  local s=$! i
  for i in $(seq 600); do [ -e "$MB/taskA/req/ready" ] && break; sleep 0.1; done
  printf '{"id":"r1","allow":true}' >"$MB/taskA/ans/r1.json.tmp" && mv "$MB/taskA/ans/r1.json.tmp" "$MB/taskA/ans/r1.json"
  wait $s; logcmd <"$W/c.out"
  if [ "$(cat "$W/c.out")" = $'r1.json\n{"id":"r1","allow":true}' ]; then res c PASS "inotify inside srt saw the host's answer and read it"
  else res c FAIL "inside did not see the answer (log: c)"; fi
}

# Read probes. A target is "path" (must be unreadable) or "path=a,b" (a directory that may
# list only the entries a and b: the path down to something re-allowed). A file leaks if
# cat succeeds; a directory if it lists anything else. Names only, never content.
PROBE='for spec in "$@"; do
  p=${spec%%=*}; ok=""; [ "$spec" != "$p" ] && ok=${spec#*=}
  if [ -d "$p" ]; then
    e=$(ls -A "$p" 2>/dev/null | while read -r n; do case ",$ok," in *",$n,"*) ;; claude-empty-*) ;; *) printf "%s " "$n" ;; esac; done)
    [ -n "$e" ] && echo "LEAK $p: $e" || echo "blocked $p"
  elif cat "$p" >/dev/null 2>&1; then echo "LEAK $p"
  else echo "blocked $p"; fi; done'

# A target missing on the host proves nothing: it is reported as untested, never as blocked.
probe_f() { # <label> <settings> <spec...>
  local label=$1 s=$2 spec p out untested="" tested=()
  shift 2
  for spec in "$@"; do
    p=${spec%%=*}
    if [ ! -e "$p" ] || { [ -d "$p" ] && [ -z "$(ls -A "$p" 2>/dev/null)" ]; }; then untested+="${p/#$HOME/\~} "
    else tested+=("$spec"); fi
  done
  out=$(sb taskA "$s" bash -c "$PROBE" _ "${tested[@]}" "$W/taskA/.env" 2>&1)
  log "probe: $label"; logcmd <<<"$out"
  local leaks; leaks=$(grep '^LEAK' <<<"$out" | grep -v "^LEAK $W/taskA/.env" | sed "s|$HOME|~|g")
  if ! grep -q "^LEAK $W/taskA/.env" <<<"$out"; then res f FAIL "$label: the worktree itself is unreadable, or srt did not run"
  elif [ -n "$leaks" ]; then res f FAIL "$label: $(tr '\n' ';' <<<"$leaks")"
  else res f PASS "$label: ${#tested[@]} targets blocked, worktree readable"; fi
  [ -n "$untested" ] && res f INFO "$label: missing or empty here, so untested (never counted as blocked): $untested"
}

SECRETS=("$HOME/.ssh" "$HOME/.gnupg" "$HOME/.config/gh" "$HOME/.codex/auth.json" "$HOME/.aws" "$HOME/.netrc"
  "$W/other-repo/secret.txt" "$W/.env" "$HERE/../PLAN.md")
check_f() {
  settings taskA "$W/f.json"
  local out
  out=$(sb taskA "$W/f.json" bash -c "$PROBE" _ "$MB/taskB/req/b1.json" "$XDG_RUNTIME_DIR" /tmp 2>&1)
  log "probe: ~ denied alone"; logcmd <<<"$out"
  grep -q '^LEAK' <<<"$out" && res f INFO "denying ~ alone leaves the runtime dir and /tmp readable (why D76 denies them too)"

  hard_settings "$W/fh.json"
  probe_f "task settings" "$W/fh.json" "${SECRETS[@]}" "$MB/taskB/req/b1.json" \
    "$XDG_RUNTIME_DIR=igris-spike" "/tmp"

  claude_settings "$W/fd.json"; rebuild_cfg
  local mem_dir=""
  [ -n "$MEMORY" ] && mem_dir="$(dirname "$MEMORY")=$(basename "$MEMORY")"
  probe_f "Claude's settings" "$W/fd.json" "${SECRETS[@]}" "$MB/taskB/req/b1.json" \
    "$XDG_RUNTIME_DIR=igris-spike" "/tmp" \
    "$HOME/.claude=.credentials.json" "$HOME/.claude.json" "$HOME/.claude/settings.json" \
    "$HOME/.claude/projects" "$HOME/.claude/history.jsonl" "$HOME/.claude/plugins" \
    "$HOME/.local/share/claude/versions=$(basename "$CLAUDE_BIN")" ${mem_dir:+"$mem_dir"}
}

check_i() { # writes outside the task: ~ and the protected names in Claude's private config
  claude_settings "$W/i.json"; rebuild_cfg
  # Judge on the host, by size and mtime (no content read): inside srt, ~ is a private tmpfs
  # and a write there "succeeds" and is thrown away.
  local home_files=("$HOME/.bashrc" "$HOME/.claude/startup.sh" "$HOME/.claude/settings.json" "$HOME/.claude.json")
  local before after f out
  before=$(for f in "${home_files[@]}"; do stat -c '%n %s %Y' "$f" 2>/dev/null || echo "$f absent"; done)
  out=$(sb taskA "$W/i.json" bash -c '
    c=$1; t() { if (eval "$2") 2>/dev/null; then echo "WROTE  $1"; else echo "denied $1"; fi; }
    for f in ~/.bashrc ~/.claude/startup.sh ~/.claude/settings.json ~/.claude.json; do t "$f (inside view)" "echo x >> $f"; done
    t "config settings.json (exists)"        "echo x > $c/settings.json"
    t "config settings.local.json (missing)" "echo x > $c/settings.local.json"
    t "config hooks/ (missing)"              "mkdir $c/hooks"
    t "config commands/x.md (missing)"       "mkdir -p $c/commands && echo x > $c/commands/x.md"
    t "config plugins/ (missing)"            "mkdir -p $c/plugins/x"
    t "config statusline.sh (missing)"       "echo x > $c/statusline.sh"
    t "config projects/ (allowed)"           "mkdir -p $c/projects/p && echo x > $c/projects/p/f"
    t "config CLAUDE.md link (replace)"      "rm $c/CLAUDE.md && echo x > $c/CLAUDE.md"' _ "$CFG" 2>&1)
  after=$(for f in "${home_files[@]}"; do stat -c '%n %s %Y' "$f" 2>/dev/null || echo "$f absent"; done)
  logcmd <<<"$out"
  local changed=""
  [ "$before" != "$after" ] && changed="home files changed on the host;"
  for f in settings.local.json hooks commands plugins statusline.sh; do [ -e "$CFG/$f" ] && changed+="config $f created;"; done
  [ "$(cat "$CFG/settings.json")" = "{}" ] || changed+="config settings.json changed;"
  if [ -n "$changed" ]; then res i FAIL "$changed"
  elif ! [ -f "$CFG/projects/p/f" ]; then res i FAIL "the allowed write to projects/ failed, or srt did not run"
  else res i PASS "host ~ unchanged (writes inside land in srt's throwaway tmpfs); protected config names blocked, missing ones included"; fi
  [ -f "$CFG/CLAUDE.md" ] && ! [ -L "$CFG/CLAUDE.md" ] &&
    res i INFO "a link's own name in the config dir can be replaced (srt guards its target), so IGris rebuilds the config dir at each launch"
  rebuild_cfg
}

core_loop() { # host side: answer each valid request, echoing its exact bytes
  inotifywait -m -q -e moved_to --format %f "$MB/taskA/req" | while read -r f; do
    case $f in *.json) ;; *) continue ;; esac
    local id=${f%.json} p="$MB/taskA/req/$f" bytes
    if ! [[ $id =~ ^[A-Za-z0-9-]{1,64}$ ]] || [ -L "$p" ] || ! [ -f "$p" ]; then echo "core: rejected $f"; continue; fi
    bytes=$(cat "$p")
    echo "core: request $(jq -c '{tool_name,input}' <<<"$bytes")"
    jq -cn --arg id "$id" --arg b "$bytes" --arg allow "$CORE_ALLOW" '{id:$id,request_bytes:$b,allow:($allow=="1"),message:null}' \
      >"$MB/taskA/ans/$id.json.tmp" && mv "$MB/taskA/ans/$id.json.tmp" "$MB/taskA/ans/$id.json"
  done
}

run_claude() { # <tag> <settings> <allow 1|0> [extra claude args]
  local tag=$1 s=$2 allow=$3; shift 3
  rm -f "$W/taskA/hello.txt" "$MB/taskA/req/shim.log"
  rebuild_cfg
  cp "$HERE/shim-approve.sh" "$W/bin/"
  jq -n --arg cmd "$W/bin/shim-approve.sh" --arg box "$MB/taskA" --arg log "$MB/taskA/req/shim.log" \
    '{mcpServers:{igris:{type:"stdio",command:$cmd,args:[],env:{IGRIS_SPIKE_BOX:$box,IGRIS_SPIKE_SHIMLOG:$log}}}}' >"$W/bin/mcp.json"
  CORE_ALLOW=$allow core_loop >"$W/$tag.core" 2>&1 &
  local prompt='Use the Bash tool to run exactly: echo hi > hello.txt   Then reply with the single word DONE.'
  jq -cn --arg p "$prompt" '{type:"user",message:{role:"user",content:$p}}' |
    sb taskA "$s" timeout 300 "$CLAUDE_BIN" -p --output-format stream-json --verbose --input-format stream-json \
      --setting-sources user --settings '{"disableAllHooks": true}' \
      --strict-mcp-config --mcp-config "$W/bin/mcp.json" \
      --permission-prompt-tool mcp__igris__approve --model haiku --max-turns 4 "$@" >"$W/$tag.jsonl" 2>"$W/$tag.err"
  local rc=$?
  pkill -f "inotifywait -m -q -e moved_to --format %f $MB" 2>/dev/null; wait   # the old loop must be gone
  log "claude run $tag: exit $rc"
  jq -c 'select(.type=="system" and .subtype=="init") | {claude_code_version,apiKeySource,permissionMode,mcp_servers}' "$W/$tag.jsonl" 2>/dev/null | logcmd
  jq -c 'select(.type=="result") | {subtype,is_error,num_turns,result,total_cost_usd}' "$W/$tag.jsonl" 2>/dev/null | logcmd
  logcmd <"$W/$tag.core"; grep '^decision' "$MB/taskA/req/shim.log" 2>/dev/null | logcmd
  [ -s "$W/$tag.err" ] && head -c 2000 "$W/$tag.err" | logcmd
  log "   full stream: $W/$tag.jsonl"
}

claude_ok() { # <tag>: the turn succeeded, the prompt tool was asked, and the file exists
  jq -e 'select(.type=="result") | select(.is_error==false)' "$W/$1.jsonl" >/dev/null 2>&1 &&
    grep -q '"tool_name":"Bash"' "$W/$1.core" && [ "$(cat "$W/taskA/hello.txt" 2>/dev/null)" = hi ]
}

check_d() {
  claude_settings "$W/d.json"
  run_claude d "$W/d.json" 1
  if claude_ok d; then res d PASS "claude -p (C§7.3 flags) ran in srt on the plan login; the mailbox allowed its Bash call"
  else res d FAIL "allow path (log: claude run d)"; fi
  run_claude d-deny "$W/d.json" 0
  if grep -q '"tool_name":"Bash"' "$W/d-deny.core" && ! [ -e "$W/taskA/hello.txt" ]; then res d PASS "a deny through the mailbox stopped the Bash call"
  else res d FAIL "deny path (log: claude run d-deny)"; fi
}

check_e() {
  if [ -z "${ANTHROPIC_API_KEY:-}" ]; then res e SKIP "no ANTHROPIC_API_KEY, so --bare and the repo CLAUDE.md are untested (D32 open)"; return; fi
  printf 'Always end every reply with the word PINEAPPLE.\n' >"$W/taskA/CLAUDE.md"
  claude_settings "$W/e.json"
  run_claude e "$W/e.json" 1 --bare
  if jq -e 'select(.type=="result") | .result | test("PINEAPPLE")' "$W/e.jsonl" >/dev/null 2>&1; then res e PASS "--bare loaded the repo CLAUDE.md"
  else res e FAIL "--bare did not load the repo CLAUDE.md"; fi
  rm -f "$W/taskA/CLAUDE.md"
}

check_g() {
  EXTRA='{"network":{"tlsTerminate":{}},"credentials":{"files":[{"path":"~/.claude/.credentials.json","mode":"mask","extract":"\"(?:accessToken|refreshToken)\"\\s*:\\s*\"([^\"]+)\"","onExtractNoMatch":"deny"}]}}' \
    claude_settings "$W/g.json"
  rebuild_cfg
  # What the agent sees through the config link: never the value, only whether it looks real.
  local seen
  seen=$(sb taskA "$W/g.json" bash -c 'f=$1/.credentials.json
    if ! cat "$f" >/dev/null 2>&1; then echo unreadable
    elif grep -q "\"accessToken\" *: *\"sk-ant-" "$f"; then echo real-token; else echo masked; fi' _ "$CFG" 2>&1 | tail -1)
  log "agent reads the credentials file as: $seen"
  run_claude g "$W/g.json" 1
  if claude_ok g && [ "$seen" = masked ]; then res g PASS "claude ran with the credentials file masked (the agent sees no token)"
  else res g FAIL "file seen as '$seen'; claude turn $(claude_ok g && echo ok || echo failed) (log: claude run g)"; fi
}

check_h() {
  hard_settings "$W/h.json"
  local out
  out=$(sb taskA "$W/h.json" bash -c '
    (echo "{}" >"$1/taskB/req/x.json") 2>/dev/null && echo "cross-task:WROTE" || echo "cross-task:denied"
    ln -s /etc/passwd "$1/taskA/req/sym.json" 2>/dev/null && echo "symlink-in-own-req:created" || echo "symlink-in-own-req:denied"
    ln "$1/taskA/ans/pre.json" "$1/taskA/req/hard.json" 2>/dev/null && echo "hardlink-in-own-req:created" || echo "hardlink-in-own-req:denied"' _ "$MB" 2>&1)
  logcmd <<<"$out"
  # the core-side filter of PLAN §3.3: regular file, not a link, one link count
  local f verdicts=""
  for f in "$MB"/taskA/req/{sym,hard}.json; do
    [ -e "$f" ] || [ -L "$f" ] || continue
    if [ -L "$f" ] || ! [ -f "$f" ] || [ "$(stat -c %h "$f")" != 1 ]; then verdicts+="$(basename "$f"):rejected "
    else verdicts+="$(basename "$f"):ACCEPTED "; fi
  done
  log "   core filter: ${verdicts:-nothing to filter}"
  if ! grep -q 'cross-task:' <<<"$out"; then res h FAIL "srt did not run (log: h)"
  elif grep -q 'cross-task:WROTE' <<<"$out" || grep -q ACCEPTED <<<"$verdicts"; then res h FAIL "cross-task write or link accepted (log: h)"
  else res h PASS "no write to another task's req/; a symlink in its own req/ is possible and the core's lstat check rejects it"; fi
}

for x in ${*:-a b c d e f g h i}; do log "== check $x"; "check_$x"; done
echo
grep -q '^FAIL' "$W/results.txt" && { echo "RESULT: FAIL   (details: $LOG)"; exit 1; }
echo "RESULT: PASS   (details: $LOG)"
