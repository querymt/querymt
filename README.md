# QueryMaTe
[![Discord](https://img.shields.io/badge/Chat-Join%20Discord-7289da?logo=discord&logoColor=white)](https://discord.gg/vArq2xssXt)
[![Codecov](https://img.shields.io/codecov/c/github/querymt/querymt)](https://app.codecov.io/gh/querymt/querymt)
[![GitHub contributors](https://img.shields.io/github/contributors/querymt/querymt)](https://github.com/querymt/querymt/graphs/contributors)
[![Visual Studio Marketplace Version](https://img.shields.io/visual-studio-marketplace/v/querymt.vscode-querymt?label=VS%20Marketplace)](https://marketplace.visualstudio.com/items?itemName=querymt.vscode-querymt)

A unified interface for Large Language Models (LLMs) with support for various providers via a plugin-based architecture.

## Installation

Install the `qmt` and `qmtcode` binaries:

```bash
curl -sSf https://query.mt/install.sh | sh
```

Nightly channel:

```bash
curl -sSf https://query.mt/install.sh | sh -s -- --nightly
```

Windows PowerShell:

```powershell
irm https://query.mt/install.ps1 | iex
```

Windows nightly channel:

```powershell
$env:QMT_CHANNEL='nightly'; irm https://query.mt/install.ps1 | iex
```

Add `querymt` to your `Cargo.toml` with the `extism_host` feature:

```toml
[dependencies]
querymt = { version = "0.2", features = ["extism_host"] }
```

## Basic Usage

```rust
use querymt::builder::LLMBuilder;
use querymt::chat::ChatMessage;
use querymt::plugin::{extism_impl::host::ExtismLoader, host::PluginRegistry};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. Initialize registry and register the Wasm loader
    let mut registry = PluginRegistry::from_path("providers.toml")?;
    registry.register_loader(Box::new(ExtismLoader));

    // 2. Build the LLM provider
    let llm = LLMBuilder::new()
        .provider("openai")
        .model("gpt-5-mini")
        .api_key("your-api-key")
        .build(&registry)
        .await?;

    // 3. Send a message
    let response = llm.chat(&[
        ChatMessage::user().content("Hello!").build()
    ]).await?;

    println!("{}", response);
    Ok(())
}
```

### Configuration (`providers.toml`)

```toml
[[providers]]
name = "openai"
path = "oci://ghcr.io/querymt/openai:latest"
```

For a full examples-oriented setup (GHCR providers, local wasm provider builds, and run commands), see `crates/querymt/examples/README.md`.

## Agent

The `querymt-agent` crate (in `crates/agent`) is the high-level agent runtime for QueryMaTe.

If you're new, the easiest way to try it is the `qmtcode` example at `crates/agent/examples/qmtcode.rs`.
It loads an agent from a TOML config file and supports several transports:

- `--acp`: runs as an ACP stdio server for integrations and tooling
- `--acp-ws`: runs a standalone ACP WebSocket server at `/acp/ws`
- `--api`: exposes ACP at `/acp/ws` and SFT export at `/api/export/sft`
- `--dashboard`: serves the embedded Svelte dashboard over same-origin `/acp/ws`

The transport flags are mutually exclusive.

### Quick start

Run these commands from the workspace root. The `dashboard` feature embeds QueryMT Desktop web, the wasm build of `crates/querymt-gpui`, and serves it over same-origin ACP. The first build compiles it for `wasm32-unknown-unknown` (a few minutes; the target is listed in `rust-toolchain.toml`) into `target/querymt-gpui-web`. Later builds reuse it and rebuild only when the app or the crates it uses change. `wasm-opt` (binaryen) shrinks the wasm when it is on `PATH`.

```bash
# ACP stdio mode
cargo run --example qmtcode -- --acp

# Dashboard mode (default http://127.0.0.1:3000)
cargo run --example qmtcode --features dashboard -- --dashboard

# Dashboard mode on a custom address
cargo run --example qmtcode --features dashboard -- --dashboard=127.0.0.1:31337
```

The assets are embedded gzipped (about 7 MiB) and served with `ETag` revalidation, so the dashboard also loads reasonably over the LAN (`--dashboard=0.0.0.0:<port>`; there is no access control yet, so only do this on a trusted network).

`QMT_UI_DIST` names a prebuilt UI directory to embed instead (for example the output of `crates/querymt-gpui/web/build.sh --release`). For backend work, the `dashboard-server` feature builds the same server code with a placeholder page and no wasm build; `cargo t-agent` and `cargo cl-agent` use it.

By default it reads config from `examples/confs/coder_agent.toml`.
You can also pass your own config path before the mode flag.

### Nix

The flake provides `qmt`, `qmtcode`, `qmacp`, `qmcp`, and `querymt-gpui` packages (`nix run github:querymt/querymt#qmtcode -- --help`).

CI builds these packages for the nightly and stable releases (x86_64-linux, aarch64-linux, aarch64-darwin) and pushes them to the `querymt` Cachix cache. To download them instead of compiling, add the cache once with `cachix use querymt`, or add `https://querymt.cachix.org` and its public key (shown on <https://app.cachix.org/cache/querymt>) to `extra-substituters` and `extra-trusted-public-keys` in `nix.conf`, then install from a release tag:

```sh
nix profile install github:querymt/querymt/nightly#qmtcode   # latest nightly
nix profile install github:querymt/querymt/v0.6.0#qmtcode    # a stable release
```

Other refs, including plain `github:querymt/querymt` (`main`), are built locally. A new release is cached once the Nix Cache workflow finishes.

The flake also provides `nixosModules.qmtcode` and `homeManagerModules.qmtcode`, which run `qmtcode` as a systemd user service:

```nix
{
  imports = [ inputs.querymt.nixosModules.qmtcode ];
  services.qmtcode = {
    enable = true;
    user = "alice";               # NixOS only: the unit runs for this user, with lingering
    bind = "0.0.0.0:42069";       # --dashboard=0.0.0.0:42069
    mesh.enable = true;
    mesh.bind = "/ip4/0.0.0.0/tcp/9001";
    openFirewall = true;          # NixOS only: opens 42069 and 9001/tcp
    secretStore = "systemd";      # persistent credentials without a desktop keyring
  };
}
```

The service uses the user's `~/.qmt`. Store API keys with `qmt secrets set` using the same credential store (`QMT_SECRET_STORE=systemd qmt secrets set ...`, or put `systemd` in `~/.qmt/secret-store`). See `nix/modules/qmtcode.nix` for all options.

### macOS Silicon releases

macOS Silicon users who download the `qmtcode` release binary need to clear the quarantine flag before running it:

```bash
xattr -dr com.apple.quarantine qmtcode
```

## QueryMT Desktop

`crates/querymt-gpui` is QueryMT Desktop, a native (macOS, Windows, Linux) and web client for
QueryMT agents built with GPUI. It connects to `qmtcode` over ACP, locally or over WebSocket.

```bash
nix develop -c cargo run -p querymt-gpui
```

Every release ships it as `QueryMT-Desktop-<version>-<platform>` installers and a
`querymt-desktop-web-<version>.tar.gz` web build. Each installer bundles the `qmtcode` built by the
same release, so the app works without a separate qmtcode install (a bare `qmtcode` command runs the
bundled copy first, then `PATH`):

| Platform | Installed as | Bundled qmtcode |
|---|---|---|
| macOS | `QueryMT Desktop.app` (`mt.query.desktop`) | `Contents/MacOS/qmtcode` |
| Windows | `%LOCALAPPDATA%\Programs\QueryMT Desktop` | `qmtcode.exe` next to the app |
| Linux | deb `querymt-desktop`, or the AppImage | `usr/lib/querymt-gpui/qmtcode` |

Earlier GPUI test builds: the deb and the Windows installer replace them, and on macOS the old
`QueryMT.app` is deleted by hand. App settings carry over. See
[its README](crates/querymt-gpui/README.md).

## Release channels

| Channel | Release | `--version` |
|---------|---------|-------------|
| stable  | `vX.Y.Z` tag | `X.Y.Z` |
| nightly | rolling `nightly` prerelease | `<base>-nightly.<UTC YYYYMMDDHHMMSS>` |

`<base>` is the workspace version, or the next patch if `v<workspace version>` is already tagged. A nightly sorts above the stable it follows and below the next one.

Every release also publishes a `release.json` (`version`, `channel`, `commit`, `published_at`).

A `vX.Y.Z` tag must match the workspace version. If it is not below the published nightly, its commit must also contain the nightly's commit, otherwise the release fails.

Helper scripts and their tests are in `scripts/release/`.

## Documentation

For everything else, refer to [docs.query.mt](https://docs.query.mt).
