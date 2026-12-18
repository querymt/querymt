#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/../lib.sh"
init_demo 04-wireshark
HERE=$DEMO_ROOT/04-wireshark
TAPE=$RUN_OUT/tape.ndjson
SCRIPT=$RUN_OUT/tape.toml
[[ $SCRIPT != *"'"* ]] || fail 'single quote in replay script path'

# Require OS-level network isolation before spending a live turn.
case $(uname -s) in
    Linux)
        command -v bwrap >/dev/null || fail 'install Bubblewrap from your distribution for offline replay'
        offline=(bwrap --unshare-net --die-with-parent --ro-bind / / --)
        ;;
    Darwin)
        need sandbox-exec
        offline=(sandbox-exec -p '(version 1) (allow default) (deny network*)')
        ;;
    *) fail 'offline replay needs Linux Bubblewrap or macOS sandbox-exec' ;;
esac
"${offline[@]}" true || fail 'cannot start a network-isolated replay'
node --test "$HERE/tape2script.test.mjs" > "$RUN_OUT/converter-test.log"
qmt_start
"$DEMO_ROOT/fixture.sh" "$LAB/textkit"
cd -- "$LAB/textkit"

say 'Capability matrix: qmacp caps --raw'
pace
rows=()
for agent in qmt claude codex opencode; do
    file=$RUN_OUT/$agent.caps.json
    run timeout -k 3 35 qmacp --quiet --agent "@$agent" caps --raw > "$file"
    jq -ce --arg alias "$agent" '
        select(.protocolVersion != null) |
        {alias:$alias, protocolVersion, agentInfo,
         loadSession:(.agentCapabilities.loadSession // false),
         sessionCapabilities:((.agentCapabilities.sessionCapabilities // {}) | keys),
         authMethods:[.authMethods[]?.id], metaKeys:((._meta // {}) | keys)}' "$file" > "$RUN_OUT/$agent.row.json"
    rows+=("$RUN_OUT/$agent.row.json")
done
jq -es 'select(length == 4)' "${rows[@]}" > "$RUN_OUT/matrix.json"
printf 'ALIAS\tPROTOCOL\tAGENT\tLOAD\tSESSION CAPS\tAUTH METHODS\t_META KEYS\n'
jq -r '.[] | [.alias,.protocolVersion, (.agentInfo | [.name,.version] | map(. // "?") | join("/")), .loadSession,
    (.sessionCapabilities | join(",")), (.authMethods | join(",")), (.metaKeys | join(","))] | map(if . == "" then "-" else . end) | @tsv' "$RUN_OUT/matrix.json"

say 'Hand-written ACP frame: session/new'
pace
printf 'session/new %s\n' "$(jq -nc --arg cwd "$PWD" '{cwd:$cwd,mcpServers:[]}')" > "$RUN_OUT/pipe.in"
display_paths < "$RUN_OUT/pipe.in"
run timeout -k 3 35 qmacp --quiet --agent @qmt pipe --init --rpc < "$RUN_OUT/pipe.in" |
    tee "$RUN_OUT/pipe.out" | jq -c '{jsonrpc, id, result: (.result |
        if has("sessionId") then {sessionId, configOptionIds: [.configOptions[]?.id]}
        else {protocolVersion, agentInfo: (.agentInfo | {name, version})} end)}'
jq -es 'any(.[]; .result.sessionId | type == "string")' "$RUN_OUT/pipe.out" >/dev/null

say 'Tap: WebSocket client -> qmacp proxy -> Claude ACP over stdio'
pace
show_command qmacp --trace TAPE --agent @claude proxy --listen LOOPBACK_URL
qmacp --trace "$TAPE" --agent @claude proxy --listen ws://127.0.0.1:0 \
    < /dev/null > "$RUN_OUT/proxy.stdout" 2> "$RUN_OUT/proxy.stderr" &
proxy=$!
proxy_index=${#CHILDREN[@]}
CHILDREN+=("$proxy")
url=''
for ((i=0; i<75; i++)); do
    url=$(sed -n 's/^listening \(ws:\/\/127\.0\.0\.1:[0-9][0-9]*[^ ]*\).*$/\1/p' "$RUN_OUT/proxy.stderr")
    [[ -z $url ]] || break
    kill -0 "$proxy" 2>/dev/null || break
    sleep 0.1
done
[[ -n $url ]] || fail 'Claude proxy did not report a listening port'
printf 'listening on a private loopback port\n'
question='Read only src/wrap.js. In one short sentence, say what wrap() returns. Do not edit files or use the shell.'
show_command qmacp --agent PROXY_URL --permission reject-once prompt --new --cwd WORKTREE "$question"
timeout -k 3 "$((T + 5))" qmacp --quiet --agent "$url" --permission reject-once \
    prompt --new --cwd "$PWD" --timeout "$T" "$question" > "$RUN_OUT/live.ndjson" 2> "$RUN_OUT/live.stderr"
stop_child "$proxy"
unset "CHILDREN[$proxy_index]"

say 'Tape summary: frames by connection, direction and method'
jq -es 'group_by(.conn + "/" + .dir) | map({conn: .[0].conn, dir: .[0].dir, frames: length,
    methods: (group_by(.frame.method // (if .frame.error then "<error>" elif .frame then "<response>" else "<raw>" end)) |
      map({method: (.[0].frame.method // (if .[0].frame.error then "<error>" elif .[0].frame then "<response>" else "<raw>" end)), frames:length}))}) |
    select(length == 4 and ([.[].conn] | unique) == ["agent","client"] and
    all(.[]; .dir == "in" or .dir == "out"))' "$TAPE" > "$RUN_OUT/tape-summary.json"
jq -r '.[] | "\(.conn) \(.dir): \(.frames) frames  " + (.methods | map("\(.method)=\(.frames)") | join(", "))' "$RUN_OUT/tape-summary.json"

say 'Convert the tape and replay offline over stdio'
pace
run node "$HERE/tape2script.mjs" "$TAPE" > "$SCRIPT"
run "${offline[@]}" timeout -k 3 "$((T + 5))" qmacp --quiet --no-config \
    --spawn "qmacp serve --script '$SCRIPT'" --permission reject-once \
    prompt --new --cwd "$PWD" --timeout "$T" "$question" > "$RUN_OUT/replay.ndjson"
for phase in live replay; do
    jq -esrj '[.[] | select(.type == "done" and .ok and .stopReason == "endTurn")] | last |
        .text | select(type == "string" and length > 0)' "$RUN_OUT/$phase.ndjson" > "$RUN_OUT/$phase.txt"
done
printf 'Live:   %s\nReplay: %s\n' "$(<"$RUN_OUT/live.txt")" "$(<"$RUN_OUT/replay.txt")" | display_paths
cmp "$RUN_OUT/live.txt" "$RUN_OUT/replay.txt" || fail 'live and replay answers differ'
say 'Answer text matches byte-for-byte'
