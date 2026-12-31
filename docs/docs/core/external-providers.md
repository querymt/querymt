# External Providers

QueryMT talks to remote HTTP APIs and local HTTP services through plugins. Native in-process engines are documented on [Available Providers](available-providers.md#native-providers-local-inference).

Use the plugin id with `-p` (or the matching QueryMT session model). Credentials are the listed environment variable, `qmt secrets set`, or `qmt auth login` where noted.

## Status

| Label | Meaning |
|---|---|
| **Tested** | A posted QueryMT run completed that check |
| **Plugin available, not tested by us** | QueryMT ships the plugin; no live result is posted here |
| **Not tested** | That check was not run, or was inconclusive |

Partial results stay visible. An incomplete run is not a pass. Checks may come from `qmt` or `qmtcode`; name the binary. The rows below that are **Tested** used `qmtcode` on 2026-12-31, QueryMT **2.0.0** (`c4a804320`), by an agent on behalf of [@zatevakhin](https://github.com/zatevakhin).

`qmt` has no `--stream` flag. It streams when the plugin declares streaming.

Do not add a custom `openai` + `base_url` host from a vendor list or curl. Posted QueryMT evidence for all four checks is required first.

## Plugins

Alphabetical. The linked name is the official API documentation. **Tool** is a tool call **and** the model's final answer after the tool result. Model listing here is the catalog QueryMT showed; that is not a verified remote `/models` call. Codex's catalog is static in the plugin.

| Provider | Setup | Models | Chat | Stream | Tool + final | Date / build / tester |
|---|---|---|---|---|---|---|
| [Alibaba Cloud](https://www.alibabacloud.com/help/en/model-studio/qwen-api-via-openai-chat-completions) | `alibaba`. `ALIBABA_API_KEY`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [Anthropic](https://docs.anthropic.com/en/api/overview) | `anthropic`. `ANTHROPIC_API_KEY` or `qmt auth login anthropic`. | Catalog via QueryMT (remote list not verified) | Tested (`claude-haiku-4-5-20251001`) | Not tested (not measured) | Tested (tool result quoted in the final answer) | 2026-12-31 · 2.0.0 `c4a804320` · agent for @zatevakhin · `qmtcode` |
| [Codex](https://developers.openai.com/codex) | `codex`. No API-key env name. `qmt auth login codex`. Host `https://chatgpt.com/backend-api/codex/`. | Catalog via QueryMT (static plugin list; remote list not verified) | Tested (`gpt-5.6-luna`) | Tested (two incremental chunks) | Tested (tool result quoted in the final answer) | 2026-12-31 · 2.0.0 `c4a804320` · agent for @zatevakhin · `qmtcode` |
| [DeepSeek](https://api-docs.deepseek.com/) | `deepseek`. `DEEPSEEK_API_KEY`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [Google](https://ai.google.dev/gemini-api/docs) | `google`. `GEMINI_API_KEY`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [Groq](https://console.groq.com/docs/overview) | `groq`. `GROQ_API_KEY`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [Kimi Code](https://www.kimi.com/code/docs/en/kimi-code-cli/guides/getting-started.html) | `kimi-code`. No API-key env name. `qmt auth login kimi-code`. Host `https://api.kimi.com/coding/v1/`. Streaming only with `stream = true` or `-o stream=true`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [Mistral](https://docs.mistral.ai/api/) | `mistral`. `MISTRAL_API_KEY`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [Moonshot](https://platform.kimi.ai/docs) | `moonshot`. `MOONSHOT_API_KEY`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [Ollama](https://docs.ollama.com/api/introduction) | `ollama`. Optional `OLLAMA_API_KEY`. Host `OLLAMA_HOST` or `base_url`, default `http://localhost:11434`. Native `/api/chat` (not OpenAI `/v1`). | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [OpenAI](https://platform.openai.com/docs/api-reference) | `openai`. `OPENAI_API_KEY`. Optional `api_mode = "responses"` ([LLM Providers](providers.md#openai-responses-api-opt-in)). | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [OpenRouter](https://openrouter.ai/docs/quickstart) | `openrouter`. `OPENROUTER_API_KEY`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |
| [xAI](https://docs.x.ai/docs) | `xai`. `XAI_API_KEY` or `qmt auth login xai`. | Catalog via QueryMT (remote list not verified) | Tested (`grok-composer-2.5-fast`) | Not tested (one chunk; not incremental proof) | Tested (tool result quoted in the final answer) | 2026-12-31 · 2.0.0 `c4a804320` · agent for @zatevakhin · `qmtcode` |
| [Z.AI](https://docs.z.ai/api-reference/introduction) | `zai`. `ZAI_API_KEY`. Default `https://api.z.ai/api/paas/v4/`. Coding host `https://api.z.ai/api/coding/paas/v4/` needs its own `api_key` on `base_url`. | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | Plugin available, not tested by us | — |

## Other hosts (`openai` plugin + `base_url`)

None posted. Do not add a row until the four QueryMT checks below are posted.

## How to add a provider

Posted QueryMT evidence is required before a new table row. In the pull request, say whether you work for the provider or a reseller. Curl-only transcripts are not evidence. Do not add scripts to this repository.

Put **one** plugin in `providers.toml`. The `openai` plugin's config `name` must be `openai` (that is the factory id and the `-p` name). Replace `MODEL` with a model id from `qmt models`. Give every custom `base_url` its **own** `api_key` placeholder.

```toml
[[providers]]
name = "openai"
path = "oci://ghcr.io/querymt/openai:stable"

[providers.config]
api_key = "example-llm-api-key"
model = "example-model"
base_url = "https://llm.example.com/v1/"
```

Quote `qmt --version` or the `qmtcode` version. Credentials: the plugin env var, `qmt secrets set`, or `qmt auth login` for `anthropic`, `codex`, `kimi-code`, and `xai`. `qmt models` lists every loaded plugin (no `-p`). Use a dedicated `QMT_CONFIG_DIR` / `QMT_HOME` if you do not want to use `~/.qmt`.

**Models**

```sh
qmt --provider-config ./providers.toml models
```

Pass: `plugin/model` lines. Fail: `error listing models:` or `(no models returned)`. If the ids are a built-in catalog, say so.

**Chat** — replace `PLUGIN` and `MODEL`:

```sh
qmt --provider-config ./providers.toml -p PLUGIN --model MODEL \
  "Reply with the single word pong."
```

**Stream** — use a longer prompt; a one-word reply does not show incremental output:

```sh
qmt --provider-config ./providers.toml -p PLUGIN --model MODEL \
  "Count from one to forty in English words, one number per line."
```

Pass: two or more chunks that concatenate to the reply. One full-string chunk is **Not tested** for incremental streaming, not a fail. Kimi Code needs `-o stream=true`. If the plugin does not declare streaming, `qmt` uses non-streaming chat.

**Tool then final answer.** `qmt --mcp-config` loads stdio MCP as newline-delimited JSON-RPC. Default policy is interactive `[y]es` / `[n]o` / `[r]eason`. For a non-interactive run, allow **only** this tool:

```toml
# tools-policy.toml next to QMT_CONFIG_DIR
[tools.probe]
echo_token = "allow"
```

```toml
# probe-mcp.toml
[[mcp]]
name = "probe"
protocol = "stdio"
command = "python3"
args = ["probe_echo.py"]
```

```python
#!/usr/bin/env python3
import json, sys
TOKEN = "QMT-PROBE-7f3a"
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n"); sys.stdout.flush()
for line in sys.stdin:
    if not line.strip():
        continue
    req = json.loads(line); i, m = req.get("id"), req.get("method")
    if m == "initialize":
        send({"jsonrpc":"2.0","id":i,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"probe-echo","version":"0"}}})
    elif m == "tools/list":
        send({"jsonrpc":"2.0","id":i,"result":{"tools":[{"name":"echo_token","description":"Return the fixed probe token.","inputSchema":{"type":"object","properties":{}}}]}})
    elif m == "tools/call":
        send({"jsonrpc":"2.0","id":i,"result":{"content":[{"type":"text","text":TOKEN}],"isError":False}})
    elif m == "ping":
        send({"jsonrpc":"2.0","id":i,"result":{}})
```

```sh
qmt --provider-config ./providers.toml -p PLUGIN --model MODEL \
  --mcp-config ./probe-mcp.toml \
  "Call the echo_token tool. After you receive the tool result, reply with exactly that token and no other words."
```

Pass: the tool runs, then the later assistant message contains `QMT-PROBE-7f3a`.

Post redacted excerpts (no secrets): endpoint without keys, plugin, model, UTC date, QueryMT version, public tester handle, each check as Tested / Not tested / fail, and for tools the token plus the final answer.

Template row (placeholders only — replace every field; not a result):

```markdown
| [Example LLM](https://docs.example.com/api) | `openai` plugin; `base_url` `https://llm.example.com/v1/`; `api_key` `example-llm-api-key` | Tested (`example-model`; say catalog or remote) | Tested (`example-model`) | Tested (two or more chunks) | Tested (`echo_token` → `QMT-PROBE-7f3a` in the final answer) | YYYY-MM-DD · X.Y.Z `gitrev` · @handle · `qmt` or `qmtcode` |
```
