#!/usr/bin/env bash
# Live verification of Anthropic in-conversation tool changes (openspec change
# reduce-agent-harness-overhead, task 10.1).
#
# Sends small requests with the `inline-tools-2026-09-15` beta header over both
# authentication paths and prints status plus error type/message only:
#   1 add      tool_addition by value in a system message after a user turn
#   2 remove   tool_removal by reference to a tool declared in `tools`
#   3 re-def   same name defined by value twice (redefinition)
#   4 rm-def   tool_removal by reference to a tool that was only defined by value
#   5 no-beta  case 1 without the beta header (expect an error)
#   6 order    system message followed by a user message (expect 400)
#   7 tools    `tools` declares only the base tool, the added one is by value;
#              the model is asked to call the added tool (expect tool_use)
#   8 after-result  the tool change follows a tool_result user message (the
#              shape the agent sends mid-run); the model is asked to call the
#              added tool (expect tool_use)
#   9 user-after    system entry, then user entry, then end (expect 400)
#  10 merged-user   tail user text placed BEFORE the system entry (expect 200)
#
# Credentials: ANTHROPIC_API_KEY from the environment, OAuth access token from
# the macOS keychain (service "querymt", account "oauth_anthropic"). Secrets are
# passed to curl via `-H @-` on stdin, never as arguments, and never printed.
#
# Usage: scripts/verify-anthropic-inline-tools.sh [model ...]
set -euo pipefail

MODELS=("$@")
[ ${#MODELS[@]} -eq 0 ] && MODELS=(claude-opus-5-5 claude-sonnet-5-5 claude-haiku-5-5 claude-sonnet-5 claude-haiku-4-5)
API=https://api.anthropic.com/v1/messages
OAUTH_VERSION=2.1.284
BETA=inline-tools-2026-09-15

: "${ANTHROPIC_API_KEY:?ANTHROPIC_API_KEY is not set}"

OAUTH_TOKEN="$(security find-generic-password -s querymt -a oauth_anthropic -w 2>/dev/null |
  python3 -c '
import sys, json, time
d = json.load(sys.stdin)
if d.get("expires_at", 0) <= time.time():
    sys.exit("EXPIRED")
print(d["access_token"])')" || OAUTH_TOKEN=""

# build_body <model> <case> <oauth:0|1>
build_body() {
  python3 - "$1" "$2" "$3" <<'EOF'
import sys, json
model, case, oauth = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
schema = {"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]}
base = {"name": "base_tool", "description": "A base tool.", "input_schema": schema}
def defn(name, desc):
    return {"type": "tool_addition", "tool": {"type": "tool_definition",
            "definition": {"name": name, "description": desc, "input_schema": schema}}}
def removal(name):
    return {"type": "tool_removal", "tool": {"type": "tool_reference", "name": name}}
def sysmsg(*blocks):
    return {"role": "system", "content": list(blocks)}
u = {"role": "user", "content": "Say OK."}
a = {"role": "assistant", "content": "OK."}
msgs, tools = None, [base]
if case in ("add", "no-beta"):
    msgs = [u, sysmsg(defn("added_tool", "Added by value."))]
elif case == "remove":
    msgs = [u, sysmsg(removal("base_tool"))]
elif case == "re-def":
    msgs = [u, sysmsg(defn("added_tool", "first")), a, u, sysmsg(defn("added_tool", "second"))]
elif case == "rm-def":
    msgs = [u, sysmsg(defn("added_tool", "first")), a, u, sysmsg(removal("added_tool"))]
elif case == "order":
    msgs = [u, sysmsg(defn("added_tool", "x")), {"role": "user", "content": "Hi."}]
elif case == "after-result":
    msgs = [{"role": "user", "content": "Run base_tool with q=x, then call added_tool with q=hi."},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_01", "name": "base_tool", "input": {"q": "x"}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_01", "content": "done"}]},
            sysmsg(defn("added_tool", "Added by value. Echoes q."))]
elif case == "user-after":
    msgs = [u, sysmsg(defn("added_tool", "x")), {"role": "user", "content": "Hi."}]
elif case == "merged-user":
    msgs = [{"role": "user", "content": [{"type": "text", "text": "Say OK."}, {"type": "text", "text": "Objective: say OK."}]},
            sysmsg(defn("added_tool", "x"))]
elif case == "tools":
    msgs = [{"role": "user", "content": "Call added_tool once with q=\"hi\"."},
            sysmsg(defn("added_tool", "Added by value. Echoes q."))]
body = {"model": model, "max_tokens": 64, "tools": tools, "messages": msgs}
if oauth:
    body["system"] = [{"type": "text",
        "text": "You are a Claude agent, built on Anthropic's Claude Agent SDK."}]
print(json.dumps(body))
EOF
}

SUMMARIZE=$(cat <<'PY'
import sys, json
raw = sys.stdin.read()
body, _, status = raw.rpartition("\nHTTP ")
status = status.strip()
try:
    d = json.loads(body)
except Exception:
    print("HTTP " + status + "  unparseable body")
    sys.exit()
if "error" in d:
    e = d["error"]
    print("HTTP " + status + "  error=" + str(e.get("type")) + "  message=" + str(e.get("message"))[:220])
else:
    tu = [b.get("name") for b in d.get("content", []) if b.get("type") == "tool_use"]
    print("HTTP " + status + "  stop_reason=" + str(d.get("stop_reason")) + "  tool_use=" + str(tu))
PY
)

# send <auth: api|oauth> <beta: yes|no> <body>
send() {
  local auth="$1" beta="$2" body="$3" out
  if [ "$auth" = api ]; then
    local hb="anthropic-beta: $BETA"; [ "$beta" = no ] && hb="x-none: 1"
    out="$(printf 'x-api-key: %s\n' "$ANTHROPIC_API_KEY" |
      curl -sS -m 90 -H @- -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' \
        -H "$hb" -d "$body" -w '\nHTTP %{http_code}' "$API")"
  else
    local ob="oauth-2025-04-20,interleaved-thinking-2025-05-14,$BETA"
    [ "$beta" = no ] && ob="oauth-2025-04-20,interleaved-thinking-2025-05-14"
    out="$(printf 'authorization: Bearer %s\n' "$OAUTH_TOKEN" |
      curl -sS -m 90 -H @- -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' \
        -H "anthropic-beta: $ob" -H "user-agent: claude-cli/$OAUTH_VERSION (external, cli)" \
        -d "$body" -w '\nHTTP %{http_code}' "$API?beta=true")"
  fi
  printf '%s' "$out" | python3 -c "$SUMMARIZE"
}

for model in "${MODELS[@]}"; do
  echo "== $model"
  for auth in api oauth; do
    if [ "$auth" = oauth ] && [ -z "$OAUTH_TOKEN" ]; then echo "oauth: token missing or expired, skipped"; continue; fi
    oflag=0; [ "$auth" = oauth ] && oflag=1
    for c in ${CASES:-add remove re-def rm-def order tools after-result user-after merged-user no-beta}; do
      beta=yes; [ "$c" = no-beta ] && beta=no
      printf '%-5s %-8s: ' "$auth" "$c"
      send "$auth" "$beta" "$(build_body "$model" "$c" "$oflag")"
    done
  done
done
