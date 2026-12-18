#!/usr/bin/env bash
set -euo pipefail
ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd -- "$ROOT/../.." && pwd -P)
OUT=${QMACP_DEMO_OUT:-$REPO/target/qmacp-demos}
[[ $OUT = /* ]] || OUT=$PWD/$OUT
[[ $# == 1 ]] || { echo 'Usage: record.sh DEMO | --all' >&2; exit 1; }
mkdir -p -- "$OUT"
export QMACP_DEMO_PACE=1.5

record() {
    local name=$1
    if [[ ! $name =~ ^[a-z0-9][a-z0-9-]*$ || ! -x $ROOT/$name/run.sh ]]; then
        printf 'No runnable demo: %s\n' "$name" >&2
        return 1
    fi
    # The header stores the command literally; expand the script path in the child shell.
    # shellcheck disable=SC2016
    QMACP_RECORD_SCRIPT="$ROOT/$name/run.sh" SHELL=$(command -v bash) \
        asciinema rec --capture-env TERM --command 'bash "$QMACP_RECORD_SCRIPT"' --idle-time-limit 2 \
        --window-size 120x34 --title "qmacp: $name" --overwrite --return "$OUT/$name.cast"
}

if [[ $1 == --all ]]; then
    for script in "$ROOT"/[0-9][0-9]-*/run.sh; do
        dir=${script%/run.sh}
        record "${dir##*/}"
    done
else
    record "$1"
fi
