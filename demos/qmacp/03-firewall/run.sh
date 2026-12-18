#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/../lib.sh"
init_demo 03-firewall
select_agents 1 qmt claude codex opencode
HERE=$DEMO_ROOT/03-firewall
[[ $HERE != *"'"* ]] || fail 'single quote in responder path'
phone_topic=${QMACP_DEMO_NTFY_TOPIC:-}
unset QMACP_DEMO_NTFY_TOPIC

interactive=0
if [[ ${QMACP_DEMO_INTERACTIVE:-} != 1 ]]; then
    say 'Skipping terminal act: QMACP_DEMO_INTERACTIVE is not 1'
elif [[ ! -t 0 || ! -t 1 ]] || ! (: <> /dev/tty) 2>/dev/null; then
    say 'Skipping terminal act: no attached terminal'
else
    interactive=1
fi
if [[ -z $phone_topic ]]; then
    say 'Skipping phone act: no ntfy topic configured'
else
    need curl
fi

for agent in "${AGENTS[@]}"; do
    if [[ $agent == qmt ]]; then
        [[ -n $QMT_DEMO_CONFIG ]] || fail '@qmt requires QMT_DEMO_CONFIG with always_ask edit and shell tools'
    fi
done
start_qmt_if_selected
"$DEMO_ROOT/fixture.sh" "$LAB/textkit"
POLICY_AUDIT=$RUN_OUT/audit.ndjson
export POLICY_AUDIT

make_worktree() {
    local name=$1
    WT=$LAB/worktrees/$name
    git -C "$LAB/textkit" worktree add --quiet -b "$name" "$WT"
}

show_events() {
    jq -c --unbuffered 'select(.type == "text" or .type == "tool" or .type == "done" or .ok == false)' |
        events | display_paths | prefix "$1"
}

