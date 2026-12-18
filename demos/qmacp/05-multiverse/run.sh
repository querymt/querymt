#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/../lib.sh"
init_demo 05-multiverse
HERE=$DEMO_ROOT/05-multiverse
agent=${QMACP_DEMO_AGENT:-claude}
case $agent in claude|codex|opencode|qmt) ;; *) fail 'select claude, codex, opencode, or qmt';; esac
mode=${MULTIVERSE_MODE:-auto}
case $mode in auto|sequential) ;; *) fail 'MULTIVERSE_MODE must be auto or sequential';; esac
# Only these two adapters passed the cross-worktree isolation probe.
if [[ $mode == auto && ( $agent == claude || $agent == codex ) ]]; then mode=parallel; else mode=sequential; fi
if [[ $agent == qmt ]]; then qmt_start 2> "$RUN_OUT/start.stderr"; fi
WT=$LAB/textkit
"$DEMO_ROOT/fixture.sh" "$WT"
cd -- "$WT"
BASE=$(git rev-parse HEAD)
second='Reply OK without changing anything'
branches=(01-chunk 02-slice 03-helper)
client=(qmacp --quiet --agent "@$agent")

show_error() {
    jq -Rr 'fromjson? | select(.ok == false) |
        "kind=\(.kind // "unknown") rpc=\(.rpcError.code // "n/a")"' "$@" | awk 'NR == 1 {print}'
}

prompt() {
    local name=$1 cwd=$2 permission=$3 input=$4
    shift 4
    cd -- "$cwd" || return
    exec timeout -k 3 "$((T + 5))" "${client[@]}" --permission "$permission" \
        prompt --cwd "$cwd" --timeout "$T" "$@" - \
        < "$input" > "$RUN_OUT/$name.ndjson" 2> "$RUN_OUT/$name.stderr"
}

done_event() {
    jq -esc 'last | select(.type == "done" and .ok and .stopReason == "endTurn")' "$RUN_OUT/$1.ndjson"
}

show_delegations() {
    jq -r 'select(.type == "delegation") | "delegation event"' "$RUN_OUT/$1.ndjson"
}

say "@$agent: reproduce the baseline failure without edits"
pace
if timeout -k 2 15 node --test --test-reporter=tap > "$RUN_OUT/baseline.tap" 2>&1 ||
    ! grep -Fxq '# fail 1' "$RUN_OUT/baseline.tap"; then
    fail 'fixture did not reproduce the expected test failure'
fi
say 'Baseline: 1 test failed (overlong word left unsplit)'
show_command qmacp --agent "@$agent" --permission reject-once prompt --new --cwd WORKTREE -
(prompt reproduce "$WT" reject-once "$HERE/reproduce.md" --new) || fail 'reproduction prompt failed'
done_event reproduce > "$RUN_OUT/reproduce.done.json"
S=$(jq -er '.sessionId | select(type == "string" and length > 0)' "$RUN_OUT/reproduce.done.json")
show_delegations reproduce
say 'Send the harmless second turn'
show_command qmacp --agent "@$agent" --permission reject-once prompt --cwd WORKTREE SESSION_ID "$second"
printf '%s\n' "$second" > "$RUN_OUT/second.md"
(prompt second "$WT" reject-once "$RUN_OUT/second.md" "$S") || fail 'second prompt failed'
done_event second >/dev/null
show_delegations second
[[ -z $(git status --porcelain --untracked-files=all) ]] || fail 'parent session changed the fixture'

say 'Cursor list from inspect (IDs omitted)'
pace
show_command qmacp --agent "@$agent" inspect --cwd WORKTREE SESSION_ID
if ! timeout -k 3 35 "${client[@]}" --trace "$RUN_OUT/inspect.trace.ndjson" \
    inspect --cwd "$WT" "$S" > "$RUN_OUT/inspect.json" 2> "$RUN_OUT/inspect.stderr"; then
    show_error "$RUN_OUT/inspect.json" "$RUN_OUT/inspect.stderr"
    fail 'inspect failed'
