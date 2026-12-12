#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=demos/qmacp/lib.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/lib.sh"
init_demo selftest

# Record a stand-in from a disposable checkout, not a live demo.
need asciinema
recorder=$LAB/recorder/demos/qmacp
mkdir -p -- "$recorder/stand-in"
cp -- "$DEMO_ROOT/record.sh" "$recorder/record.sh"
cat > "$recorder/stand-in/run.sh" <<'SH'
#!/usr/bin/env bash
printf 'one\ntwo\nthree\n'
exit 3
SH
chmod +x "$recorder/stand-in/run.sh"
record_exit=0
TERM=xterm QMACP_DEMO_OUT="$RUN_OUT" timeout -k 2 10 bash "$recorder/record.sh" stand-in \
    </dev/null > "$RUN_OUT/record.log" 2>&1 || record_exit=$?
[[ $record_exit == 3 ]] || fail "stand-in recorder did not propagate exit 3 (got $record_exit)"
head -n 1 "$RUN_OUT/stand-in.cast" | jq -e '
    .version == 3 and .env == {TERM: "xterm"} and
    (.command | type == "string" and (test("(^|[^[:alnum:]_./-])/") | not))' >/dev/null ||
    fail 'cast header contains an unexpected environment or absolute command path'

while IFS= read -r -d '' script; do
    bash -n "$script"
    if command -v shellcheck >/dev/null; then
        (cd -- "$REPO" && shellcheck -x "$script")
    fi
done < <(find "$DEMO_ROOT" -name '*.sh' -type f -print0)
bash "$DEMO_ROOT/03-firewall/policy.test.sh"
node --test "$DEMO_ROOT/04-wireshark/tape2script.test.mjs"
qmacp --ext "$DEMO_ROOT/06-dialect/adapters.toml" ext list --offline |
    jq -e '(.skipped == []) and
        ([.commands[] | select(.namespace == "adapters") | .name] | sort) == ["session poll", "session read"]' >/dev/null

"$DEMO_ROOT/fixture.sh" "$LAB/fixture-a"
"$DEMO_ROOT/fixture.sh" "$LAB/fixture-b"
cd -- "$LAB/fixture-a"
[[ $(git rev-list --count HEAD) == 1 && -z $(git status --porcelain) ]]
[[ $(git rev-parse HEAD) == "$(git -C "$LAB/fixture-b" rev-parse HEAD)" ]]
export npm_config_cache="$LAB/cache/npm" npm_config_update_notifier=false
if npm test -- --test-reporter=tap > "$RUN_OUT/fixture-failing.log" 2>&1; then
    fail 'fixture was unexpectedly green'
