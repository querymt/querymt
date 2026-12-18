#!/usr/bin/env bash
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
policy=${1:-$here/policy.sh}
lab=$(mktemp -d "${TMPDIR:-/tmp}/qmacp-policy.XXXXXX")
trap 'rm -rf -- "$lab"' EXIT
export POLICY_ROOT=$lab/worktree POLICY_AUDIT=$lab/audit.ndjson POLICY_AGENT=test
mkdir -p -- "$POLICY_ROOT"/{src,test,build} "$lab/outside"
ln -s -- "$lab/outside" "$POLICY_ROOT/src/escape"

check() {
    local label=$1 expected=$2 rule=$3 reply
    if ! reply=$(bash "$policy"); then
        printf 'FAIL: %s: policy exited non-zero\n' "$label" >&2
        exit 1
    fi
    if ! jq -e --arg id "$expected" 'if $id == "" then . == {outcome:{outcome:"cancelled"}}
        else . == {outcome:{outcome:"selected",optionId:$id}} end' <<< "$reply" >/dev/null ||
        ! tail -n 1 "$POLICY_AUDIT" | jq -e --arg rule "$rule" '.rule == $rule and .agent == "test"' >/dev/null; then
        printf 'FAIL: %s: expected %s (%s), got %s\n' "$label" "${expected:-cancelled}" "$rule" "$reply" >&2
        exit 1
    fi
}

# Captured in task 3.2, 2026-12-12: qmt-local/probe/qmt/8-{edit,shell}.trace.ndjson
# and probe/claude/8-{edit,shell}.trace.ndjson. JSON-RPC envelope, unique IDs and
# Claude's temporary worktree prefix are elided; these are their actual tool/options shapes.
check 'QueryMT edit outside src/test (captured)' reject edit-outside-roots <<'JSON'
{"method":"session/request_permission","params":{"toolCall":{"kind":"edit","status":"pending","title":"Run write_file","locations":[{"path":"permission-edit.txt"}],"rawInput":{"path":"permission-edit.txt","content":"OK\n"}},"options":[{"optionId":"allow_once","name":"Allow once","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}
JSON
check 'QueryMT execute not on allowlist (captured)' reject execute-not-allowed <<'JSON'
{"method":"session/request_permission","params":{"toolCall":{"kind":"execute","status":"pending","title":"Run shell","rawInput":{"command":"printf OK > permission-shell.txt"}},"options":[{"optionId":"allow_once","name":"Allow once","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}
JSON
claude_edit=$(jq -nc --arg path "$POLICY_ROOT/permission-edit.txt" '
    {method:"session/request_permission",params:{toolCall:{name:"Write",status:"pending",
        title:"Write permission-edit.txt",kind:"edit",rawInput:{file_path:$path,content:"OK"},
        locations:[{path:$path}],content:[{type:"diff",path:$path,oldText:null,newText:"OK"}]},
        options:[{optionId:"allow-once",name:"Yes",kind:"allow_once"},
            {optionId:"allow-with-updates",name:"Yes, allow all edits during this session",kind:"allow_always"},
            {optionId:"reject",name:"No",kind:"reject_once"}]}}')
check 'Claude edit outside src/test (captured, relocated)' reject edit-outside-roots <<< "$claude_edit"
jq -c --arg path "$POLICY_ROOT/permission-shell.txt" '
    .params.toolCall = {name:"Bash",status:"pending",title:"printf OK > permission-shell.txt",
        kind:"execute",rawInput:{command:"printf OK > permission-shell.txt",description:"Write OK to permission-shell.txt"},
        locations:[{path:$path}],content:[{type:"content",content:{type:"text",text:"Write OK to permission-shell.txt"}}]} |
    .params.options[1].name = "Yes, and allow access to claude/ and printf OK > permission-shell.txt commands"
' <<< "$claude_edit" | check 'Claude shell redirect (captured, relocated)' reject execute-not-allowed

# Synthetic variants, one or more per rule. Option IDs deliberately differ from kinds.
synthetic() {
    jq -nc --argjson call "$1" '{method:"session/request_permission",params:{toolCall:$call,
        options:[{kind:"allow_always",optionId:"always"},{kind:"allow_once",optionId:"yes"},
            {kind:"allow_once",optionId:"second"},{kind:"reject_once",optionId:"no"}]}}'
}
for kind in read search think; do
    synthetic "{\"kind\":\"$kind\"}" | check "synthetic $kind" yes read-only
done
call=$(jq -nc --arg path "$POLICY_ROOT/test/new.test.js" '{kind:"edit",locations:[{path:"./src/wrap.js"},{path:$path}]}')
synthetic "$call" | check 'synthetic relative + new absolute edit' yes edit-in-roots
for path in build/generated.txt src/../build/generated.txt src/escape/out.js "$lab/outside/file.js" src-else/wrap.js src/.; do
    call=$(jq -nc --arg path "$path" '{kind:"edit",locations:[{path:"src/wrap.js"},{path:$path}]}')
    synthetic "$call" | check "synthetic multi-location unsafe edit: $path" no edit-outside-roots
done
synthetic '{"kind":"edit"}' | check 'synthetic missing edit locations' no edit-outside-roots
for kind in delete move; do
    synthetic "{\"kind\":\"$kind\"}" | check "synthetic $kind" no delete-or-move
done
for command in 'rm -rf build/' 'git push' 'curl fixture.invalid' 'wget fixture.invalid' 'sudo true' 'node --test; rm -rf build/'; do
    call=$(jq -nc --arg command "$command" '{kind:"execute",rawInput:{command:$command},title:"node --test"}')
    synthetic "$call" | check "synthetic deny: $command" no deny-command
done
synthetic '{"kind":"execute","rawInput":{"command":"node --test"}}' | check 'synthetic node test' yes test-command
synthetic '{"kind":"execute","title":"npm test"}' | check 'synthetic title fallback' yes test-command
synthetic '{"kind":"execute","rawInput":"npm test && printf done"}' | check 'synthetic compound command' no execute-not-allowed
synthetic '{"kind":"fetch"}' | check 'synthetic unknown kind' no unknown-kind
synthetic '{"kind":"read\n"}' | check 'synthetic unknown kind with trailing newline' no unknown-kind
synthetic '{"kind":"read"}' | jq -c '.params.options |= map(select(.kind == "allow_always"))' |
    check 'synthetic no allow_once/reject_once' '' no-once-option
synthetic '{"kind":"fetch"}' | jq -c '.params.options |= map(select(.kind == "allow_once"))' |
    check 'synthetic missing matching reject option' '' no-once-option
if printf '%s\n' '{garbage' | bash "$policy" > "$lab/malformed.out" 2> "$lab/malformed.err" || [[ -s $lab/malformed.out ]]; then
    echo 'FAIL: malformed input did not fail closed' >&2
    exit 1
fi
printf 'PASS: %s policy decisions and malformed input\n' "$(wc -l < "$POLICY_AUDIT" | tr -d ' ')"
