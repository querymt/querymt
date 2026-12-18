#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/../lib.sh"
init_demo 06-dialect
QMACP_DEMO_AGENTS=${QMACP_DEMO_AGENTS-'codex claude'}
select_agents 1 codex claude
need opencode
HERE=$DEMO_ROOT/06-dialect
manifest=$HERE/adapters.toml
"$DEMO_ROOT/fixture.sh" "$LAB/textkit"

# Keep full protocol evidence in the private lab only. Display event types and
# receipts, not adapter output that may contain account metadata or paths.
client() {
    timeout -k 3 20 qmacp --quiet --permission reject-once "$@"
}

# qmacp exec parses a shell-like command string. Reject identifiers that could
# be interpreted as syntax rather than passing untrusted strings through it.
identifier() { [[ $1 =~ ^[A-Za-z0-9._:/+=-]+$ ]]; }

show_tail_command() {
    show_command qmacp --ext adapters.toml --agent "@$agent" exec "$1" | display_paths
}

read_tail() {
    local action=$1 cursor=${2:-} line rc=0
    line="ext adapters session $action '$S'"
    if [[ $action == poll ]]; then
        identifier "$cursor" || fail "@$agent returned an unexpected cursor format"
        line+=" '$cursor'"
        show_tail_command 'ext adapters session poll SESSION_ID CURSOR'
    else
        show_tail_command 'ext adapters session read SESSION_ID'
    fi
    client --ext "$manifest" --agent "@$agent" --trace "$private/$step.trace" exec "$line" \
        > "$private/$step.ndjson" 2> "$private/$step.stderr" || rc=$?
    cursor_result=$(jq -rs '[.[] | select(.type == null and (.cursorId | type == "string")) | .cursorId] | last // empty' \
        "$private/$step.ndjson")
    replayed=$(jq -s '[.[] | select(.type == "text" or .type == "tool" or .type == "cursor")] | length' \
        "$private/$step.ndjson")
    jq -r '[.type, .role, .status] | map(select(. != null)) | join(" ") | select(. != "")' \
        "$private/$step.ndjson" | display_paths | prefix "$agent"
    if [[ $rc == 0 && -n $cursor_result ]]; then
        printf '  %s: cursorId returned; %s replayed events\n' "$action" "$replayed"
        return 0
    fi
    if [[ $action == poll ]] && jq -es 'any(.[]; .dir == "in" and .frame.error.code == -32602)' \
        "$private/$step.trace" >/dev/null; then
        say "@$agent returned -32602 (invalid cursor); restarting from session read"
        return 2
    fi
    say "@$agent $action did not return a cursor (exit $rc)"
    return 1
}

