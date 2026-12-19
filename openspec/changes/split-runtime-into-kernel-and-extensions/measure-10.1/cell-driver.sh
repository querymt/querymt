#!/usr/bin/env bash
# Task 10.1 (openspec change split-runtime-into-kernel-and-extensions): the edit-loop cell driver.
# Written for this task only (the user's 10.1 answer Q7, deviations.md DEV-219). It does not
# copy the logic of scripts/measure-agent-edit-loop.sh: every cell is one call of that script.
#
# Usage: cell-driver.sh [--dry-run] [--log FILE] <group>...
#   groups (in the edit-loop order; "all" runs them in this order):
#     kernel       probe: kernel session_actor.rs       t-kernel, cl-kernel, t-agent, t-mesh,
#                                                       t-delegation, t-skills, t-acp  (Q8)
#     mesh         probe: mesh node_manager.rs          t-mesh, cl-mesh, t-agent, t-kernel
#     delegation   probe: delegation core.rs            t-delegation, cl-delegation, t-agent, t-kernel
#     acp          probe: ACP shared.rs                 t-acp, cl-acp, t-agent, t-kernel
#     core         probe: querymt-agent-core model.rs           t-agent            (Q2)
#     sqlite       probe: querymt-agent-sqlite session_store.rs t-agent            (Q2)
#     services     probe: querymt-agent-services worktree/service.rs t-agent       (Q2)
#     agent        probe: querymt-agent profiles.rs             t-agent            (Q2)
#     timings-check  once, no edit: `cargo test ... --no-run` builds nothing after `cargo t-kernel --no-run` (Q10)
#     timings      kernel probe, `cargo test -p querymt-agent-kernel|-mesh --lib --tests --no-run --timings` (Q10)
#   --dry-run  prints every command in order (and the text of every probed line), runs none of them.
#              It reads files and git only; it does not call uptime, ps, rustc, cargo or the measure script.
#   --log FILE default: raw-cells.tsv next to this script. One line per run, tab-separated:
#              date, rustc -V, 1-minute load, commit, label, result.
#
# Rules (the user's answers, DEV-219): each cell = the unmodified warm-up, then two runs; a third run only
# if the two differ by more than 10% and by more than 1 s (all runs recorded, no averaging, none dropped).
# Each run = the warm-up (the cell's command on the unmodified file, output discarded, as the measure
# script's own warm-up), then the 1-minute load below 3 and no other cargo or rustc process, then one call
# of the measure script with MEASURE_WARM=0 (its documented switch), so the load rule holds right before
# the measured build (review of DEV-221, item 1). If LOAD_WAIT_CAP_SECS (default 900) is reached the
# script stops (exit 4) and measures nothing more. `df -h` of the worktree before each run, below 60 GiB
# available: stop (exit 6). After every run `git status --short` (the raw-* logs of measure-10.1
# excluded: they are written there) must be empty, else the script stops (exit 5). Every probe passes
# PROBE_LINE. `git worktree list | wc -l` must be the same at the end (exit 7).
# Exit codes: 2 usage, 4 load cap, 5 dirty tree, 6 disk, 7 pre-check failed, 8 a measured command failed,
# 9 the Q10 form check found a rebuild.
# Uses: bash, python3 (standard library), git, ps, uptime, rustc, cargo, df, sed, sleep, mkdir, cp, date, tr.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "$HERE" rev-parse --show-toplevel)"
KEEP="$HOME/m10-keep"
LOG="$HERE/raw-cells.tsv"
STATUS_EXCLUDE=':(exclude,glob)openspec/changes/split-runtime-into-kernel-and-extensions/measure-10.1/raw-*'
LOAD_WAIT_CAP_SECS="${LOAD_WAIT_CAP_SECS:-900}"
DRY=0
REQ=""
LOAD="<load>"
RUSTC_V="<rustc -V>"
TAB=$'\t'

