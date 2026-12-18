#!/bin/sh
# Compiles the workspace's own crates with randomized type layout.
#
# Use it as cargo's RUSTC_WORKSPACE_WRAPPER, with a nightly toolchain:
#
#   RUSTC_WORKSPACE_WRAPPER=$PWD/scripts/rustc-randomize-layout.sh RUSTC_WRAPPER= \
#     cargo +nightly build -p querymt-native-plugin-fixture --release --target-dir target/randomized
#
# Cargo runs the wrapper as `<wrapper> <rustc> <rustc args...>`, and only for the
# crates of this workspace (path dependencies included), never for registry or git
# dependencies. That is the point: `RUSTFLAGS=-Zrandomize-layout` reaches every crate,
# and some third-party crates pin the size of their own types with compile-time
# assertions (jsonschema does), so they stop compiling. The types that cross the
# native plugin interface are defined in the workspace, so those are the ones to
# randomize.
#
# Besides `-Zrandomize-layout` the wrapper passes `--cfg qmt_randomized_layout`, which
# the fixture reads to report that it was built this way (the `RUSTFLAGS` that the
# fixture's build script inspects do not contain the flag here).
#
# RUSTC_WRAPPER must be unset (or empty) alongside it: sccache cannot be put in front
# of a wrapper of its own.
#
# Not randomized: procedural macros and build scripts. They run inside the compiler
# or on the build machine and never cross the plugin interface; the compiler loads
# a procedural macro through its own bridge types.

set -eu

if [ "$#" -lt 1 ]; then
    echo "usage: $0 <rustc> [rustc args...]" >&2
    exit 2
fi

rustc=$1
shift

compiles_crate=false
randomize=true
previous=
for arg in "$@"; do
    case $previous:$arg in
        --crate-name:build_script_*) randomize=false ;;
        --crate-type:proc-macro) randomize=false ;;
    esac
    [ "$arg" = "--crate-name" ] && compiles_crate=true
    previous=$arg
done

# `rustc -vV` and `--print` queries compile no crate and are passed through.
if [ "$compiles_crate" = true ] && [ "$randomize" = true ]; then
    exec "$rustc" "$@" -Zrandomize-layout --cfg qmt_randomized_layout
fi
exec "$rustc" "$@"
