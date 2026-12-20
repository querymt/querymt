#!/usr/bin/env bash
# Runs a command with a scratch home. nextest runs every test through this
# script (.config/nextest.toml), so tests never read or write the user's
# ~/.qmt, ~/.config, ~/.cache, ~/.agents or ~/.claude, and never reach a D-Bus
# bus (the session bus holds the Secret Service keyring). Each run gets its
# own directory, removed afterwards.
set -eu

root=$(mktemp -d "${TMPDIR:-/tmp}/querymt-test-home.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT

# Cargo and rustup still need the installed toolchain and dependency cache.
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$root/home"
# querymt_utils::test_home::isolate (the test fixtures) uses the same home.
export QMT_TEST_HOME="$HOME"
export QMT_HOME="$HOME/.qmt" QMT_CONFIG_DIR="$HOME/.qmt"
export XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share"
export XDG_STATE_HOME="$HOME/.local/state" XDG_CACHE_HOME="$HOME/.cache"
export XDG_RUNTIME_DIR="$root/run" DBUS_SESSION_BUS_ADDRESS="unix:path=$root/run/bus"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$root/run/system_bus_socket"
# Settings that point at the user's files: the sessions database, the model
# cache, the credential store choice, and terminfo directories (libtest reads
# them for `TERM`; desktop sessions list some under the home directory).
unset QMT_SESSIONS_DB QMT_PROVIDER_CACHE_DIR QMT_SECRET_STORE TERMINFO TERMINFO_DIRS
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"

"$@"
