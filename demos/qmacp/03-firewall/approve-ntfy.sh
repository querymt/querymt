#!/usr/bin/env bash
set -euo pipefail

# Send only this known fixture command. Do not forward agent-supplied titles,
# paths, raw params, session IDs, or even a different command.
summary='printf firewall-phone > src/phone-marker.txt'
request=$(jq -ces --arg summary "$summary" '
    if length != 1 then error("expected one permission request") else first end |
    select(.method == "session/request_permission" and .params.toolCall.kind == "execute"
        and (.params.options | type) == "array") |
    select((.params.toolCall | (.rawInput | if type == "object" then .command
        elif type == "string" then . else null end) // .title) == $summary)
') || { echo 'not the fixture phone request' >&2; exit 1; }
server=${QMACP_DEMO_NTFY_SERVER:-https://ntfy.sh}
topic=${QMACP_DEMO_NTFY_TOPIC:-}
[[ $topic =~ ^[a-zA-Z0-9_-]{1,58}$ && $server =~ ^https?://[^[:space:]?#]+$ ]] || {
    echo 'invalid ntfy topic or server' >&2; exit 1;
}
url=${server%/}/$topic
# Include replies from the moment we publish, even if they arrive before subscribe.
since=$(date +%s)
if ! curl -q --proto '=https,http' --fail --silent --max-time 8 --data-binary "$summary" \
    --output /dev/null -- "$url"; then
    echo 'ntfy publish failed' >&2
    exit 1
fi

# Read the first valid reply and reap the stream immediately on success.
stream=$(mktemp -d "${TMPDIR:-/tmp}/qmacp-ntfy.XXXXXX")
pid=''
cleanup() {
    if [[ -n $pid ]]; then
        kill "$pid" 2>/dev/null || :
        wait "$pid" 2>/dev/null || :
    fi
    rm -rf -- "$stream"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
mkfifo -- "$stream/replies"
curl -q --proto '=https,http' --fail --silent --no-buffer --max-time 100 -- \
    "$url-reply/json?since=$since" > "$stream/replies" &
pid=$!
if ! answer=$(jq -ner 'first(inputs | select(.event == "message") | .message |
    select(. == "allow" or . == "deny"))' < "$stream/replies"); then
    # Curl status 28 distinguishes the intended no-reply timeout from disconnects.
    rc=0
    wait "$pid" || rc=$?
    pid=''
    if [[ $rc == 28 ]]; then echo 'ntfy timed out waiting for a reply' >&2
    else echo 'ntfy reply stream ended without a reply' >&2; fi
    exit 1
fi
if [[ $answer == deny ]]; then kind=reject_once; else kind=allow_once; fi
jq -c --arg kind "$kind" '[.params.options[] | objects |
    select(.kind == $kind and (.optionId | type == "string" and length > 0))] | first |
    if . == null then {outcome:{outcome:"cancelled"}}
    else {outcome:{outcome:"selected",optionId}} end' <<< "$request"
