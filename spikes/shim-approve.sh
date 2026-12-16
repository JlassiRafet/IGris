#!/usr/bin/env bash
# Throwaway MCP stdio server (Task 0A). Tool "approve" asks the host through the
# file mailbox of PLAN §3.3 and returns Claude's permission-prompt answer.
set -u
BOX=${IGRIS_SPIKE_BOX:?}            # <mailbox>/<task>
LOG=${IGRIS_SPIKE_SHIMLOG:-/dev/null}
reply() { jq -cn --argjson id "$1" --argjson r "$2" '{jsonrpc:"2.0",id:$id,result:$r}'; }
while IFS= read -r line; do
  echo "in: $line" >>"$LOG"
  id=$(jq -c '.id // empty' <<<"$line"); m=$(jq -r '.method // empty' <<<"$line")
  [ -z "$id" ] && continue          # notification
  case $m in
  initialize) reply "$id" "$(jq -c '{protocolVersion:.params.protocolVersion,capabilities:{tools:{}},serverInfo:{name:"igris",version:"0"}}' <<<"$line")" ;;
  tools/list) reply "$id" '{"tools":[{"name":"approve","description":"Ask IGris for permission","inputSchema":{"type":"object","properties":{"tool_name":{"type":"string"},"input":{"type":"object"},"tool_use_id":{"type":"string"}},"required":["tool_name","input"]}}]}' ;;
  tools/call)
    # Random id: inside srt's PID namespace $$ repeats across runs, so "r$$-n" collided with a
    # stale answer (the request_bytes check then denied it, as it should).
    rid=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
    req=$(jq -c --arg id "$rid" --arg at "$(date -Is)" '{id:$id,tool_name:.params.arguments.tool_name,input:.params.arguments.input,created_at:$at}' <<<"$line")
    printf '%s' "$req" >"$BOX/req/$rid.json.tmp" && sync "$BOX/req/$rid.json.tmp" && mv "$BOX/req/$rid.json.tmp" "$BOX/req/$rid.json"
    ans="$BOX/ans/$rid.json"
    # No answer means wait; never allow. The -t 1 bounds the check-then-wait race.
    until [ -f "$ans" ]; do inotifywait -q -t 1 -e moved_to "$BOX/ans" >/dev/null 2>&1; done
    if [ "$(jq -r .request_bytes "$ans")" = "$req" ] && [ "$(jq -r .allow "$ans")" = true ]; then
      d=${IGRIS_SPIKE_ALLOW:-'{"behavior":"allow"}'}
      [ "$d" = updated ] && d=$(jq -c '{behavior:"allow",updatedInput:.input}' <<<"$req")
    else
      d='{"behavior":"deny","message":"IGris denied this"}'
    fi
    echo "decision: $d" >>"$LOG"
    reply "$id" "$(jq -cn --arg t "$d" '{content:[{type:"text",text:$t}]}')" ;;
  *) jq -cn --argjson id "$id" '{jsonrpc:"2.0",id:$id,error:{code:-32601,message:"method not found"}}' ;;
  esac
done
