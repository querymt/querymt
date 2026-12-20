#!/bin/bash
# check-only runner for tasks 10.4 and 10.5 (no repo writes; logs in /tmp/m10-45)
export PATH="$HOME/.cargo/bin:$PATH"
unset RUSTC_WRAPPER
cd /Users/wiking/.qmt/worktrees/f75e5920a7749002/01a28925-a9fa-7401-b6d3-194034b07926
L=/tmp/m10-45
: > $L/status.tsv
run() { # name, command...
  name=$1; shift
  s=$(date +%s)
  "$@" > $L/$name.log 2>&1
  rc=$?
  e=$(date +%s)
  printf '%s\t%s\t%s\t%ss\n' "$name" "$rc" "$*" "$((e-s))" >> $L/status.tsv
}
run t-gpui cargo t-gpui --no-fail-fast
run cl-gpui cargo cl-gpui
run wasm cargo build -p qmt-openai --release --target wasm32-wasip1
PYO3_PYTHON=/opt/homebrew/bin/python3.15 run check-py cargo check -p querymt-agent-py
run check-ffi cargo check -p querymt-mobile-ffi
run check-nodefault cargo check -p querymt-agent --no-default-features
run doctest-kernel cargo test -p querymt-agent-kernel --doc
for a in agent kernel mesh scheduler hooks delegation acp middleware dotagents providers skills worktree services sqlite knowledge index protocol core config; do
  run t-$a cargo t-$a --no-fail-fast
  run cl-$a cargo cl-$a
done
echo DONE >> $L/status.tsv