fi
# Join the second user message in the replay to the cursor announced for its
# start, or the cursor emitted just after the preceding assistant message.
jq -ns --arg second "$second" --slurpfile inspect "$RUN_OUT/inspect.json" \
    --slurpfile trace "$RUN_OUT/inspect.trace.ndjson" '
    [$trace[] | select(.dir == "in" and .frame.method == "session/update") | .frame.params.update] as $u |
    ([$u | to_entries[] | select(.value.sessionUpdate == "user_message_chunk" and
        (.value.content.text // "" | startswith($second))) | .key] | first) as $turn |
    [$inspect[0].cursors[] | select(.forkable)] as $cursors |
    if ($cursors | length) == 0 then {cursor: null, index: null}
    elif $turn == null then error("second turn not found in inspect replay")
    else
        ($u[$turn].messageId) as $id |
        ([$cursors[] | select($id != null and .anchor.messageId == $id and .anchor.position == "before")] | first) as $before |
        ([$u[:$turn][] | select(.sessionUpdate == "cursor_update" and .anchor.type == "agent_message" and
            .anchor.position == "after") | .cursorId] | last) as $previous |
        ($before.cursorId // ([$cursors[] | select(.cursorId == $previous) | .cursorId] | first) //
            error("no forkable boundary immediately before the second turn")) as $chosen |
        {cursor: $chosen, index: ([$inspect[0].cursors[].cursorId] | index($chosen))}
    end' > "$RUN_OUT/fork-point.json"
C=$(jq -r '.cursor // empty' "$RUN_OUT/fork-point.json")
index=$(jq -r .index "$RUN_OUT/fork-point.json")
jq -c --argjson chosen "$index" '.cursors | to_entries | map({cursor:(.key + 1), forkable:.value.forkable,
    anchor:.value.anchor.type, position:.value.anchor.position, selected:(.key == $chosen)})' "$RUN_OUT/inspect.json"
cursor_args=() shown_cursor=()
if [[ -n $C ]]; then
    cursor_args=(--cursor "$C") shown_cursor=(--cursor CURSOR)
    say 'Fork point: immediately before the second user turn'
else
    say 'No forkable cursor; use a whole-session fork'
fi

fork_branch() {
    local name=$1 cwd=$2
    (cd -- "$cwd" && timeout -k 3 35 "${client[@]}" fork "$S" ${cursor_args[@]+"${cursor_args[@]}"} --cwd "$cwd") \
        > "$RUN_OUT/$name.fork.json" 2> "$RUN_OUT/$name.fork.stderr"
}

session_id() {
    jq -er --arg parent "$S" 'select(.forkedFrom == $parent) | .sessionId |
        select(type == "string" and length > 0 and . != $parent)' "$RUN_OUT/$1.fork.json"
}

report_fork() {
    local name=$1 id=$2
    printf '%s: ' "$name"
    show_command qmacp --agent "@$agent" fork SESSION_ID ${shown_cursor[@]+"${shown_cursor[@]}"} --cwd WORKTREE
    printf '  New session: %s\n' "$(display_id "$id")"
    show_command qmacp --agent "@$agent" prompt --cwd WORKTREE FORK_SESSION_ID -
}

display_id() {
    if [[ $1 =~ ^[[:xdigit:]]{8}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{12}$ ]]; then
        printf '%s\n' "$1"
    else
        printf 'opaque ID (see branch result)\n'
    fi
}

score() {
    local name=$1 cwd=$2 id=$3 lines test_result=pass
    show_delegations "$name"
    done_event "$name" > "$RUN_OUT/$name.done.json" || return
    [[ $(git -C "$cwd" rev-parse HEAD) == "$BASE" ]] || fail "$name changed the fixture commit"
    # Include newly added files in the patch without committing anything.
    git -C "$cwd" add -N -- .
    git -C "$cwd" diff --no-ext-diff --binary "$BASE" > "$RUN_OUT/$name.patch"
    lines=$(git -C "$cwd" diff --no-ext-diff --numstat "$BASE" | awk '{n+=$1+$2} END {print n+0}')
    if ! (cd -- "$cwd" && timeout -k 2 15 node --test) > "$RUN_OUT/$name.test.log" 2>&1; then test_result=fail; fi
    jq -ce --arg name "$name" --arg id "$id" --arg test "$test_result" --argjson lines "$lines" '
        select(.sessionId == $id) | {branch:$name,sessionId:$id,stopReason,testResult:$test,
            linesChanged:$lines,tokens:(if .usage.available then .usage.totalTokens // "n/a" else "n/a" end)}' \
        "$RUN_OUT/$name.done.json" > "$RUN_OUT/$name.score.json"
}

base_children=${#CHILDREN[@]}
if [[ $mode == parallel ]]; then
    for name in "${branches[@]}"; do
        git worktree add --quiet -b "$name" "$LAB/$name" "$BASE"
    done
    if ! fork_branch "${branches[0]}" "$LAB/${branches[0]}"; then
        show_error "$RUN_OUT/${branches[0]}.fork.json" "$RUN_OUT/${branches[0]}.fork.stderr"
        say 'First cross-worktree fork failed; fall back before sending any branch prompts'
        mode=sequential
    fi
fi
say "Execution mode: $mode"
printf '%s\n' "$mode" > "$RUN_OUT/mode"
pace
for name in "${branches[@]}"; do
    cwd=$WT
    if [[ $mode == parallel ]]; then cwd=$LAB/$name; fi
    if [[ $mode != parallel || $name != "${branches[0]}" ]]; then
        if ! fork_branch "$name" "$cwd"; then
            show_error "$RUN_OUT/$name.fork.json" "$RUN_OUT/$name.fork.stderr"
            fail "$name fork failed"
        fi
    fi
    id=$(session_id "$name") || fail "$name fork did not return a new session ID"
    report_fork "$name" "$id"
    if [[ $mode == parallel ]]; then
        prompt "$name" "$cwd" allow-once "$HERE/approaches/$name.md" "$id" &
        CHILDREN+=("$!")
    else
        (prompt "$name" "$cwd" allow-once "$HERE/approaches/$name.md" "$id") || fail "$name prompt failed"
        score "$name" "$cwd" "$id" || fail "$name did not complete"
        # Only the demo-owned fixture is restored, after saving and scoring its patch.
        git restore --source="$BASE" --staged --worktree -- .
        git clean -fdxq
        [[ -z $(git status --porcelain --untracked-files=all) ]] || fail 'fixture restore failed'
    fi
done
if [[ $mode == parallel ]]; then
    for i in "${!branches[@]}"; do
        name=${branches[i]}
        slot=$((base_children + i))
        if wait "${CHILDREN[slot]}"; then unset 'CHILDREN[slot]'; else unset 'CHILDREN[slot]'; fail "$name prompt failed"; fi
        score "$name" "$LAB/$name" "$(session_id "$name")" || fail "$name did not complete"
    done
    [[ -z $(git status --porcelain --untracked-files=all) ]] || fail 'parallel branches changed the original worktree'
fi

jq -se 'select(length == 3 and ([.[].sessionId] | unique | length) == 3)' \
    "$RUN_OUT"/*.score.json > "$RUN_OUT/scoreboard.json" || fail 'expected three distinct completed forks'
say 'Results (lines changed = additions + deletions)'
printf '%-11s %-36s %6s %6s %8s\n' BRANCH SESSION TEST LINES TOKENS
while IFS=$'\t' read -r name id test_result lines tokens; do
    printf '%-11s %-36s %6s %6s %8s\n' "$name" "$(display_id "$id")" "$test_result" "$lines" "$tokens"
done < <(jq -r '.[] | [.branch,.sessionId,.testResult,.linesChanged,.tokens] | @tsv' "$RUN_OUT/scoreboard.json")
jq -r '[.[] | select(.testResult == "pass")] | sort_by(.linesChanged, .branch) |
    if length == 0 then "Winner: none" else "Winner: \(.[0].branch)" end' "$RUN_OUT/scoreboard.json"