# ---- common helpers (the same text is in the three scripts of this directory) ----
q() { printf '%q ' "$@"; }
show() { # one command, quoted; a `bash -c '<script>' _ args` is shown with its script readable
    local s
    if [ "$1" = bash ] && [ "${2:-}" = -c ]; then
        s="$(q "${@:5}")"
        printf "+ bash -c '%s' %s\n" "$3" "${s//\\,/,}"
    else
        s="$(q "$@")"
        s="${s//\\,/,}"
        printf '+ %s\n' "${s% }"
    fi
}
note() { printf '# %s\n' "$*"; }
run() { if [ "$DRY" = 1 ]; then show "$@"; else "$@"; fi; }
capture() { # capture <var> <cmd...>: stdout and stderr of the command into the variable; returns its status
    local __v="$1" __o __rc=0
    shift
    if [ "$DRY" = 1 ]; then
        show "$@"
        printf -v "$__v" '%s' "<output of: $(q "$@")>"
        return 0
    fi
    __o="$("$@" 2>&1)" || __rc=$?
    printf -v "$__v" '%s' "$__o"
    return "$__rc"
}
die() { # die <code> <message>
    printf 'STOP (%s): %s\n' "$1" "$2" >&2
    exit "$1"
}
load1() {
    local l
    l="$(uptime)"
    l="${l##*: }"
    set -- $l
    l="${1%,}"
    [[ "$l" =~ ^[0-9]+([.][0-9]+)?$ ]] || die 7 "cannot read the 1-minute load from uptime: $l"
    printf '%s' "$l"
}
other_build_processes() {
    local c b out=""
    while read -r c; do
        b="${c##*/}"
        case "$b" in cargo | rustc | rustdoc | cargo-nextest) out="$out $b" ;; esac
    done < <(ps -axo comm=)
    printf '%s' "$out"
}
wait_idle() { # 1-minute load below 3 and no other cargo or rustc process; cap LOAD_WAIT_CAP_SECS
    if [ "$DRY" = 1 ]; then
        note "wait_idle: uptime 1-minute load < 3 and no cargo/rustc/rustdoc/cargo-nextest in ps; poll 15 s, cap ${LOAD_WAIT_CAP_SECS} s, then exit 4, nothing measured; each poll that waits prints one progress line (time, load, the blocking processes, seconds waited) to stdout, not to the log"
        return 0
    fi
    local waited=0 others
    while :; do
        LOAD="$(load1)"
        others="$(other_build_processes)"
        if [ "${LOAD%%.*}" -lt 3 ] && [ -z "$others" ]; then return 0; fi
        [ "$waited" -lt "$LOAD_WAIT_CAP_SECS" ] || die 4 "wait cap reached (load $LOAD, processes:${others:- none}); not measured"
        note "wait_idle $(date +%H:%M:%S): load $LOAD, processes:${others:- none}, waited $waited s of $LOAD_WAIT_CAP_SECS s"
        sleep 15
        waited=$((waited + 15))
    done
}
started() { # started <what>: one progress line to stdout when a build or a measured run begins (not in the log)
    if [ "$DRY" = 1 ]; then note "$* starts <HH:MM:SS>"; else note "$* starts $(date +%H:%M:%S)"; fi
}
check_clean() {
    if [ "$DRY" = 1 ]; then
        show git status --short -- . "$STATUS_EXCLUDE"
        note "stop (exit 5) if that output is not empty"
        return 0
    fi
    local s
    s="$(git status --short -- . "$STATUS_EXCLUDE")"
    [ -z "$s" ] || die 5 "git status --short is not empty: $s"
}
append_log() { # append_log <label> <result>
    local line
    if [ "$DRY" = 1 ]; then
        line="<date>${TAB}${RUSTC_V}${TAB}${LOAD}${TAB}${COMMIT}${TAB}$1${TAB}$2"
        printf '+ append to %s: %s\n' "${LOG#"$REPO_ROOT"/}" "$line"
    else
        line="$(date +%Y-%m-%dT%H:%M:%S%z)${TAB}${RUSTC_V}${TAB}${LOAD}${TAB}${COMMIT}${TAB}$1${TAB}$2"
        printf '%s\n' "$line" >> "$LOG"
    fi
}
check_env() {
    case "${RUSTC_WRAPPER:-}" in
        sccache | */sccache) note "RUSTC_WRAPPER=$RUSTC_WRAPPER" ;;
        *) die 7 "RUSTC_WRAPPER must be sccache (no build with it unset); it is '${RUSTC_WRAPPER:-}'" ;;
    esac
}
# ---- end of the common helpers ----

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }

