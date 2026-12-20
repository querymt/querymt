#!/usr/bin/env bash
# Bare test names of the agent packages (design D4).
#
# For every `t-*` alias of .cargo/config.toml in the current checkout except
# `t-gpui`, run the alias's arguments with `nextest list` instead of
# `nextest run`, keep the last `::` segment of each test, sort (LC_ALL=C) and
# keep duplicates. Names go to stdout; cargo's output goes to stderr.
# Runs from the root of a checkout: `t-runtime` on `dev`, the 19 agent
# aliases on the branch.
#
#   tools/nextest-names.sh > names.txt
set -euo pipefail
export LC_ALL=C

root="$(git rev-parse --show-toplevel)"
cd "$root"

aliases="$(
  awk '
    /^\[alias\]/ { in_alias = 1; next }
    /^\[/        { in_alias = 0 }
    in_alias && /^t-[A-Za-z0-9_-]+[[:space:]]*=/ {
      name = $0; sub(/[[:space:]]*=.*/, "", name)
      if (name == "t-gpui") next
      val = $0; sub(/^[^=]*=[[:space:]]*"/, "", val); sub(/"[[:space:]]*$/, "", val)
      print name "\t" val
    }
  ' .cargo/config.toml
)"

if [[ -z "$aliases" ]]; then
  echo "nextest-names: no t-* alias found in .cargo/config.toml" >&2
  exit 1
fi

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

while IFS=$'\t' read -r name val; do
  read -r -a words <<< "$val"
  if [[ "${words[0]}" != "nextest" || "${words[1]}" != "run" ]]; then
    echo "nextest-names: alias $name does not start with 'nextest run': $val" >&2
    exit 1
  fi
  echo "nextest-names: $name: cargo nextest list ${words[*]:2}" >&2
  cargo nextest list "${words[@]:2}" --message-format oneline >> "$tmp"
done <<< "$aliases"

# oneline: "<binary-id> <test name>"; the test name is the last field.
awk '{ print $NF }' "$tmp" | awk -F'::' '{ print $NF }' | sort
