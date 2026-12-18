#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/../lib.sh"
init_demo 01-bakeoff
select_agents 2 qmt claude codex opencode
start_qmt_if_selected
HERE=$DEMO_ROOT/01-bakeoff
"$DEMO_ROOT/fixture.sh" "$LAB/textkit"

# Keep the client and the stream renderer separate so a signal can stop our client
# (and, via qmacp, its stdio adapter) without waiting for the whole prompt timeout.
turn() {
    local agent=$1 cwd=$2 input=$3 name=$4
    shift 4
    local out=$RUN_OUT/$name start=$SECONDS client='' viewer='' rc=0 render=0
    local cmd=(qmacp --quiet --agent "@$agent" --trace "$out.trace.ndjson" "$@"
        prompt --new --cwd "$cwd" --timeout "$T" -)
    trap '[[ -z $client ]] || kill -TERM "$client" 2>/dev/null || :; [[ -z $viewer ]] || wait "$viewer" || :; [[ -z $client ]] || wait "$client" || :; exit 143' TERM INT
    { show_command "${cmd[@]}"; printf '  < %s\n' "$input"; } | display_paths | prefix "$agent"
    mkfifo -- "$out.fifo"
    (tee "$out.ndjson" | events | display_paths | prefix "$agent") < "$out.fifo" &
    viewer=$!
    timeout -k 3 "$T" "${cmd[@]}" < "$input" > "$out.fifo" 2> "$out.stderr" &
    client=$!
    wait "$client" || rc=$?
    client=''
    wait "$viewer" || render=$?
    viewer=''
    rm -f -- "$out.fifo"
    printf '%s\n' "$rc" > "$out.exit"
    printf '%s\n' "$((SECONDS - start))" > "$out.seconds"
    jq -ce -s '[.[] | select(.type == "done" and .ok == true)] | last // empty' \
        "$out.ndjson" > "$out.done.json" && (( render == 0 ))
}

wait_round() {
    local round=$1 i rc=0
    for ((i=0; i<${#AGENTS[@]}; i++)); do
        if ! wait "${round_pids[i]}"; then
            say "@${AGENTS[i]} did not complete round $round; see $RUN_OUT"
            rc=1
        fi
        unset 'CHILDREN[${round_indices[i]}]'
    done
    (( rc == 0 )) || fail "round $round incomplete"
    round_pids=() round_indices=()
}

spawn_turn() {
    turn "$@" &
    local pid=$! index=${#CHILDREN[@]}
    CHILDREN+=("$pid")
    # The only retained child before either round is the private qmtcode.
    round_pids+=("$pid")
    round_indices+=("$index")
}

round_pids=() round_indices=()
say 'Round 1: fix the same test in parallel, one worktree per agent'
pace
for agent in "${AGENTS[@]}"; do
    git -C "$LAB/textkit" worktree add --quiet -b "$agent" "$LAB/worktrees/$agent"
    spawn_turn "$agent" "$LAB/worktrees/$agent" "$HERE/task.md" "$agent"
done
wait_round 1

first=${AGENTS[0]}
say "Raw qmacp done event (@$first)"
display_paths < "$RUN_OUT/$first.done.json"
for agent in "${AGENTS[@]}"; do
    WT=$LAB/worktrees/$agent
    git -C "$WT" diff --no-ext-diff --binary HEAD > "$RUN_OUT/$agent.patch"
    lines=$(git -C "$WT" diff --no-ext-diff --numstat HEAD | awk '{n+=$1+$2} END {print n+0}')
    test_result=pass
    if ! (cd -- "$WT" && timeout -k 3 "$T" node --test) > "$RUN_OUT/$agent.test.log" 2>&1; then
        test_result=fail
    fi
    jq -c --arg agent "$agent" --argjson seconds "$(<"$RUN_OUT/$agent.seconds")" \
        --argjson lines "$lines" --arg test "$test_result" '
        {agent: $agent, stopReason, tokens: (if .usage.available then .usage.totalTokens // "n/a" else "n/a" end),
         seconds: $seconds, linesChanged: $lines, testResult: $test}' \
        "$RUN_OUT/$agent.done.json" > "$RUN_OUT/$agent.score.json"
done

say 'Round 2: review the next patch in a clean worktree under reject-once'
pace
for ((i=0; i<${#AGENTS[@]}; i++)); do
    agent=${AGENTS[i]}
    next=${AGENTS[(i+1)%${#AGENTS[@]}]}
    WT=$LAB/worktrees/review-$agent
    git -C "$LAB/textkit" worktree add --quiet -b "review-$agent" "$WT"
    {
        cat -- "$HERE/review.md"
        printf '\nPatch from @%s:\n```diff\n' "$next"
        cat -- "$RUN_OUT/$next.patch"
        printf '\n```\n'
    } > "$RUN_OUT/$agent.review.md"
    spawn_turn "$agent" "$WT" "$RUN_OUT/$agent.review.md" "$agent.review" --permission reject-once
done
wait_round 2

rows=()
for agent in "${AGENTS[@]}"; do
    clean=true
    [[ -z $(git -C "$LAB/worktrees/review-$agent" status --porcelain) ]] || clean=false
    row=$RUN_OUT/$agent.row.json
    jq -c --argjson clean "$clean" --slurpfile verdict "$RUN_OUT/$agent.review.done.json" '
        . + {verdict: ($verdict[0].text // "" | split("\n") | map(select(test("\\S"))) | first // "n/a"),
             cleanWorktree: $clean}' "$RUN_OUT/$agent.score.json" > "$row"
    rows+=("$row")
done
jq -s . "${rows[@]}" > "$RUN_OUT/scoreboard.json"
jq -e --argjson count "${#AGENTS[@]}" 'length == $count' "$RUN_OUT/scoreboard.json" >/dev/null
say 'Scoreboard (tracked lines changed, additions + deletions)'
printf '%-10s %-13s %7s %7s %7s %6s %7s  %s\n' AGENT STOP TOKENS SECONDS LINES TEST CLEAN VERDICT
while IFS=$'\t' read -r agent stop tokens seconds lines test_result clean verdict; do
    printf '%-10s %-13s %7s %7s %7s %6s %7s  %s\n' \
        "$agent" "$stop" "$tokens" "$seconds" "$lines" "$test_result" "$clean" "$verdict" | display_paths
done < <(jq -r '.[] | [.agent,.stopReason,.tokens,.seconds,.linesChanged,.testResult,.cleanWorktree,.verdict] | @tsv' "$RUN_OUT/scoreboard.json")