run_adapter() {
    local agent=$1 WT=$LAB/worktrees/$1 private=$LAB/evidence/$1
    local writer writer_slot S='' deadline step=0 drain=0 cursor='' cursor_result replayed rc
    local read_events=0 polled=false live=false finished=false writer_done
    mkdir -p -- "$private"
    git -C "$LAB/textkit" worktree add --quiet -b "$agent" "$WT"
    cd -- "$WT" || fail 'cannot enter worktree'

    say "@$agent: advertised extension keys"
    pace
    show_command qmacp --agent "@$agent" caps --raw
    client --agent "@$agent" caps --raw > "$private/caps.json" 2> "$private/caps.stderr" || fail "@$agent caps failed"
    jq -ce 'select(._meta.sessionRead.supported == true) | {agent: .agentInfo, advertisedKeys: (._meta | keys), sessionRead: ._meta.sessionRead.supported}' \
        "$private/caps.json" | display_paths
    show_command qmacp --agent "@$agent" ext list
    client --agent "@$agent" ext list > "$private/ext-list.json" 2> "$private/ext-list.stderr" || fail "@$agent ext list failed"
    jq -ce '{advertisedKeys: [.advertised[] | .key] | unique,
        loadedSessionReadCommands: [.commands[] | select(.method == "_session/read") | .name]} |
        select(.loadedSessionReadCommands == [])' "$private/ext-list.json" | display_paths

    say "@$agent: start one read-only writer"
    pace
    show_command qmacp --agent "@$agent" prompt --new --cwd WORKTREE --timeout "$T" -
    timeout -k 3 "$((T + 5))" qmacp --quiet --permission reject-once --agent "@$agent" \
        --trace "$private/writer.trace" prompt --new --cwd "$WT" --timeout "$T" - \
        < "$HERE/task.md" > "$private/writer.ndjson" 2> "$private/writer.stderr" &
    writer=$!
    writer_slot=${#CHILDREN[@]}
    CHILDREN+=("$writer")
    deadline=$((SECONDS + 30))
    while (( SECONDS < deadline )); do
        S=$(jq -Rrs '[split("\n")[] | fromjson? | select(.type == "session") | .sessionId] | first // empty' \
            "$private/writer.ndjson")
        [[ -z $S ]] || break
        kill -0 "$writer" 2>/dev/null || break
        sleep 0.1
    done
    identifier "$S" || fail "@$agent writer did not return a usable session ID"
    GATE_SESSION=$S

    say "@$agent: the raw call"
    show_command qmacp --agent "@$agent" call _session/read --param sessionId=SESSION_ID --param 'replayFrom[type]=start'
    if client --agent "@$agent" call _session/read --param "sessionId=$S" --param 'replayFrom[type]=start' \
        > "$private/raw.json" 2> "$private/raw.stderr"; then
        jq -ce '{cursorReturned: (.cursorId | type == "string")}' "$private/raw.json"
    else
        say 'The transcript is not readable yet; retry the raw call after the writer ends'
    fi

    say 'The same request, with typed arguments and a capability gate'
    cat "$manifest"
    show_command qmacp --ext adapters.toml ext describe adapters session read
    client --ext "$manifest" ext describe adapters session read | jq -c 'del(.source)'

    say "@$agent: tail from a separate qmacp process"
    # Allow a final drain after the writer finishes, even for very short turns.
    # Count a poll only after a start read actually replayed updates.
    while :; do
        if ! kill -0 "$writer" 2>/dev/null; then
            finished=true
            drain=$((drain + 1))
            if (( drain > 4 )); then break; fi
        fi
        step=$((step + 1))
        rc=0
        if [[ -z $cursor ]]; then
            read_tail read || rc=$?
            if (( rc == 0 )); then
                cursor=$cursor_result
                if (( replayed > 0 )); then read_events=$((read_events + replayed)); fi
            elif $finished; then
                break
            fi
        else
            read_tail poll "$cursor" || rc=$?
            case $rc in
                0) cursor=$cursor_result
                   if (( read_events > 0 )); then polled=true; fi
                   if $finished; then
                       if (( read_events == 0 )); then
                           # A cursor may have been issued before any updates were persisted.
                           # Do one full read and one poll after that read.
                           cursor=''
                       else
                           break
                       fi
                   fi ;;
                2) cursor='' ;;
                *) if $finished; then break; fi ;;
            esac
        fi
        sleep 3
    done
    wait "$writer" || fail "@$agent writer did not finish successfully"
    unset "CHILDREN[$writer_slot]"
    jq -es 'any(.[]; .type == "done" and .ok and .stopReason == "endTurn")' "$private/writer.ndjson" >/dev/null ||
        fail "@$agent writer did not report endTurn"
    if [[ ! -s $private/raw.json ]] || ! jq -e '.cursorId | type == "string"' "$private/raw.json" >/dev/null; then
        say "@$agent: raw call after the writer finished"
        client --agent "@$agent" call _session/read --param "sessionId=$S" --param 'replayFrom[type]=start' \
            > "$private/raw-final.json" 2> "$private/raw-final.stderr" || fail "@$agent raw call failed"
        jq -ce 'select(.cursorId | type == "string") | {cursorReturned:true}' "$private/raw-final.json"
    fi

    writer_done=$(jq -rs '
        (first(.[] | select(.dir == "out" and .frame.method == "session/prompt")) | .frame.id) as $id |
        first(.[] | select(.dir == "in" and .frame.id == $id and .frame.result.stopReason != null)) | .ts // empty' \
        "$private/writer.trace")
    [[ -n $writer_done ]] || fail "@$agent writer completion missing from trace"
    if jq -es --arg finished "$writer_done" 'any(.[]; .dir == "in" and .ts < $finished and
        .frame.method == "session/update" and (.frame.params.update.sessionUpdate |
            IN("user_message_chunk", "agent_message_chunk", "tool_call", "tool_call_update", "cursor_update")))' \
        "$private"/[0-9]*.trace >/dev/null; then
        live=true
    fi
    printf '@%s: replayed events before writer finished: %s\n' "$agent" "$live"
    jq -n --arg agent "$agent" --argjson readEvents "$read_events" --argjson polled "$polled" --argjson live "$live" \
        '{agent:$agent, startReadEvents:$readEvents, pollSucceededAfterRead:$polled, eventsBeforeWriterFinished:$live}' \
        > "$RUN_OUT/$agent.json"
}

GATE_SESSION=''
for agent in "${AGENTS[@]}"; do
    run_adapter "$agent"
done
say 'Capability gate: the same session read against OpenCode'
pace
show_command qmacp --ext adapters.toml --agent @opencode --trace gate.trace ext adapters session read SESSION_ID
rc=0
client --ext "$manifest" --agent @opencode --trace "$LAB/evidence/gate.trace" ext adapters session read "$GATE_SESSION" \
    > "$LAB/evidence/gate.json" 2> "$LAB/evidence/gate.stderr" || rc=$?
[[ $rc == 3 ]] || fail "expected unsupported exit 3, got $rc"
jq -sec 'first(.[] | select(.kind == "unsupported")) | {kind, error}' \
    "$LAB/evidence/gate.json" "$LAB/evidence/gate.stderr" | display_paths
jq -se '[.[] | select(.dir == "out") | .frame.method] == ["initialize"]' "$LAB/evidence/gate.trace" >/dev/null ||
    fail 'gate sent more than initialize'
printf 'Exit %s; only initialize was sent\n' "$rc"
jq -se 'any(.[]; .startReadEvents > 0 and .pollSucceededAfterRead)' "$RUN_OUT"/*.json >/dev/null ||
    fail 'no adapter replayed events and then completed a cursor poll'