probe_def() { # sets PF (file), PL (line), PN (text that must be on the line)
    case "$1" in
        kernel) PF=crates/agent-kernel/src/agent/session_actor.rs; PL=53; PN="fn parse_transport_model_id(" ;;
        mesh) PF=crates/agent-mesh/src/node_manager.rs; PL=159; PN="fn as_str(" ;;
        delegation) PF=crates/agent-delegation/src/core.rs; PL=114; PN="fn linked(" ;;
        acp) PF=crates/agent-acp/src/shared.rs; PL=55; PN="fn lock(" ;;
        core) PF=crates/agent-core/src/model.rs; PL=149; PN="fn validate_prompt_blocks(" ;;
        sqlite) PF=crates/agent-sqlite/src/session/sqlite_storage/session_store.rs; PL=258; PN="fn map_task_lifecycle_error(" ;;
        services) PF=crates/agent-services/src/worktree/service.rs; PL=103; PN="fn fresh(" ;;
        agent) PF=crates/agent/src/profiles.rs; PL=160; PN="fn embedded_coder_team_profile_toml(" ;;
        *) die 2 "unknown probe $1" ;;
    esac
    local ov="PROBE_LINE_$(printf '%s' "$1" | tr a-z A-Z)"
    if [ -n "${!ov:-}" ]; then PL="${!ov}"; fi
}

probe_check() { # prints the text of the probed line; stops (7) unless it is a single-line fn ... { in production code
    python3 - "$1" "$PF" "$PL" "$PN" << 'PY'
import re, sys

name, path, line, must = sys.argv[1:5]
n = int(line)
lines = open(path, encoding="utf-8").read().split("\n")
# the same pattern as scripts/measure-agent-edit-loop.sh
fn_re = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?(const\s+)?(async\s+)?(unsafe\s+)?fn\s+\w+.*\)[^;]*\{\s*$")


def test_items(lines):
    """(first, last) line of every item under a cfg attribute that names `test` or `test-support`
    (heuristic: braces counted per line, string literals and // comments blanked)."""
    out = []
    for i, l in enumerate(lines):
        s = l.lstrip()
        if not (s.startswith("#[cfg(") or s.startswith("#![cfg(")):
            continue
        if "test" not in s or "not(test" in s:
            continue
        j = i + 1
        while j < len(lines) and lines[j].lstrip().startswith("#["):
            j += 1
        depth, seen, k = 0, False, j
        while k < len(lines):
            code = re.sub(r"//.*$", "", lines[k])
            code = re.sub(r'"(\\.|[^"\\])*"', '""', code)
            if "{" in code:
                seen = True
            depth += code.count("{") - code.count("}")
            if (seen and depth <= 0) or (not seen and code.rstrip().endswith(";")):
                break
            k += 1
        out.append((i + 1, k + 1))
    return out


text = lines[n - 1] if 1 <= n <= len(lines) else ""
inside = [r for r in test_items(lines) if r[0] <= n <= r[1]]
ok = bool(fn_re.match(text)) and must in text and not inside
print(f"probe {name}: {path}:{n}: {text}")
print(f"  single-line fn ... {{: {bool(fn_re.match(text))}; names {must!r}: {must in text}; "
      f"inside a cfg(test)/test-support item (heuristic): {inside or 'no'}; file has {len(lines)} lines")
if not ok:
    sys.exit("STOP (7): probe line check failed for " + name)
PY
}

wall_of() { # wall_of <result line>
    [[ "$1" =~ wall=([0-9.]+)s ]] || die 8 "no wall= in: $1"
    printf '%s' "${BASH_REMATCH[1]}"
}
third_run_needed() { # third_run_needed <wall1> <wall2>: differ by more than 10% (of the smaller) and by more than 1 s
    python3 -c 'import sys; a, b = float(sys.argv[1]), float(sys.argv[2]); d = abs(a - b); sys.exit(0 if d > 1.0 and d > 0.10 * min(a, b) else 1)' "$1" "$2"
}

