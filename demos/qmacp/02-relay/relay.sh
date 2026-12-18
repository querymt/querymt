#!/usr/bin/env bash
set -euo pipefail
umask 077

# This script is invoked only from the disposable conductor worktree.
state=$(cd -- "$PWD/../../relay" && pwd -P)
# shellcheck disable=SC1091
source "$state/env"
[[ $(pwd -P) == "$RELAY_CONDUCTOR_WT" ]] || { echo 'Run from the conductor worktree' >&2; exit 1; }

usage() { echo 'Usage: relay.sh dispatch planner|implementer BRIEF_FILE | finish' >&2; exit 1; }

update_state() {
    local status=$1 stage=$2
    jq --arg status "$status" --arg stage "$stage" '.status = $status | .stage = $stage' \
        "$registration" > "$registration.tmp"
    mv -- "$registration.tmp" "$registration"
}

work() {
    local id=$1 role agent worktree permission result seconds
    registration=$state/callbacks/$id.json
    role=$(jq -er .role "$registration")
    agent=$(jq -er .agent "$registration")
    worktree=$RELAY_CONDUCTOR_WT
    permission=reject-once
    if [[ $role == implementer ]]; then
        worktree=$RELAY_IMPLEMENTER_WT
        permission=allow-once
    fi
    stage=worker
    trap 'rc=$?; if (( rc != 0 )); then update_state failed "$stage"; fi' EXIT
    trap 'exit 143' TERM
    trap 'exit 130' INT
    seconds=$(( RELAY_DEADLINE - $(date +%s) ))
    (( seconds > 0 ))
    (( seconds <= RELAY_TIMEOUT )) || seconds=$RELAY_TIMEOUT
    (
        cd -- "$worktree"
        qmacp --quiet --agent "@$agent" --permission "$permission" \
            prompt --new --cwd "$worktree" --timeout "$seconds" - < "$state/briefs/$id.md"
    ) > "$state/logs/$id.worker.ndjson" 2> "$state/logs/$id.worker.stderr"
    result=$state/results/$id.md
    jq -ers 'last | select(.type == "done" and .ok and .stopReason == "endTurn") | .text | select(type == "string" and length > 0)' \
        "$state/logs/$id.worker.ndjson" > "$result"

    stage=callback
    jq -nr --arg id "$id" --arg resource "$role" --rawfile result "$result" '
        "---\ntype: qmacp_callback\n" +
        "callback_id: \($id | tojson)\n" +
        "event_id: \(($id + "/terminal") | tojson)\n" +
        "event: \("completed" | tojson)\n" +
        "resource: \($resource | tojson)\n---\n\n" +
        "## Callback\n\n\($result)"' > "$state/results/$id.callback.md"
    qmacp --quiet --agent @qmt prompt --delivery auto --until-idle false --timeout "$seconds" \
        "$RELAY_CONDUCTOR" - < "$state/results/$id.callback.md" \
        > "$state/logs/$id.callback.ndjson" 2> "$state/logs/$id.callback.stderr"
    jq -es 'any(.[]; .ok and .deliveryState == "accepted" and
        ((.type == "done" and .delivery == "prompt" and .stopReason == "endTurn") or
         (.type == "submitted" and (.delivery == "queue" or .delivery == "steer") and (.receipt | type == "object"))))' \
        "$state/logs/$id.callback.ndjson" >/dev/null
    update_state delivered callback
}

case ${1:-} in
    dispatch)
        [[ $# == 3 && -f $3 ]] || usage
        role=$2
        case $role in
            planner) agent=${RELAY_PLANNER:-claude} ;;
            implementer) agent=${RELAY_IMPLEMENTER:-codex} ;;
            *) usage ;;
        esac
        case $agent in claude|codex|opencode|qmt|mock) ;; *) usage ;; esac
        remaining=$(( RELAY_DEADLINE - $(date +%s) ))
        (( remaining > 0 )) || { echo 'Relay deadline expired' >&2; exit 1; }
        mkdir -- "$state/$role.dispatch" || { echo 'Role already dispatched' >&2; exit 1; }
        id=$(node -p 'require("node:crypto").randomUUID()')
        cp -- "$3" "$state/briefs/$id.md"
        jq -nc --arg id "$id" --arg role "$role" --arg agent "$agent" \
            '{callbackId:$id,role:$role,agent:$agent,status:"registered"}' > "$state/callbacks/$id.json"
        # GNU timeout gives the worker its own process group, outside the tool's group.
        nohup timeout -k 3 "$remaining" bash "$0" worker "$id" \
            </dev/null > "$state/logs/$id.log" 2>&1 &
        printf '%s\n' "$!" > "$state/$role.dispatch/pid"
        jq -nc --arg id "$id" '{callbackId:$id}'
        ;;
    worker)
        [[ $# == 2 && $2 =~ ^[a-f0-9-]{36}$ ]] || usage
        work "$2"
        ;;
    finish)
        [[ $# == 1 ]] || usage
        : > "$state/done"
        printf 'Relay finish recorded\n'
        ;;
    *) usage ;;
esac
