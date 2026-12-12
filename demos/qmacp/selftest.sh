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