df_check_worktree() { # df -h before each build; below 60 GiB available: stop (the user's Q4)
    local out kb
    capture out df -h "$REPO_ROOT" || true
    if [ "$DRY" = 1 ]; then
        note "stop (exit 6) if the Avail column of df -k of the worktree is below 60 GiB (62914560 KiB)"
        return 0
    fi
    printf '%s\n' "$out"
    kb="$(df -k "$REPO_ROOT" | sed -n 2p)"
    set -- $kb
    [ "$4" -ge 62914560 ] || die 6 "less than 60 GiB available for the worktree: $4 KiB"
}

# one run = the unmodified warm-up (the cell's command, output discarded, failure ignored, as the measure
# script's own warm-up), the load wait, then one call of the measure script with MEASURE_WARM=0 (the probe
# edit, the command, the restore); then the log line, the clean check, and for the --timings cells the
# HTML copy.
one_run() { # one_run <probe> <cell label> <run no> <cmd...>
    local probe="$1" label="$2" n="$3" res rc=0 html
    shift 3
    df_check_worktree
    check_clean
    if [ "$DRY" = 1 ]; then
        show "$@"
        note "the warm-up above: unmodified file, output discarded, failure ignored"
    else
        "$@" > /dev/null 2>&1 || true
    fi
    wait_idle
    started "$label/run$n (output captured)"
    if [ "$DRY" = 1 ]; then
        show env MEASURE_WARM=0 "PROBE_LINE=$PL" scripts/measure-agent-edit-loop.sh "$PF" shift "$label/run$n" "$@"
        res="<result line of the measure script>"
    else
        res="$(env MEASURE_WARM=0 "PROBE_LINE=$PL" scripts/measure-agent-edit-loop.sh "$PF" shift "$label/run$n" "$@")" || rc=$?
    fi
    append_log "$label/run$n" "$res"
    if [ "$rc" -ne 0 ]; then die 8 "the measured command failed (exit $rc): $label/run$n"; fi
    case " $* " in
        *" --timings "*)
            html="$KEEP/edit-loop-$(printf '%s' "$label" | tr '/ ' '__')-run$n.html"
            run cp target/cargo-timings/cargo-timing.html "$html"
            ;;
    esac
    check_clean
    LAST_RESULT="$res"
}

cell() { # cell <probe> <cell label> <cmd...>: two runs, a third when they differ
    local probe="$1" label="$2" w1 w2
    shift 2
    note "cell $label (probe $probe, $PF:$PL)"
    one_run "$probe" "$label" 1 "$@"
    w1="$(if [ "$DRY" = 1 ]; then echo 0; else wall_of "$LAST_RESULT"; fi)"
    one_run "$probe" "$label" 2 "$@"
    w2="$(if [ "$DRY" = 1 ]; then echo 0; else wall_of "$LAST_RESULT"; fi)"
    if [ "$DRY" = 1 ]; then
        note "if wall(run1) and wall(run2) differ by more than 10% (of the smaller) and by more than 1 s: run 3 with the same command, all three logged"
    elif third_run_needed "$w1" "$w2"; then
        note "runs differ ($w1 s, $w2 s): third run"
        one_run "$probe" "$label" 3 "$@"
    fi
}

