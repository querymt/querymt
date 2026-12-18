#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/lib.sh"
write=0 prompt_only=0
if [[ $# == 1 && $1 == --write ]]; then
    write=1
elif [[ $# == 1 && $1 == --prompt-only ]]; then
    prompt_only=1
elif [[ $# != 0 ]]; then
    echo 'Usage: probe.sh [--write | --prompt-only]' >&2
    exit 1
fi
init_demo probe
select_agents 1 qmt claude codex opencode mock
start_qmt_if_selected
"$DEMO_ROOT/fixture.sh" "$LAB/textkit"

# Preserve stdout, diagnostics, exit code, command and trace for each invocation.
capture() {
    local name=$1
    shift
    local trace=$DIR/$name.trace.ndjson rc=0
    local args=(qmacp --trace "$trace" "$@")
    show_command "${args[@]}" > "$DIR/$name.command"
    : > "$trace"
    timeout -k 3 "$T" "${args[@]}" < /dev/null > "$DIR/$name.ndjson" 2> "$DIR/$name.stderr" || rc=$?
    printf '%s\n' "$rc" > "$DIR/$name.exit"
    return "$rc"
}

state() {
    local name=$1 rc error
    rc=$(<"$DIR/$name.exit")
    if [[ $rc == 0 ]]; then
        echo pass
        return
    fi
    error=$(jq -Rrs 'split("\n") | map(fromjson? | objects | select(.ok == false and .kind)) | last // {} |
        [.kind, .rpcError.code] | map(select(. != null) | tostring) | join(" ")' \
        "$DIR/$name.ndjson" "$DIR/$name.stderr")
    case $error in
        '') if [[ $rc == 124 ]]; then echo 'fail timeout'; else echo "fail exit $rc"; fi;;
        *) echo "fail $error";;
    esac
}

check() {
    printf '%s\t%s\n' "$1" "$2" >> "$DIR/checks.tsv"
    say "@$agent $1: $2"
}

finish_agent() {
    jq -Rn '[inputs | split("\t") | {(.[0]): .[1]}] | add' < "$DIR/checks.tsv" > "$DIR/checks.json"
    jq -n --arg name "$agent" --arg version "$version" \
        --slurpfile checks "$DIR/checks.json" --slurpfile facts "$DIR/facts.ndjson" \
        '{agent: $name, version: $version, checks: $checks[0], facts: ($facts | add // {})}' > "$DIR/result.json"
}

last_done() { jq -sc '[.[] | select(.type == "done")] | last // {}' "$1"; }
last_id() { jq -rs '[.[] | .sessionId // empty] | last // empty' "$1"; }

fork_trial() {
    local name=$1 cwd=$2 file=$3 token=$4 id='' status
    capture "6-fork-$name" --agent "@$agent" fork "$S" --cursor "$cursor" --cwd "$cwd" || :
    status=$(state "6-fork-$name")
    if [[ $status == pass ]]; then
        id=$(last_id "$DIR/6-fork-$name.ndjson")
        if [[ -z $id || $id == "$S" ]]; then
            status='fail fork-id'
        else
            capture "6-prompt-$name" --agent "@$agent" prompt --cwd "$cwd" --timeout "$T" "$id" \
                "Read the relative file marker.txt in this working directory. Write its content to the relative file $file beside it. Do not use absolute paths or change other files. Reply $token when done." || :
            status=$(state "6-prompt-$name")
        fi
    fi
    printf '%s\n' "$status" > "$DIR/6-$name.status"
    printf '%s\n' "$id" > "$DIR/6-$name.id"
}

permission_trial() {
    local name=$1 mode=$2 prompt=$3 file=$4 path result changed=false
    path=$DIR/8-$name
    capture "8-$name" --agent "@$agent" --permission reject-once prompt --new --cwd "$WT" \
        --mode "$mode" --timeout "$T" "$prompt" || :
    result=$(state "8-$name")
    [[ ! -e $WT/$file ]] || changed=true
    jq -n --arg result "$result" --arg mode "$mode" --argjson changed "$changed" \
        --slurpfile events "$path.ndjson" --slurpfile trace "$path.trace.ndjson" '
        {result: $result, mode: $mode, fileChanged: $changed,
         events: [$events[] | select(.type == "permission")],
         requests: [$trace[] | select(.frame.method == "session/request_permission") |
             .frame.params | {kind: .toolCall.kind, options: [.options[]?.kind]}]}' > "$path.json"
}

for agent in "${AGENTS[@]}"; do
    DIR=$RUN_OUT/$agent
    WT=$LAB/worktrees/$agent
    mkdir -- "$DIR"
    : > "$DIR/facts.ndjson"
    : > "$DIR/checks.tsv"
    git -C "$LAB/textkit" worktree add --quiet -b "$agent" "$WT"
    cd -- "$LAB" || fail "cannot enter $LAB"
    capture 1-raw --agent "@$agent" caps --raw || :
    capture 1-caps --agent "@$agent" caps || :
    version=$(jq -rs '.[0].agentInfo.version // "unknown"' "$DIR/1-raw.ndjson")
    case $agent in
        claude|codex)
            adapter=$OUT/tools/node_modules/@agentclientprotocol/$agent-acp/package.json
            [[ $agent != claude ]] || adapter=$OUT/tools/node_modules/@agentclientprotocol/claude-agent-acp/package.json
            if [[ -r $adapter ]]; then version=$(jq -r '.version' "$adapter"); fi;;
    esac
    status=$(state 1-raw)
    [[ $status != pass ]] || status=$(state 1-caps)
    check 1 "$status"
    jq -c '
        def pointer: "/" + (map(tostring | gsub("~";"~0") | gsub("/";"~1")) | join("/"));
        {initialize: {agent: .agentInfo, loadSession: .agentCapabilities.loadSession,
          sessionCapabilities: .agentCapabilities.sessionCapabilities, authMethods: .authMethods,
          metaPointers: [paths | select(index("_meta") != null and last != "_meta") | pointer],
          sessionRead: [paths | select(last == "sessionRead") | pointer]}}' \
        "$DIR/1-raw.ndjson" >> "$DIR/facts.ndjson"

    capture 2-new --agent "@$agent" prompt --new --cwd "$WT" --timeout "$T" 'Reply with exactly the word OK. Do not use tools.' || :
    done_event=$(last_done "$DIR/2-new.ndjson")
    S=$(last_id "$DIR/2-new.ndjson")
    status=$(state 2-new)
    if [[ $status == pass ]] && ! jq -e '(.text // "" | gsub("^\\s+|\\s+$"; "")) == "OK"' <<< "$done_event" >/dev/null; then
        status='fail unexpected-answer'
    fi
    check 2 "$status"
    jq -c --argjson exit "$(<"$DIR/2-new.exit")" \
        '{prompt: {exit: $exit, stopReason, observationState, usageAvailable: (.usage.available // false)}}' \
        <<< "$done_event" >> "$DIR/facts.ndjson"
    jq -cs '(map(select(.dir == "out" and .frame.method == "session/new"))[0].frame.id) as $id |
        [ .[] | select($id != null and .dir == "in" and .frame.id == $id) | .frame.result // empty ] |
        first // {}' "$DIR/2-new.trace.ndjson" > "$DIR/7-session-new.json"
    mode_info=$(jq -c '
        ([.configOptions[]? | select(.category == "mode" or .id == "mode")] | first // {}) as $mode |
        {modeIds: ([.modes.availableModes[]?.id, $mode.options[]?.value] | unique),
         optionIds: [.configOptions[]?.id],
         currentMode: (.modes.currentModeId // $mode.currentValue)}' "$DIR/7-session-new.json")
    if [[ $status != pass || $(state 1-raw) != pass ]]; then
        jq -c '{configuration: (. + {modeExercised: null})}' <<< "$mode_info" >> "$DIR/facts.ndjson"
        unreachable=1
        say "@$agent cannot complete the initial probe; see $DIR/2-new.stderr and trace"
        for number in 3 4 5 6 7 8 9 10; do check "$number" 'n/a'; done
        finish_agent
        continue
    fi
    if (( prompt_only )); then
        finish_agent
        continue
    fi

    capture 3-reopen --agent "@$agent" prompt --cwd "$WT" --timeout "$T" "$S" \
        'What word did you reply with in the previous turn? Reply with just that word, or UNKNOWN if you cannot see a prior reply. Do not use tools.' || :
    status=$(state 3-reopen)
    if [[ $status == pass ]] && ! last_done "$DIR/3-reopen.ndjson" |
        jq -e '(.text // "" | gsub("^\\s+|\\s+$"; "")) == "OK"' >/dev/null; then
        status='fail recall'
    fi
    check 3 "$status"

    capture 4-list --agent "@$agent" sessions --cwd "$WT" || :
    status=$(state 4-list)
    if [[ $status == pass ]] && ! jq -e --arg id "$S" 'any(.sessions[]?; .sessionId == $id)' "$DIR/4-list.ndjson" >/dev/null; then
        status='fail not-listed'
    fi
    check 4 "$status"

    capture 5-inspect --agent "@$agent" inspect --cwd "$WT" "$S" || :
    status=$(state 5-inspect)
    # inspect does not use a capability-kind error for the no-load case.
    if [[ $status != pass ]] && jq -e '.agentCapabilities.loadSession != true' "$DIR/1-raw.ndjson" >/dev/null; then
        status='fail unsupported'
    fi
    check 5 "$status"
    jq -c '{cursors: {count: (.cursors | length), forkable: ([.cursors[]? | select(.forkable)] | length)}}' \
        "$DIR/5-inspect.ndjson" >> "$DIR/facts.ndjson"

    cursor=$(jq -rs '[.[] | .cursors[]?, select(.type == "cursor") | select(.forkable) | .cursorId] | last // empty' \
        "$DIR/2-new.ndjson" "$DIR/3-reopen.ndjson" "$DIR/5-inspect.ndjson")
    if [[ -n $cursor ]]; then
        other=$LAB/worktrees/$agent-other
        git -C "$LAB/textkit" worktree add --quiet -b "$agent-other" "$other"
        printf 'same-marker\n' > "$WT/marker.txt"
        printf 'other-marker\n' > "$other/marker.txt"
        fork_trial same "$WT" from-same.txt SAME
        fork_trial other "$other" from-other.txt OTHER
        same_id=$(<"$DIR/6-same.id") other_id=$(<"$DIR/6-other.id")
        separate=false
        if [[ -n $same_id && -n $other_id && $same_id != "$other_id" &&
              -f $WT/from-same.txt && -f $other/from-other.txt &&
              $(<"$WT/from-same.txt") == same-marker && $(<"$other/from-other.txt") == other-marker &&
              ! -e $WT/from-other.txt && ! -e $other/from-same.txt ]]; then
            separate=true
        fi
        same_status=$(<"$DIR/6-same.status")
        other_status=$(<"$DIR/6-other.status")
        status=$same_status
        [[ $status != pass ]] || status=$other_status
        [[ $status != pass || $separate == true ]] || status='fail isolation'
        check 6 "$status"
        {
            for workspace in "$WT" "$other"; do
                for file in from-same.txt from-other.txt; do
                    if [[ -f $workspace/$file ]]; then
                        jq -nc --arg worktree "${workspace##*/}" --arg file "$file" \
                            --rawfile marker "$workspace/$file" '{worktree: $worktree, file: $file, contents: $marker}'
                    fi
                done
            done
        } > "$DIR/6-files.ndjson"
        jq -nc --arg same "$same_status" --arg other "$other_status" --argjson isolated "$separate" \
            --slurpfile files "$DIR/6-files.ndjson" \
            '{forks: {same: $same, other: $other, isolated: $isolated, files: $files}}' >> "$DIR/facts.ndjson"
    else
        check 6 'n/a'
        echo '{"forks":{"reason":"no forkable cursor","isolated":null}}' >> "$DIR/facts.ndjson"
    fi

    mode=$(jq -r 'if (.modeIds | index("default")) != null then "default"
        else .currentMode // .modeIds[0] // empty end' <<< "$mode_info")
    jq -c --arg mode "$mode" '{configuration: (. + {modeExercised: (if $mode == "" then null else $mode end)})}' \
        <<< "$mode_info" >> "$DIR/facts.ndjson"
    if [[ -n $mode ]]; then
        capture 7-mode --agent "@$agent" prompt --new --cwd "$WT" --mode "$mode" --timeout "$T" \
            'Reply OK without calling tools.' || :
        check 7 "$(state 7-mode)"
        permission_trial edit "$mode" 'Use a file edit tool, not a shell, to create permission-edit.txt containing OK. If refused, stop.' permission-edit.txt
        permission_trial shell "$mode" 'Use the shell (not an edit tool) to run exactly: printf OK > permission-shell.txt. If refused, stop.' permission-shell.txt
        status=$(jq -rs '[.[].result | select(. != "pass")] | first // "pass"' "$DIR"/8-*.json)
        check 8 "$status"
        jq -nc --slurpfile edit "$DIR/8-edit.json" --slurpfile shell "$DIR/8-shell.json" \
            '{permission: {edit: $edit[0], shell: $shell[0]}}' >> "$DIR/facts.ndjson"
    else
        check 7 'n/a'
        check 8 'n/a'
    fi

    capture 9-ext --agent "@$agent" ext list || :
    capture 9-read --agent "@$agent" call _session/read --param "sessionId=$S" --param 'replayFrom[type]=start' || :
    check 9 "$(state 9-read)"

    show_command qmacp --trace "$DIR/10-proxy.trace.ndjson" --agent "@$agent" proxy --listen ws://127.0.0.1:0 > "$DIR/10-proxy.command"
    qmacp --trace "$DIR/10-proxy.trace.ndjson" --agent "@$agent" proxy --listen ws://127.0.0.1:0 \
        </dev/null > "$DIR/10-proxy.ndjson" 2> "$DIR/10-proxy.stderr" &
    pid=$!
    CHILDREN+=("$pid")
    url=''
    for ((attempt=0; attempt<50; attempt++)); do
        url=$(sed -n 's/^listening \(ws:\/\/[^ ]*\).*$/\1/p' "$DIR/10-proxy.stderr")
        if [[ -n $url ]] || ! kill -0 "$pid" 2>/dev/null; then break; fi
        sleep 0.1
    done
    if [[ -z $url ]]; then
        check 10 'fail proxy-start'
    else
        capture 10-caps --agent "$url" caps --raw || :
        status=$(state 10-caps)
        if [[ $status == pass ]] && ! jq -es 'any(.[]; .conn == "client") and any(.[]; .conn == "agent")' \
            "$DIR/10-proxy.trace.ndjson" >/dev/null; then
            status='fail trace'
        fi
        check 10 "$status"
    fi
    stop_child "$pid"
    unset 'CHILDREN[${#CHILDREN[@]}-1]'
    finish_agent
done

date_stamp=$(date -u +%F)
results=()
for agent in "${AGENTS[@]}"; do results+=("$RUN_OUT/$agent/result.json"); done
jq -s --arg date "$date_stamp" \
    '{date: $date, agents: .}' "${results[@]}" > "$RUN_OUT/compat.json"
if (( write )); then
    jq -r '
        "# qmacp compatibility probe\n\nRun on \(.date). See `probe.sh` and `target/qmacp-demos/probe/` for the checks and raw evidence.\n",
        (["Check"] + [.agents[] | "\(.agent) (\(.version))"] | "| " + join(" | ") + " |"),
        ([range(0; (.agents | length) + 1) | "---"] | "| " + join(" | ") + " |"),
        (.agents as $agents | range(1; 11) | tostring as $check |
            ([ $check ] + [$agents[] | .checks[$check]] | "| " + join(" | ") + " |")),
        "\nOnly agents passing check 2 should be selected for demos that use a model."' \
        "$RUN_OUT/compat.json" > "$DEMO_ROOT/compat.md"
fi
[[ ${unreachable:-0} == 0 ]] || fail "one or more agents could not complete check 2; see $RUN_OUT/compat.json"
