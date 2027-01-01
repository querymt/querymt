# External Providers

QueryMT talks to remote HTTP APIs and local HTTP services through plugins. Native in-process engines are on [Available Providers](available-providers.md#native-providers-local-inference).

## Live results

These checks ran on 2027-01-01 UTC with `qmt compat` in a QueryMT **2.0.0 development build** (`d9c1a05`), by an agent on behalf of [@zatevakhin](https://github.com/zatevakhin). Each result applies to the tested model and setup, not the provider's full catalog or a released version of QueryMT.

| Provider | Setup | Remote model list | Chat | Streaming | Tool then answer |
|---|---|---|---|---|---|
| [Anthropic](https://docs.anthropic.com/en/api/overview) ([evidence](https://github.com/querymt/querymt/pull/1508)) | `anthropic`: `ANTHROPIC_API_KEY` or `qmt auth login anthropic` | Yes (16 models) | Yes | Yes | Yes |
| [Codex](https://developers.openai.com/codex) ([evidence](https://github.com/querymt/querymt/pull/1508)) | `codex`: `qmt auth login codex` | Not measured (from QueryMT's own catalog) | Yes | Yes | Yes |
| [xAI](https://docs.x.ai/docs) ([evidence](https://github.com/querymt/querymt/pull/1508)) | `xai`: `XAI_API_KEY` or `qmt auth login xai` | Not measured (model not in the provider's remote list) | Yes | Yes | Yes |

Anthropic's `claude-haiku-4-5-20251001` passed 4 of 4 checks and streamed 4 pieces of assistant text. Codex's `gpt-5.6-luna` and xAI's `grok-composer-2.5-fast` each passed 3 of 4 checks and streamed 12 pieces. All three returned a chat reply and used the built-in test tool's result in a final answer. The xAI plugin can add the model locally, but the model-list check requires its ID in the provider response.

## Plugin available, not tested yet

These plugins are available in QueryMT. No live result is posted here for them.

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

Start with a QueryMT **2.0.0 development build that contains `qmt compat`** (see the [command draft](https://github.com/querymt/querymt/pull/1511)). Released QueryMT 1.1.0 does not have this command. No config file needs to be edited. On first use, QueryMT may refresh model metadata from models.dev and fetch the official provider catalog and selected signed plugin. A few short requests may incur charges.

For a named provider, use its normal key or login. For example, with xAI set up as shown above:

```sh
qmt compat -p xai --model grok-composer-2.5-fast
```

For an OpenAI-compatible server, replace the example URL and model below. In Bash, enter the dedicated endpoint key at the hidden prompt. The subshell keeps the key out of shell history and command arguments and does not leave it set in your shell.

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
| Supported | The check observed the expected behavior. |
| Not supported | The provider or plugin reported that the operation was unavailable. |
| Not measured | The run did not establish a result. A catalog match is not a remote model listing, and a single text chunk is not proof of incremental streaming. |

In your pull request, paste the redacted plain-text `qmt compat` results, including any checks marked **Not measured**. Link to the public evidence from the table row, and say whether you are affiliated with the provider or a reseller.