group() { # group <probe> <alias or command words>...: the cells of one probe
    local probe="$1"
    shift
    probe_def "$probe"
    probe_check "$probe"
    note "group $probe"
    local spec
    for spec in "$@"; do
        # spec = "<cell name>:<cargo words>"
        # shellcheck disable=SC2086
        cell "$probe" "$probe/${spec%%:*}" cargo ${spec#*:}
    done
}

timings_check() {
    note "Q10: once, no edit: does the cargo test form build nothing after cargo t-kernel --no-run"
    wait_idle
    check_clean
    started "the Q10 form check"
    local out
    capture out cargo t-kernel --no-run || die 8 "cargo t-kernel --no-run failed: $out"
    capture out cargo test -p querymt-agent-kernel --lib --tests --no-run || die 8 "cargo test (kernel) failed: $out"
    if [ "$DRY" = 1 ]; then
        note "stop (exit 9, nothing more measured) if the output of the second command contains 'Compiling '; else log 'builds nothing'"
        append_log "timings-check/cargo-test-after-t-kernel" "<builds nothing | REBUILDS>"
    elif [[ "$out" == *"Compiling "* ]]; then
        append_log "timings-check/cargo-test-after-t-kernel" "REBUILDS"
        die 9 "the cargo test form rebuilds after cargo t-kernel --no-run; report to the user"
    else
        append_log "timings-check/cargo-test-after-t-kernel" "builds nothing"
    fi
    check_clean
}

main() {
    local g
    for g in $REQ; do
        case "$g" in
            kernel) group kernel "t-kernel:t-kernel --no-run" "cl-kernel:cl-kernel" "t-agent:t-agent --no-run" \
                "t-mesh:t-mesh --no-run" "t-delegation:t-delegation --no-run" "t-skills:t-skills --no-run" "t-acp:t-acp --no-run" ;;
            mesh) group mesh "t-mesh:t-mesh --no-run" "cl-mesh:cl-mesh" "t-agent:t-agent --no-run" "t-kernel:t-kernel --no-run" ;;
            delegation) group delegation "t-delegation:t-delegation --no-run" "cl-delegation:cl-delegation" "t-agent:t-agent --no-run" "t-kernel:t-kernel --no-run" ;;
            acp) group acp "t-acp:t-acp --no-run" "cl-acp:cl-acp" "t-agent:t-agent --no-run" "t-kernel:t-kernel --no-run" ;;
            core | sqlite | services | agent) group "$g" "t-agent:t-agent --no-run" ;;
            timings-check) timings_check ;;
            timings)
                probe_def kernel
                probe_check kernel
                note "group timings (kernel probe)"
                cell kernel "timings/cargo-test-kernel" cargo test -p querymt-agent-kernel --lib --tests --no-run --timings
                cell kernel "timings/cargo-test-mesh" cargo test -p querymt-agent-mesh --lib --tests --no-run --timings
                ;;
            *) usage >&2; die 2 "unknown group $g" ;;
        esac
    done
}

while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run) DRY=1 ;;
        --log) LOG="$2"; shift ;;
        -h | --help) usage; exit 0 ;;
        -*) usage >&2; exit 2 ;;
        all) REQ="$REQ kernel mesh delegation acp core sqlite services agent timings-check timings" ;;
        *) REQ="$REQ $1" ;;
    esac
    shift
done
[ -n "$REQ" ] || { usage >&2; exit 2; }

cd "$REPO_ROOT"
note "cell-driver.sh; dry-run=$DRY; worktree $REPO_ROOT; log $LOG; keep directory $KEEP"
check_env
note "each run: the warm-up (the command on the unmodified file), the load wait, then one call of scripts/measure-agent-edit-loop.sh with MEASURE_WARM=0: the probe edit (shift mode, one line inserted after PROBE_LINE), the command, the restore of the file; its result line is logged"
note "CARGO_TARGET_DIR is unset: the edit loop uses this worktree's own target/"
unset CARGO_TARGET_DIR
if [ -x /opt/homebrew/bin/python3.15 ]; then
    export PYO3_PYTHON="${PYO3_PYTHON:-/opt/homebrew/bin/python3.15}"
    note "PYO3_PYTHON=$PYO3_PYTHON (as in 8.10)"
fi
COMMIT="$(git rev-parse --short=9 HEAD)"
WT_BEFORE="$(git worktree list | wc -l | tr -d " ")"
note "commit $COMMIT; git worktree list | wc -l = $WT_BEFORE (must be the same at the end)"
if [ "$DRY" = 1 ]; then
    show rustc -V
    show cargo nextest --version
else
    RUSTC_V="$(rustc -V)"
    cargo nextest --version > /dev/null || die 7 "cargo nextest is not available"
fi
run mkdir -p "$KEEP"
check_clean
main
if [ "$DRY" = 1 ]; then
    show git worktree list
    note "stop (exit 7) if 'git worktree list | wc -l' is not $WT_BEFORE"
else
    WT_AFTER="$(git worktree list | wc -l | tr -d " ")"
    [ "$WT_AFTER" = "$WT_BEFORE" ] || die 7 "git worktree list | wc -l changed: $WT_BEFORE -> $WT_AFTER"
    note "git worktree list | wc -l = $WT_AFTER"
fi
note "done"
