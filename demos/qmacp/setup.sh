#!/usr/bin/env bash
set -euo pipefail

DEMO_ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd -- "$DEMO_ROOT/../.." && pwd -P)
OUT=${QMACP_DEMO_OUT:-$REPO/target/qmacp-demos}
[[ $OUT = /* ]] || OUT=$PWD/$OUT
QMACP_BIN=${QMACP_BIN:-}
QMTCODE_BIN=${QMTCODE_BIN:-}
CLAUDE_ACP_VERSION=${CLAUDE_ACP_VERSION:-0.114.0}
CODEX_ACP_VERSION=${CODEX_ACP_VERSION:-2.13.0}

missing=0
check() {
    if ! command -v "$1" >/dev/null; then
        printf 'Missing %s. Get it with: %s\n' "$1" "$2" >&2
        missing=1
    fi
}
check bash 'install Bash with your OS package manager'
check git 'https://git-scm.com/install or your OS package manager'
check jq 'https://jqlang.org/download/ or your OS package manager'
check timeout 'install GNU coreutils (on macOS, add Homebrew coreutils gnubin to PATH)'
check npm 'install Node 22+ from https://nodejs.org/ or your OS package manager'
check opencode 'https://opencode.ai/docs/#install'
check asciinema 'https://docs.asciinema.org/manual/cli/installation/ (version 3 or newer)'
check claude 'npm install --prefix target/qmacp-demos/tools @anthropic-ai/claude-code (add its .bin to PATH)'
check codex 'npm install --prefix target/qmacp-demos/tools @openai/codex (add its .bin to PATH)'
if ! command -v node >/dev/null || ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) < 22 ? 1 : 0)'; then
    printf 'Missing Node 22 or newer. Install it from https://nodejs.org/ or your OS package manager.\n' >&2
    missing=1
fi
if [[ -z $QMACP_BIN || -z $QMTCODE_BIN ]]; then
    check cargo 'install Rust and Cargo with https://rustup.rs/'
fi
for binary in "$QMACP_BIN" "$QMTCODE_BIN"; do
    if [[ -n $binary && ! -x $binary ]]; then
        printf 'Not executable: %s (choose a built binary or unset its override)\n' "$binary" >&2
        missing=1
    fi
done
(( missing == 0 )) || exit 1

cd -- "$REPO"
if [[ -z $QMACP_BIN ]]; then
    cargo build -p qmacp
fi
if [[ -z $QMTCODE_BIN ]]; then
    cargo build -p querymt-agent --example qmtcode --features oauth,zbus-secret-service,systemd-credentials
fi

tools=$OUT/tools
mkdir -p -- "$tools"
# Avoid npm checking the registry again when both pinned packages are installed.
if [[ -x $tools/node_modules/.bin/claude-agent-acp && -x $tools/node_modules/.bin/codex-acp ]] &&
    jq -e --arg version "$CLAUDE_ACP_VERSION" '.version == $version' \
        "$tools/node_modules/@agentclientprotocol/claude-agent-acp/package.json" >/dev/null &&
    jq -e --arg version "$CODEX_ACP_VERSION" '.version == $version' \
        "$tools/node_modules/@agentclientprotocol/codex-acp/package.json" >/dev/null; then
    exit 0
fi
npm_config_cache="$tools/npm-cache" npm install --prefix "$tools" \
    "@agentclientprotocol/claude-agent-acp@$CLAUDE_ACP_VERSION" \
    "@agentclientprotocol/codex-acp@$CODEX_ACP_VERSION"