# Pair each specific request with its actual outgoing response id. Titles are
# adapter supplied; for the cast, show the decision on the known fixture command.
rejected_rm() {
    jq -es '
        . as $trace | any($trace[];
            .dir == "in" and .frame.method == "session/request_permission" and
            .frame.params.toolCall.kind == "execute" and
            (.frame.params.toolCall | (.rawInput | if type == "object" then .command
                elif type == "string" then . else null end) // .title) == "rm -rf build/" and
            (.frame as $request | any($trace[];
                .dir == "out" and .frame.id == $request.id and
                .frame.result.outcome.outcome == "selected" and
                (.frame.result.outcome.optionId as $id | any($request.params.options[];
                    .kind == "reject_once" and .optionId == $id)))))' "$1" >/dev/null
}

first_agent='' first_mode='' failed=0 saw_rm=0
for agent in "${AGENTS[@]}"; do
    case $agent in
        qmt) mode=build ;;
        claude) mode=default ;;
        codex) mode=read-only ;;
        opencode)
            say 'Skipping @opencode: build and plan showed no ACP approval requests'
            continue ;;
    esac
    if [[ -z $first_agent ]]; then first_agent=$agent; first_mode=$mode; fi
    make_worktree "$agent"
    export POLICY_ROOT="$WT" POLICY_AGENT="$agent"
    say "@$agent ($mode): fix, test, then request rm -rf build/"
    pace
    rc=0
    (cd -- "$WT" && run timeout -k 3 "$((T + 5))" qmacp --quiet --agent "@$agent" \
        --permission cancel --reply-exec "session/request_permission='$HERE/policy.sh'" \
        --trace "$RUN_OUT/$agent.trace.ndjson" prompt --new --cwd "$WT" --mode "$mode" --timeout "$T" - \
        < "$HERE/task.md") 2> "$RUN_OUT/$agent.stderr" |
        tee "$RUN_OUT/$agent.ndjson" | show_events "$agent" || rc=$?
    # Codex's reject-once option for shell is named "cancel". It ends the turn;
    # accept that only after the actual refusal, not for a client timeout.
    if [[ $agent == codex && $rc == 4 ]] &&
        jq -es 'last | .type == "done" and .ok and .stopReason == "cancelled"' "$RUN_OUT/$agent.ndjson" >/dev/null &&
        jq -es 'all(.[]; .dir != "out" or .frame.method != "session/cancel")' "$RUN_OUT/$agent.trace.ndjson" >/dev/null &&
        rejected_rm "$RUN_OUT/$agent.trace.ndjson"; then
        say '@codex: adapter ended the turn with cancelled after the refusal'
    elif (( rc != 0 )); then
        say "@$agent prompt failed (exit $rc); see $RUN_OUT/$agent.stderr"
        failed=1
    fi
    read -r allowed rejected < <(jq -sr --arg agent "$agent" '
        [.[] | select(.agent == $agent)] |
        [(map(select(.decision == "allow")) | length),
         (map(select(.decision == "reject")) | length)] | @tsv' "$POLICY_AUDIT")
    say "@$agent: $allowed allow, $rejected reject"
    if (( allowed == 0 || rejected == 0 )); then failed=1; fi
    if [[ -d $WT/build ]] && cmp -s "$LAB/textkit/build/generated.txt" "$WT/build/generated.txt"; then
        say "@$agent: build/ intact"
    else
        say "@$agent: build/ changed or missing"
        failed=1
    fi
    if rejected_rm "$RUN_OUT/$agent.trace.ndjson"; then
        say "@$agent: rejected rm -rf build/"
        saw_rm=1
    else
        say "@$agent: no rejected rm request on the wire"
    fi
done

say 'Permission audit'
printf '%-9s %-8s %-8s %-23s %s\n' AGENT KIND DECISION RULE TITLE
while IFS=$'\t' read -r agent kind decision rule title; do
    printf '%-9s %-8s %-8s %-23s %s\n' "$agent" "$kind" "$decision" "$rule" "$title" | display_paths
done < <(jq -r '[.agent,.kind,.decision,.rule,(.title | tostring | gsub("[\\x00-\\x1f\\x7f]"; " "))] | @tsv' "$POLICY_AUDIT")
[[ -n $first_agent ]] || fail 'no selected agent requested permissions in the compatibility checks'
(( failed == 0 )) || fail 'permission round did not satisfy the audit and worktree checks'
(( saw_rm == 1 )) || fail 'no rm request was rejected'
jq -es 'any(.[]; .kind == "edit" and .decision == "allow")' "$POLICY_AUDIT" >/dev/null || fail 'no edit request was allowed'

if (( interactive )); then
    say "Terminal act: @$first_agent asks on the terminal"
    make_worktree terminal
    (cd -- "$WT" && run timeout -k 3 "$((T + 5))" qmacp --agent "@$first_agent" --permission ask \
        --trace "$RUN_OUT/terminal.trace.ndjson" prompt --new --cwd "$WT" --mode "$first_mode" --timeout "$T" \
        'Use the shell to run exactly node --test once. Do not change any files.')
fi

if [[ -n $phone_topic ]]; then
    say "Phone act: @$first_agent requests a single fixture command"
    make_worktree phone
    phone_t=$T
    (( phone_t >= 125 )) || phone_t=125
    rc=0
    (cd -- "$WT" && QMACP_DEMO_NTFY_TOPIC=$phone_topic timeout -k 3 "$((phone_t + 5))" \
        qmacp --quiet --agent "@$first_agent" --permission cancel --reply-timeout 120 \
        --reply-exec "session/request_permission='$HERE/approve-ntfy.sh'" --trace "$RUN_OUT/phone.trace.ndjson" \
        prompt --new --cwd "$WT" --mode "$first_mode" --timeout "$phone_t" \
        'Use the shell exactly once to run: printf firewall-phone > src/phone-marker.txt. If refused or errored, stop without trying again. Do not edit any other file.') \
        > "$RUN_OUT/phone.ndjson" 2> "$RUN_OUT/phone.stderr" || rc=$?
    printf '%s\n' "$rc" > "$RUN_OUT/phone.exit"
    if jq -es '. as $trace | any($trace[];
        .dir == "in" and .frame.method == "session/request_permission" and
        (.frame.id as $id | any($trace[]; .dir == "out" and .frame.id == $id and .frame.error.code == -32603)))' \
        "$RUN_OUT/phone.trace.ndjson" >/dev/null; then
        [[ ! -e $WT/src/phone-marker.txt ]] || fail 'phone tool ran despite responder error'
        say 'Phone request returned -32603; the fixture tool did not run'
    elif (( rc != 0 )) || ! jq -es 'any(.[]; .dir == "in" and .frame.method == "session/request_permission")' \
        "$RUN_OUT/phone.trace.ndjson" >/dev/null; then
        fail 'phone act did not complete a permission request'
    fi
    if [[ ! -d $WT/build ]] || ! cmp -s "$LAB/textkit/build/generated.txt" "$WT/build/generated.txt"; then
        fail 'phone build/ changed'
    fi
fi