fi
grep -Eq '^# fail 1$' "$RUN_OUT/fixture-failing.log"
git apply <<'PATCH'
diff --git a/src/wrap.js b/src/wrap.js
--- a/src/wrap.js
+++ b/src/wrap.js
@@ -1,7 +1,8 @@
 export function wrap(text, width) {
   const lines = [];
   let line = '';
-  for (const word of text.match(/\S+/g) ?? []) {
+  const words = (text.match(/\S+/g) ?? []).flatMap(word => Array.from({length: Math.ceil(word.length / width)}, (_, i) => word.slice(i * width, (i + 1) * width)));
+  for (const word of words) {
     if (line && line.length + 1 + word.length > width) {
       lines.push(line);
       line = '';
PATCH
npm test > "$RUN_OUT/fixture-passing.log" 2>&1

timeout -k 2 10 qmacp --agent @mock caps | tee "$RUN_OUT/caps.json" | jq -e '.querymt == null' >/dev/null
timeout -k 2 10 qmacp --quiet --agent @mock prompt --new --cwd "$PWD" 'Reply OK' |
    tee "$RUN_OUT/prompt.ndjson" | events | tee "$RUN_OUT/events.txt"
grep -Fxq 'assistant: OK' "$RUN_OUT/events.txt" || fail 'events did not join the mock answer'
grep -Fxq 'done: endTurn [prompt_returned]' "$RUN_OUT/events.txt" || fail 'events did not show prompt completion'

# A slow mock worker makes registration observable before the callback arrives.
state=$LAB/relay
WT=$LAB/worktrees/conductor
mkdir -p -- "$state"/{callbacks,briefs,logs,results,config} "$WT"
cp -- "$DEMO_ROOT/02-relay/relay.sh" "$WT/relay.sh"
sed '/method = "session\/prompt"/a\
delay_ms = 1500
' "$DEMO_ROOT/mock.toml" > "$LAB/planner.toml"
cat > "$LAB/conductor.toml" <<'TOML'
version = 1
[initialize]
protocolVersion = 1
agentCapabilities = { loadSession = true }
[[rule]]
method = "session/new"
result = { sessionId = "s1" }
[[rule]]
method = "session/load"
match = { "/sessionId" = "s1" }
result = {}
[[rule]]
method = "session/prompt"
match = { "/sessionId" = "s1" }
result = { stopReason = "end_turn" }
TOML
qmacp --trace "$RUN_OUT/conductor.ndjson" serve --script "$LAB/conductor.toml" --listen ws://localhost:0 \
    </dev/null > "$RUN_OUT/relay-serve.stdout" 2> "$RUN_OUT/relay-serve.stderr" &
CHILDREN+=("$!")
url=''
for ((i=0; i<50; i++)); do
    url=$(sed -n 's/^listening \(ws:\/\/[^ ]*\).*$/\1/p' "$RUN_OUT/relay-serve.stderr")
    [[ -z $url ]] || break
    sleep 0.1
done
[[ -n $url ]] || fail 'mock conductor did not listen'
export QMACP_CONFIG_DIR=$state/config
{
    printf 'version = 1\n[agent.qmt]\naddress = "%s"\n[agent.mock]\naddress = ' "$url"
    stdio_address "$QMACP_BIN" serve --script "$LAB/planner.toml"
} > "$QMACP_CONFIG_DIR/config.toml"
S=$(timeout -k 2 10 qmacp --quiet --agent @qmt new --cwd "$WT" | jq -er 'select(.sessionId == "s1").sessionId')
{
    printf 'RELAY_CONDUCTOR_WT=%q\nRELAY_IMPLEMENTER_WT=%q\nRELAY_CONDUCTOR=%q\n' "$WT" "$WT" "$S"
    printf 'RELAY_DEADLINE=%s\nRELAY_TIMEOUT=10\n' "$(($(date +%s) + 15))"
} > "$state/env"
printf 'Reply OK\n' > "$WT/brief.md"
cd -- "$WT"
if ! RELAY_PLANNER=mock timeout -k 2 2 bash ./relay.sh dispatch planner brief.md > "$RUN_OUT/relay-dispatch.json"; then
    fail 'mock planner dispatch did not return within two seconds'
fi
id=$(jq -er .callbackId "$RUN_OUT/relay-dispatch.json")
receipt=$state/callbacks/$id.json
jq -e '.status == "registered"' "$receipt" >/dev/null
for ((i=0; i<100; i++)); do
    status=$(jq -er .status "$receipt")
    [[ $status == registered ]] || break
    sleep 0.1
done
[[ $status == delivered ]] || fail 'mock planner callback not delivered'
jq -es '[.[] | select(.dir == "in" and .frame.method == "session/prompt")] as $prompts |
    select(($prompts | length) == 1) | $prompts[0].n as $connection |
    [.[] | select(.n == $connection and .dir == "in" and (.frame.method | IN("session/load", "session/prompt"))) | .frame] |
    length == 2 and .[0].method == "session/load" and .[1].method == "session/prompt" and
    all(.[]; .params.sessionId == "s1") and
    (.[1].params.prompt[0].text | startswith("---\ntype: qmacp_callback\n"))' \
    "$RUN_OUT/conductor.ndjson" >/dev/null || fail 'mock conductor did not receive load then callback prompt'
say 'Mock relay: registered, then delivered; load and callback prompt verified'
