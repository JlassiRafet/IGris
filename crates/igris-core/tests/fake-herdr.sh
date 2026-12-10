#!/bin/sh
# Fake `herdr` for tests. Records each call and replays recorded output.
#   $dir/calls/NNNNNN   one file per call, arguments separated by NUL
#   $dir/<key>.out      stdout, exit 0   (key = first two non-flag args joined by '-')
#   Visible agent reads use the separate key agent-read-visible.
#   $dir/<key>.err      stderr, exit 1
#   $dir/queue/<key>.NNNN.(out|err)   served once, in order, before the plain file
# No fixture for a command: message on stderr, exit 97, so a test never passes by accident.
# The script is copied into the fixture directory, so default to its own location.
dir=${IGRIS_FAKE_HERDR:-$(cd "$(dirname "$0")" && pwd)}

n=$(ls "$dir/calls" | wc -l | tr -d ' ')
printf '%s\0' "$@" > "$dir/calls/$(printf '%06d' "$n")"

key= count=0 skip=0
for a in "$@"; do
  if [ "$skip" = 1 ]; then skip=0; continue; fi
  case "$a" in
    --machine|--session) skip=1 ;;
    -*) ;;
    *) key=${key:+$key-}$a; count=$((count + 1)); [ "$count" = 2 ] && break ;;
  esac
done
# Herdr's own rule for agent names (0.9.5), so a test cannot pass with a name Herdr refuses.
case "$key" in
  agent-list) ;;
  agent-*)
    name= count=0 skip=0
    for a in "$@"; do
      if [ "$skip" = 1 ]; then skip=0; continue; fi
      case "$a" in
        --machine|--session) skip=1 ;;
        -*) ;;
        *) count=$((count + 1)); [ "$count" = 3 ] && { name=$a; break; } ;;
      esac
    done
    if [ -n "$name" ] && ! printf '%s' "$name" | grep -Eq '^[a-z][a-z0-9_-]{0,31}$'; then
      echo '{"error":{"code":"invalid_agent_name","message":"agent name must start with a lowercase letter and contain only lowercase letters, digits, '"'-'"' or '"'_'"' (1-32 characters)"}}' >&2
      exit 1
    fi ;;
esac
if [ "$key" = agent-read ]; then
  case " $* " in
    *" --source visible "*) key=agent-read-visible ;;
  esac
fi
if [ "$key" = agent-read-visible ] && [ -e "$dir/pause-visible-read" ]; then
  rm -f "$dir/pause-visible-read"
  : > "$dir/visible-read-reached"
  while [ ! -e "$dir/visible-read-release" ]; do sleep 0.01; done
fi

serve() { # $1 = file
  case "$1" in
    *.err) cat "$1" >&2; code=1 ;;
    *) # @TAG@ becomes the newest VERDICT-<hex> tag seen in any recorded call, so a fake reviewer
       # can answer with the tag the code under test just generated.
       tag=$(cat "$dir"/calls/* 2>/dev/null | tr '\0' '\n' | grep -o 'VERDICT-[0-9a-f]*' | tail -1)
       if [ -n "$tag" ]; then sed "s/@TAG@/$tag/g" "$1"; else cat "$1"; fi
       code=0 ;;
  esac
  [ "${2:-}" = once ] && rm -f "$1"
  exit "$code"
}

for f in "$dir"/queue/"$key".*; do
  [ -e "$f" ] && serve "$f" once
done
for f in "$dir/$key.out" "$dir/$key.err"; do
  [ -e "$f" ] && serve "$f"
done
echo "fake-herdr: no fixture for $key" >&2
exit 97
