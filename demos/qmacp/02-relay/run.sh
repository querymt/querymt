#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/../lib.sh"
init_demo 02-relay
HERE=$DEMO_ROOT/02-relay
state=$LAB/relay
WT=$LAB/worktrees/conductor
IW=$LAB/worktrees/implementer
mkdir -p -- "$state"/{callbacks,briefs,logs,results}
export RELAY_PLANNER=${RELAY_PLANNER:-claude} RELAY_IMPLEMENTER=${RELAY_IMPLEMENTER:-codex}
deadline=$(($(date +%s) + 1200))

# Cancel only the process groups started by this run, even on an early failure.
cleanup_relay() {
    local rc=$? role pid args
    for role in planner implementer; do
        if [[ -r $state/$role.dispatch/pid ]]; then
            read -r pid < "$state/$role.dispatch/pid"
            if [[ $pid =~ ^[0-9]+$ ]]; then
                args=$(ps -p "$pid" -o args= 2>/dev/null || :)
                if [[ $args == 'timeout -k 3 '* && $args == *'bash ./relay.sh worker '* ]]; then
                    kill -TERM "$pid" 2>/dev/null || :
                fi
            fi
        fi
    done
    set +e
    (exit "$rc")
    finish
}
trap cleanup_relay EXIT

remaining() {
    local n=$(( deadline - $(date +%s) ))
    (( n > 0 )) || return 1
    printf '%s\n' "$n"
}

qmt_start
"$DEMO_ROOT/fixture.sh" "$LAB/textkit"
git -C "$LAB/textkit" worktree add --quiet -b conductor "$WT"
git -C "$LAB/textkit" worktree add --quiet -b implementer "$IW"
mkdir -p -- "$WT/.agents/skills"
ln -s -- "$REPO/skills/qmacp" "$WT/.agents/skills/qmacp"
cp -- "$HERE/relay.sh" "$WT/relay.sh"
cat > "$WT/planner.md" <<'MD'
Read src/wrap.js and test/wrap.test.js. In at most two short sentences, name the long-word bug and recommend a focused fix. Do not edit files or run commands.
MD
cat > "$WT/implementer.md" <<'MD'
Read src/wrap.js and test/wrap.test.js. The user's redirect asks for a documentation-only change: add one short note to README.md about the unsplit overlong word in the current implementation. Do not change code or tests. Do not commit. Report the change in one sentence.
MD
cd -- "$WT"
say 'Create the conductor on private QueryMT'
S=$(timeout -k 2 15 qmacp --quiet --agent @qmt new --cwd "$WT" 2> "$RUN_OUT/new.stderr" |
    jq -er '.sessionId | select(type == "string" and length > 0)')
{
    printf 'RELAY_CONDUCTOR_WT=%q\nRELAY_IMPLEMENTER_WT=%q\nRELAY_CONDUCTOR=%q\n' "$WT" "$IW" "$S"
    printf 'RELAY_DEADLINE=%s\nRELAY_TIMEOUT=%s\n' "$deadline" "$T"
} > "$state/env"

follow_loop() {
    local n
    while [[ ! -e $state/stop-follow ]] && n=$(remaining); do
        timeout -k 2 "$n" qmacp --quiet --agent @qmt follow "$S" --timeout "$n" --interval 1 \
            >> "$RUN_OUT/follow.ndjson" 2>> "$RUN_OUT/follow.stderr" || return
        sleep 0.3
    done
}
follow_loop </dev/null &
observer=$!
CHILDREN+=("$observer")
say 'Observe the conductor with qmacp --agent @qmt follow SESSION_ID'
pace

send() {
    local name=$1 file=$2 n
    n=$(remaining) || fail 'relay deadline expired'
    timeout -k 2 "$n" qmacp --quiet --agent @qmt --permission allow-once \
        prompt --delivery auto --until-idle false --timeout "$T" "$S" - < "$file" \
        > "$RUN_OUT/$name.ndjson" 2> "$RUN_OUT/$name.stderr" || fail "conductor $name prompt failed"
}

show_callback() {
    local role=$1 file id status marker handling
    while remaining >/dev/null; do
        for file in "$state"/callbacks/*.json; do
            [[ -f $file ]] || continue
            if id=$(jq -er --arg role "$role" 'select(.role == $role) | .callbackId' "$file"); then
                break 2
            fi
        done
        sleep 0.3
    done
    [[ -n ${id:-} ]] || fail "$role was not dispatched"
    say "Dispatch: $role registered a callback"
    while remaining >/dev/null; do
        status=$(jq -er .status "$file")
        [[ $status == registered ]] || break
        sleep 0.3
    done
    [[ ${status:-} == delivered ]] || fail "$role callback not delivered (${status:-deadline})"
    jq -c --arg role "$role" 'select(.type == "done" or .type == "submitted") |
        {callback:$role, delivery, deliveryState}' "$state/logs/$id.callback.ndjson" | head_line
    marker="${role^^}_CALLBACK_HANDLED"
    # The observer may emit its final receipt just after the submitting client does.
    handling=false
    for ((i=0; i<10; i++)); do
        if marker_seen "$marker"; then handling=true; break; fi
        sleep 0.2
    done
    if $handling; then
        say "Conductor handling (follow): $marker"
    else
        say "Conductor handling (follow): no acknowledgement observed for $role"
    fi
    cp -- "$file" "$RUN_OUT/$role.json"
}

head_line() { awk 'NR==1 {print}'; }

marker_seen() {
    # Follow captures text chunks as well as a terminal aggregate. Match only assistant text.
    jq -Res --arg marker "$1" 'split("\n") | map(fromjson? |
        select(.type == "done" or (.type == "text" and .role == "assistant")) | .text // "") |
        join("") | contains($marker)' "$RUN_OUT/follow.ndjson" >/dev/null
}

send initial "$HERE/conductor.md"
show_callback planner

say 'Redirect: ask for a documentation-only change'
pace
cat > "$state/redirect.md" <<'MD'
User redirect for the relay: make this a documentation-only change rather than a code fix. The correct implementer brief is already in implementer.md. Run exactly ./relay.sh dispatch implementer implementer.md once, then end this turn. Do not change any files yourself. Wait for the implementer callback to finish the relay.
MD
send redirect "$state/redirect.md"
jq -sec 'first(.[] | select(.ok and .deliveryState == "accepted" and
    ((.type == "done" and .delivery == "prompt" and .stopReason == "endTurn") or
     (.type == "submitted" and (.delivery | IN("queue","steer")) and (.receipt | type == "object"))))) |
    {type, delivery, deliveryState} +
    (if .type == "submitted" then {receipt: {clientInputId, status: .receipt.result.status}}
     else {} end)' "$RUN_OUT/redirect.ndjson" |
    tee "$RUN_OUT/redirect-summary.json" || fail 'redirect did not return a delivery receipt'
show_callback implementer
while [[ ! -e $state/done ]]; do
    remaining >/dev/null || fail 'conductor did not finish within 20 minutes'
    sleep 0.3
done
: > "$state/stop-follow"
say 'Completion: conductor called relay.sh finish; both callbacks are delivered'
git -C "$IW" diff --stat | display_paths | tee "$RUN_OUT/implementer.diffstat"
