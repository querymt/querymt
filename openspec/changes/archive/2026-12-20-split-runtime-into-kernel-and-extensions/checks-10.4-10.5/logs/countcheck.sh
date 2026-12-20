#!/bin/bash
# count check of tasks.md line 7: bare names (last `::` segment) with multiplicity,
# nextest list of the t-* aliases against baseline/nextest-names.txt. Same as /tmp/m103b/countcheck.sh, this worktree.
export PATH="$HOME/.cargo/bin:$PATH"
unset RUSTC_WRAPPER
cd /Users/wiking/.qmt/worktrees/f75e5920a7749002/01a28925-a9fa-7401-b6d3-194034b07926
out=/tmp/m10-45/cc
: > $out.raw
list() { cargo nextest list "$@" --message-format oneline 2>/dev/null >> $out.raw; }
list -p querymt-agent --lib --tests --features dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote
list -p querymt-agent-kernel --lib --tests
list -p querymt-agent-mesh --lib --tests
list -p querymt-agent-scheduler --lib --tests
list -p querymt-agent-hooks --lib --tests
list -p querymt-agent-delegation --lib --tests
list -p querymt-agent-acp --lib --tests
list -p querymt-agent-middleware --lib --tests
list -p querymt-agent-dotagents --lib --tests
list -p querymt-agent-providers --lib --tests --features oauth,plugin-loaders
list -p querymt-agent-skills --lib --tests
list -p querymt-agent-worktree --lib --tests
list -p querymt-agent-services --lib --tests
list -p querymt-agent-core --lib --tests
list -p querymt-agent-config --lib --tests
list -p querymt-agent-knowledge --lib --tests
cp $out.raw $out.raw16
list -p querymt-agent-sqlite --lib --tests
list -p querymt-agent-index --lib --tests
list -p querymt-agent-protocol-types --lib --tests --features test-support
for set in raw16 raw; do
  awk '{print $NF}' $out.$set | awk -F'::' '{print $NF}' | LC_ALL=C sort > $out.$set.bare
  awk -F'::' '{print $NF}' openspec/changes/split-runtime-into-kernel-and-extensions/baseline/nextest-names.txt | LC_ALL=C sort > $out.base
  echo "== $set: listed $(wc -l < $out.$set.bare) baseline $(wc -l < $out.base)"
  echo "--- missing (in baseline, not listed)"; LC_ALL=C comm -13 $out.$set.bare $out.base
  echo "--- added (listed, not in baseline): $(LC_ALL=C comm -23 $out.$set.bare $out.base | wc -l)"
done
