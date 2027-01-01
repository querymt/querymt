# External Providers

QueryMT connects to remote HTTP APIs and local HTTP services through plugins. See [Available Providers](available-providers.md#native-providers-local-inference) for native engines.

## Tested providers

| Provider | Setup | Remote model list | Chat | Streaming | Tool call and reply |
|---|---|---|---|---|---|
| [Anthropic](https://docs.anthropic.com/en/api/overview) | `anthropic`: `ANTHROPIC_API_KEY` or `qmt auth login anthropic` | Yes | Yes | Yes | Yes |
| [Codex](https://developers.openai.com/codex) | `codex`: `qmt auth login codex` | Not measured | Yes | Yes | Yes |
| [xAI](https://docs.x.ai/docs) | `xai`: `XAI_API_KEY` or `qmt auth login xai` | Not measured | Yes | Yes | Yes |

## OpenAI-compatible providers

See [OpenAI-compatible endpoints](available-providers.md#openai-compatible-endpoints) for setup.
Both servers use `Qwen/Qwen2.5-1.5B-Instruct` with a `/v1` API root.

| Provider | Setup | Remote model list | Chat | Streaming | Tool call and reply |
|---|---|---|---|---|---|
| llama.cpp `llama-server` b13865 | Q4_K_M GGUF, `--jinja` | Yes | Yes | Yes | Not measured |
| vLLM 0.11.2 | FP16, `--enable-auto-tool-choice --tool-call-parser hermes` | Yes | Not measured | Yes | Not measured |

## Available plugins (not tested)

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

## How to add a provider

`qmt compat` requires QueryMT 2.0.0 or later. You don't need to edit a config file. On first use, QueryMT may download model metadata, the provider catalog, and the signed plugin. The check sends requests that may incur charges.

For a named provider, use the key or login shown in the table. For example, to check xAI:

```sh
qmt compat -p xai --model grok-composer-2.5-fast
```

For an OpenAI-compatible server, replace the example URL and model. In Bash, enter a key for that endpoint at the hidden prompt. The subshell keeps the key out of shell history and command arguments and leaves your shell environment unchanged.

```bash
(
  IFS= read -rs -p 'Dedicated endpoint key: ' QMT_COMPAT_API_KEY || exit 1
  printf '\n' >&2
  export QMT_COMPAT_API_KEY
  qmt compat --base-url https://llm.example.com/v1 --model example-model
)
```

| Result | Meaning |
|---|---|
| Supported | The check saw the expected behavior. |
| Not supported | The provider or plugin reported that the feature was unavailable. |
| Not measured | The check could not determine support. |

In your pull request, paste the plain-text `qmt compat` results, including any checks marked **Not measured**. Remove secrets and say whether you are affiliated with the provider or a reseller.
