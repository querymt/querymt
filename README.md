<h1 align="center">
  <img alt="" src="crates/querymt-gpui/packaging/icons/128x128@2x.png" width="56" height="56"><br>
  QueryMT
</h1>

<p align="center">
  <strong>Your agents. Your models. Your machines.</strong>
</p>
<p align="center">
  <a href="https://github.com/querymt/querymt/releases/latest"><strong>Download Desktop</strong></a> &nbsp;&middot;&nbsp;
  <a href="https://docs.query.mt">Documentation</a> &nbsp;&middot;&nbsp;
  <a href="https://query.mt">Website</a> &nbsp;&middot;&nbsp;
  <a href="https://discord.gg/vArq2xssXt">Discord</a> &nbsp;&middot;&nbsp;
  <a href="https://x.com/querymt">X</a>
</p>

QueryMT is an open-source workspace for coding agents. Ask an agent to trace a bug,
watch it run tests, and review the diff before you accept a change.
Switch between local and cloud models in the same session,
or give a coding agent and a reviewer different models for the same task.

<p align="center">
  <img alt="QueryMT Desktop: asked why the login test fails, the agent works through four tool calls, fixes src/auth.rs and runs the test" src="https://store.query.mt/demos/readme-ask/readme-ask.0c8c96e609af.gif" width="960">
</p>

## Start a session

Choose how to open QueryMT:

- **Desktop:** [Download QueryMT Desktop](https://github.com/querymt/querymt/releases/latest) for macOS, Windows or Linux. The app includes `qmtcode`, so you can get started without a terminal.
- **Browser:** [Download `qmtcode`](https://github.com/querymt/querymt/releases/latest), run `qmtcode --dashboard` and open the local address it prints.

In either interface, sign in during setup or go to **Settings > Providers**.
You can use Codex, Claude Code (Anthropic), xAI or Kimi Code, add an API key
for another [provider](docs/docs/core/available-providers.md), or run a local
model with Ollama or llama.cpp.
For an OpenAI-compatible endpoint, reuse the `openai` plugin under a custom
name in `providers.toml` and set `base_url` to the provider's API URL.

Choose a model and a project folder, then try a question you can check against the code:

> Pick a test that covers a user-facing feature. Trace it to the implementation,
> show me the files involved, and tell me how to run just that test.

## Go further

**Give the next task to a team.** The [Coder Team profile](crates/agent/examples/confs/coder_team.toml)
lets an explorer read the code while a coder works in a separate [Git worktree](docs/docs/agent/worktrees.md).
A reviewer takes over that checkout, runs the checks and reports back. You decide
whether to bring the changes into your branch.

**Use the GPU on another machine.** Run a model on your workstation and use it
from your laptop. With [QueryMT Mesh](docs/docs/agent/mesh.md), a trusted peer can
share a model provider without moving the project off your laptop.

**Reuse your setup.** Save the model, tools and instructions for a task in
a [TOML profile](docs/docs/agent/profiles.md). For example, give a reviewer read-only
tools and a coding agent the tools it needs to edit files and run tests.

## From the terminal

Install the command-line tools on Linux or macOS:

```sh
curl -fsSL https://query.mt/install.sh | sh
```

On Windows, run `irm https://query.mt/install.ps1 | iex` in PowerShell.
On Linux with Nix, try `nix run github:querymt/querymt#qmtcode -- --help`
or use the [NixOS and Home Manager module](nix/modules/qmtcode.nix).
Nightly and stable releases are cached on Cachix for Linux (x86_64, aarch64)
and Apple Silicon: run `cachix use querymt` once, and
`nix profile install github:querymt/querymt/nightly#qmtcode` (or a release tag
such as `v0.6.0`) downloads it instead of compiling.

Use `qmt auth login <provider>` to sign in from the CLI.
For example, `qmt auth login anthropic` signs you in to Claude. The
[release downloads](https://github.com/querymt/querymt/releases/latest) include
these standalone tools:

| Task | Tool |
| --- | --- |
| Send a prompt directly to a model | [`qmt`](docs/docs/cli/index.md) |
| Run an agent for a browser or editor | [`qmtcode`](crates/agent/examples/qmtcode.rs) |
| Let one agent control others from the command line via the Agent Client Protocol (ACP) | [`qmacp`](crates/qmacp/README.md) |
| Let an MCP client control a running QueryMT agent | [`qmcp`](crates/qmcp/README.md) |

You can also script these workflows with `qmacp`. It works with other agents,
such as Claude Code or Codex CLI, through their ACP adapters.

## Build with QueryMT

<details>
<summary>Rust quick start: send a prompt with the OpenAI plugin</summary>

Add these dependencies to `Cargo.toml`:

```toml
[dependencies]
querymt = { git = "https://github.com/querymt/querymt", tag = "v1.0.0" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Set `OPENAI_API_KEY` and create `providers.toml` in your project root:

```toml
[[providers]]
name = "openai"
path = "oci://ghcr.io/querymt/openai:stable"
```

Use the plugin in `src/main.rs` and run `cargo run`:

```rust
use querymt::chat::{ChatCall, ChatMessage};
use querymt::dynamic::PluginRegistryDynamicExt;
use querymt::plugin::host::PluginRegistry;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = PluginRegistry::from_path("providers.toml")? // or PluginRegistry::from_config(config)?
        .with_dynamic_loaders();
    let model = registry.builder("openai")
        .api_key(std::env::var("OPENAI_API_KEY")?)
        .model("gpt-6-luna")
        .build().await?;
    let messages = [ChatMessage::user().text("What is a Git worktree?").build()];
    println!("{}", model.chat(&ChatCall::new(&messages)).await?);
    Ok(())
}
```

</details>

Explore the [Rust examples](crates/querymt/examples/README.md), write an agent with
[Python](crates/py/querymt-agent-py/README.md), or [build Desktop from source](crates/querymt-gpui/README.md).

[MIT license](LICENSE) &middot; [Changelog](CHANGELOG.md) &middot; [Nightly builds](https://github.com/querymt/querymt/releases/tag/nightly)
