# External Providers

QueryMT talks to remote HTTP APIs and local HTTP services through plugins. Native in-process engines are on [Available Providers](available-providers.md#native-providers-local-inference).

| Provider | Setup | Models | Chat | Stream | Tool + final |
|---|---|---|---|---|---|
| [Anthropic](https://docs.anthropic.com/en/api/overview) ([evidence](https://github.com/querymt/querymt/pull/1508)) | `anthropic`. `ANTHROPIC_API_KEY` or `qmt auth login anthropic`. | Catalog | Yes | Yes | Yes |
| [Codex](https://developers.openai.com/codex) ([evidence](https://github.com/querymt/querymt/pull/1508)) | `codex`. `qmt auth login codex`. | Catalog | Yes | Yes | Yes |
| [xAI](https://docs.x.ai/docs) ([evidence](https://github.com/querymt/querymt/pull/1508)) | `xai`. `XAI_API_KEY` or `qmt auth login xai`. | Catalog | Yes | Yes | Yes |

## Plugin available, not tested yet

QueryMT ships these plugins. We have not posted a live QueryMT check.

| Provider | Setup |
|---|---|
| [Alibaba Cloud](https://www.alibabacloud.com/help/en/model-studio/qwen-api-via-openai-chat-completions) | `alibaba`. `ALIBABA_API_KEY`. |
| [DeepSeek](https://api-docs.deepseek.com/) | `deepseek`. `DEEPSEEK_API_KEY`. |
| [Google](https://ai.google.dev/gemini-api/docs) | `google`. `GEMINI_API_KEY`. |
| [Groq](https://console.groq.com/docs/overview) | `groq`. `GROQ_API_KEY`. |
| [Kimi Code](https://www.kimi.com/code/docs/en/kimi-code-cli/guides/getting-started.html) | `kimi-code`. `qmt auth login kimi-code`. |
| [Mistral](https://docs.mistral.ai/api/) | `mistral`. `MISTRAL_API_KEY`. |
| [Moonshot](https://platform.kimi.ai/docs) | `moonshot`. `MOONSHOT_API_KEY`. |
| [Ollama](https://docs.ollama.com/api/introduction) | `ollama`. Optional `OLLAMA_API_KEY`. |
| [OpenAI](https://platform.openai.com/docs/api-reference) | `openai`. `OPENAI_API_KEY`. |
| [OpenRouter](https://openrouter.ai/docs/quickstart) | `openrouter`. `OPENROUTER_API_KEY`. |
| [Z.AI](https://docs.z.ai/api-reference/introduction) | `zai`. `ZAI_API_KEY`. |

## Notes

Checked 2026-12-31 with QueryMT **2.0.0** (`c4a804320`) via `qmtcode`, by an agent on behalf of [@zatevakhin](https://github.com/zatevakhin). Other checks may use `qmt` or `qmtcode`; name the binary.

| Label | Meaning |
|---|---|
| **Yes** | A posted QueryMT run completed that check |
| **Plugin available, not tested yet** | QueryMT ships the plugin; no live result is posted here |
| **Not tested** | That check was not run, or a single piece of text is not proof of incremental output |

**Models** in the table is the catalog QueryMT showed, not a verified remote `/models` call. Codex's catalog is static in the plugin.

**Stream** means more than one piece of assistant text that concatenates to the final reply. Anthropic `claude-haiku-4-5-20251001`: 9 pieces on `Count from one to forty in English words, one number per line.` xAI `grok-composer-2.5-fast`: 8 pieces on that same prompt. Codex `gpt-5.6-luna`: 2 pieces on an earlier chat (not that count prompt). A one-piece reply is not a fail and is not proof of incremental output.

**Tool** means a tool ran and the later answer used that result.

Partial results stay visible.

- Codex host: `https://chatgpt.com/backend-api/codex/` (no API-key env name).
- Kimi Code host: `https://api.kimi.com/coding/v1/`. Incremental output needs `stream = true` in config or `-o stream=true`.
- Ollama uses `/api/chat` (not OpenAI `/v1`). Host `OLLAMA_HOST` or `base_url`, default `http://localhost:11434`.
- Z.AI default `https://api.z.ai/api/paas/v4/`. Coding host `https://api.z.ai/api/coding/paas/v4/` is a custom `base_url` and needs its own `api_key`.
- OpenAI optional `api_mode = "responses"`: [LLM Providers](providers.md#openai-responses-api-opt-in).
- `qmt` has no `--stream` flag. When the plugin supports streaming, `qmt` prints the reply as it arrives.

Do not add a custom host that reuses the `openai` plugin until the four QueryMT checks below are posted. None are posted yet.

## How to add a provider

You need `qmt` and `python3` on `PATH`. Posted QueryMT evidence is required before a new table row. In the pull request, say whether you work for the provider or a reseller. Link redacted public evidence. Curl-only transcripts are not evidence. Do not add scripts to this repository.

Work in an empty directory. Put **one** plugin in `providers.toml`. The config `name` is what you pass to `-p`; it does not have to be `openai`. Give every custom `base_url` its **own** `api_key` placeholder. The commands below use `example-llm` and `example-model`; replace both consistently for a real endpoint.

### 1. Version

```sh
qmt --version
```

Record the printed version.

### 2. One-provider config

Save `providers.toml`:

```toml
[[providers]]
name = "example-llm"
path = "oci://ghcr.io/querymt/openai:stable"

[providers.config]
api_key = "example-llm-api-key"
model = "example-model"
base_url = "https://llm.example.com/v1/"
```

### 3. Isolated config dir (tool allow-list)

```sh
export QMT_CONFIG_DIR="$PWD"
```

Save `tools-policy.toml` in that directory so only the probe tool may run without a prompt:

```toml
[tools.probe]
echo_token = "allow"
```

Without this file, `qmt` asks `[y]es` / `[n]o` / `[r]eason` before each tool.

### 4. Probe MCP server

Save `probe-mcp.toml`:

```toml
[[mcp]]
name = "probe"
protocol = "stdio"
command = "python3"
args = ["probe_echo.py"]
```

Save `probe_echo.py` (newline-delimited JSON-RPC on stdio):

??? note "probe_echo.py"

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

### 5. Model list

```sh
qmt --provider-config ./providers.toml models
```

Pass: the config name as prefix, then `name/model` lines, for example:

```
example-llm:
  - example-llm/example-model
```

Fail: `error listing models:` or `(no models returned)`. If the ids are a built-in catalog, say so. `qmt models` lists every loaded plugin (no `-p`). The printed prefix is the config `name`.

### 6. Chat

```sh
qmt --provider-config ./providers.toml -p example-llm --model example-model "Reply with the single word pong."
```

Pass: an assistant reply.

### 7. Stream

Use this longer prompt; a one-word reply does not show incremental output:

```sh
qmt --provider-config ./providers.toml -p example-llm --model example-model "Count from one to forty in English words, one number per line."
```

Pass: the reply grows on screen as it arrives. If the whole reply appears at once, mark streaming **Not tested**; that alone does not show that streaming failed.

### 8. Tool then final answer

```sh
qmt --provider-config ./providers.toml -p example-llm --model example-model --mcp-config ./probe-mcp.toml "Call the echo_token tool. After you receive the tool result, reply with exactly that token and no other words."
```

Pass: the tool runs, then the later assistant message contains `QMT-PROBE-7f3a`.

### 9. What to post

Redact secrets. Include: endpoint without keys; config `name` and `-p` value; model; UTC date; `qmt --version` or `qmtcode` version; public tester handle; each check as Yes / Not tested / fail; for tools, the token and the final answer; a public evidence link. Affiliation in the pull request.

Template row (placeholders only — not a result). Six columns, matching the tested table:

```markdown
| [Example LLM](https://docs.example.com/api) ([evidence](https://github.com/querymt/querymt/pull/NNNN)) | `openai` plugin as `example-llm`; `base_url` `https://llm.example.com/v1/`; `api_key` `example-llm-api-key` | Catalog | Yes | Yes | Yes |
```

Fill in below the row, not as extra columns: date, QueryMT version, git revision, model id, tester handle, `qmt` or `qmtcode`, whether models were catalog or remote, stream piece count, and the tool token in the final answer.
