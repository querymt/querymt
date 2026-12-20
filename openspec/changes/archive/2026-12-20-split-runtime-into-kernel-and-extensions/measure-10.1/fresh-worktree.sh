#!/usr/bin/env bash
# Task 10.1 (openspec change split-runtime-into-kernel-and-extensions): the fresh-worktree build wrapper.
# Written for this task only (the user's 10.1 answers Q3 and Q4, deviations.md DEV-219).
#
# Usage: fresh-worktree.sh [--dry-run] [--log FILE] [--old COMMIT] [--no-old] --head COMMIT
#        fresh-worktree.sh [--dry-run] [--log FILE] --timings
#   --timings  the empty-target `--timings` record of the user's Q10 (not a fresh worktree: it builds in the measuring
#              worktree, with CARGO_TARGET_DIR=/tmp/m10-timings-target, one empty directory). Three commands in this
#              order, each with --timings: `cargo build -p querymt-agent-kernel`, `cargo test -p querymt-agent-kernel
#              --lib --tests --no-run`, `cargo test -p querymt-agent-mesh --lib --tests --no-run`, each under
#              /usr/bin/time -l; after each the timing HTML is copied to ~/m10-keep/timings-empty-<n>-<name>.html.
#              The log line says whether `Compiling querymt-agent-kernel` was in the output. The unit rows (name,
#              kind, duration, codegen share, concurrency) are read from the HTML by hand, not by this script.
#              The target is measured with du -sh and removed at the end.
#   --no-old   skip the "before" pair (to run the head pair alone, e.g. after the old commit failed to build).
#   Session: the "before" pair at COMMIT given by --old (default 063141420, the 1.1 commit), then the head
#   pair at --head, in this order, in one session. A pair is two builds back to back; each build is
#     a new detached worktree /tmp/m10-fresh-<tag> and an empty target /tmp/m10-fresh-<tag>-target
#     (tags: old1 old2 head1 head2),
#     `/usr/bin/time -l cargo t-agent --no-run` in that worktree with CARGO_TARGET_DIR set to that target
#     and CARGO_NET_OFFLINE=true (the build must not need the network),
#     `sccache --show-stats` before and after (full text appended to raw-fresh-sccache.txt next to this
#     script; the key figures are in the log line),
#     then du -sh of the worktree and of the target, `git worktree remove --force <path>`, the directories
#     removed by their literal paths, before the next build starts.
#   The second build of a pair (all dependencies cache hits) is the row's value; both are recorded.
#   If a build fails (for the old commit: it does not build without the network) the script records that,
#   removes that build's directories and stops with exit 8: no fix, no retry, nothing more is measured.
#   --dry-run  prints every command in order, runs none of them. It reads files and git only; it does not
#              call uptime, ps, rustc, cargo, sccache or df.
#   --log FILE default: raw-fresh.tsv next to this script (date, rustc -V, 1-minute load, commit, label, result).
#
# Rules (DEV-219): RUSTC_WRAPPER must be sccache (exit 7; no build with it unset); no .cargo directory in
# /tmp or /private (exit 7); `df -h` before each build, below 60 GiB available: stop (exit 6); before each
# build 1-minute load below 3 and no other cargo or rustc, cap LOAD_WAIT_CAP_SECS (default 900, exit 4);
# `git status --short` of the measuring worktree empty before and after (exit 5); `git worktree list | wc -l`
# the same at the end (exit 7). No git checkout, stash, reset or worktree prune; every removal names a literal
# /tmp/m10-* path. The load recorded with a row is the one read before that build. On a stop (any exit but 0)
# an EXIT trap removes the worktrees and the /tmp/m10-* directories this run created (literal paths).
# The result of a build: real, user, sys seconds and `maximum resident set size` (bytes, of the largest process)
# from /usr/bin/time -l. The sum over the process tree is not measured here.
# Uses: bash, python3 (standard library), git, ps, uptime, rustc, cargo, sccache, df, du, /usr/bin/time, sleep,
# mkdir, rm, date, tr, tail.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "$HERE" rev-parse --show-toplevel)"
KEEP="$HOME/m10-keep"
LOG="$HERE/raw-fresh.tsv"
SCCACHE_LOG="$HERE/raw-fresh-sccache.txt"
STATUS_EXCLUDE=':(exclude,glob)openspec/changes/split-runtime-into-kernel-and-extensions/measure-10.1/raw-*'
LOAD_WAIT_CAP_SECS="${LOAD_WAIT_CAP_SECS:-900}"
DRY=0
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

# ---- build and removal helpers (the same text is in ab-runner.sh and fresh-worktree.sh) ----
need_literal() { # a path this script removes or creates must be a literal /tmp/m10-* path: no glob, no ..
    [[ "$1" =~ ^/tmp/m10-[A-Za-z0-9._/-]+$ ]] && [[ "$1" != *..* ]] || die 7 "refusing to use the path '$1'"
}
df_check() { # df -h before each build; below 60 GiB available: stop
    local out kb
    capture out df -h /tmp || true
    if [ "$DRY" = 1 ]; then
        note "stop (exit 6) if the Avail column of df -k /tmp is below 60 GiB (62914560 KiB)"
        return 0
    fi
    printf '%s\n' "$out"
    kb="$(df -k /tmp | sed -n 2p)"
    set -- $kb
    [ "$4" -ge 62914560 ] || die 6 "less than 60 GiB available on /tmp: $4 KiB"
}
no_dot_cargo() { # Q4: no .cargo directory in /tmp or /private (a config there would reach the /tmp builds)
    local p
    for p in /tmp/.cargo /private/.cargo /private/tmp/.cargo; do
        if [ -e "$p" ]; then die 7 "$p exists"; fi
    done
    note "no .cargo in /tmp/.cargo, /private/.cargo, /private/tmp/.cargo"
}
record_size() { # record_size <label> <literal path>: du -sh into the log
    local out
    need_literal "$2"
    if [ "$DRY" = 1 ]; then
        show du -sh "$2"
        append_log "size/$1" "<du -sh $2>"
    elif [ -e "$2" ]; then
        out="$(du -sh "$2")"
        append_log "size/$1" "$out"
    else
        append_log "size/$1" "$2 does not exist"
    fi
}
sized_remove() { # sized_remove <label> <literal path>: du -sh into the log, then remove the directory
    record_size "$1" "$2"
    run rm -rf "$2"
}
remove_worktree() { # git worktree remove --force <literal path>, then the directory
    need_literal "$1"
    run git worktree remove --force "$1"
    run rm -rf "$1"
}
wt_count() { git worktree list | wc -l | tr -d ' '; }
verify_commit() {
    case "$1" in
        "<"*) note "commit $1 is a placeholder (dry run only)" ;;
        *) git rev-parse --verify --quiet "$1^{commit}" > /dev/null || die 7 "unknown commit $1" ;;
    esac
}
CREATED="" # literal /tmp/m10-* paths this run created (worktrees as wt:<path>); removed by on_exit after a stop
track() { if [ "$DRY" != 1 ]; then CREATED="$CREATED $1"; fi; }
on_exit() { # any exit other than 0 and 3 (a stop): remove the worktrees, then the directories this run created
    local rc=$? p
    trap - EXIT
    if [ "$DRY" != 1 ] && [ "$rc" != 0 ] && [ "$rc" != 3 ] && [ -n "$CREATED" ]; then
        printf 'cleanup after the stop (exit %s): the paths this run created\n' "$rc" >&2
        for p in $CREATED; do
            case "$p" in wt:*) p="${p#wt:}"; need_literal "$p"; if [ -e "$p" ]; then git worktree remove --force "$p" || true; rm -rf "$p"; fi ;; esac
        done
        for p in $CREATED; do
            case "$p" in wt:*) ;; *) need_literal "$p"; if [ -e "$p" ]; then rm -rf "$p"; fi ;; esac
        done
    fi
    exit "$rc"
}
trap on_exit EXIT
# ---- end of the build and removal helpers ----

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }

sccache_stats() { # sccache_stats <tag> <before|after>: full text to raw-fresh-sccache.txt, key figures to the log
    local tag="$1" when="$2" st="" key="" line
    capture st sccache --show-stats || die 8 "sccache --show-stats failed: $st"
    if [ "$DRY" = 1 ]; then
        printf '+ append the full text to %s under the header "== %s %s"\n' "$SCCACHE_LOG" "$tag" "$when"
        append_log "sccache/$tag-$when" "<Compile requests, Cache hits, Cache misses, Cache hits rate, Cache errors>"
        return 0
    fi
    printf '== %s %s (%s, %s)\n%s\n\n' "$tag" "$when" "$(date +%Y-%m-%dT%H:%M:%S%z)" "$RUSTC_V" "$st" >> "$SCCACHE_LOG"
    while IFS= read -r line; do
        case "$line" in
            "Compile requests "* | "Cache hits "* | "Cache misses "* | "Cache errors "* | "Non-cacheable"*) key="$key | $(printf '%s' "$line" | tr -s ' ')" ;;
        esac
    done <<< "$st"
    append_log "sccache/$tag-$when" "${key# | }"
}

build_one() { # build_one <tag> <commit>
    local tag="$1" commit="$2" wt="/tmp/m10-fresh-$1" tgt="/tmp/m10-fresh-$1-target" out="" rc=0 vals
    need_literal "$wt"
    need_literal "$tgt"
    note "fresh build $tag at $commit: worktree $wt, empty target $tgt"
    verify_commit "$commit"
    df_check
    wait_idle
    check_clean
    if [ "$DRY" != 1 ] && { [ -e "$wt" ] || [ -e "$tgt" ]; }; then die 7 "$wt or $tgt exists already"; fi
    track "$tgt"
    track "wt:$wt"
    run git worktree add --detach "$wt" "$commit"
    sccache_stats "$tag" before
    started "fresh build $tag ($commit; output captured)"
    if [ "$DRY" = 1 ]; then
        show bash -c 'cd "$1" && CARGO_TARGET_DIR="$2" CARGO_NET_OFFLINE=true exec /usr/bin/time -l cargo t-agent --no-run' _ "$wt" "$tgt"
        out="<output of the build and of /usr/bin/time -l>"
    else
        out="$(bash -c 'cd "$1" && CARGO_TARGET_DIR="$2" CARGO_NET_OFFLINE=true exec /usr/bin/time -l cargo t-agent --no-run' _ "$wt" "$tgt" 2>&1)" || rc=$?
    fi
    sccache_stats "$tag" after
    if [ "$DRY" = 1 ]; then
        note "result: real, user, sys (s) and maximum resident set size (bytes) parsed from the /usr/bin/time -l lines; exit status of the build"
        append_log "fresh/$tag" "commit=$commit real=<s> user=<s> sys=<s> max_rss_bytes=<bytes> exit=0 offline=1"
    else
        vals="$(python3 -c '
import re, sys
t = sys.stdin.read()
m = re.search(r"([0-9.]+)\s+real\s+([0-9.]+)\s+user\s+([0-9.]+)\s+sys", t)
r = re.search(r"(\d+)\s+maximum resident set size", t)
print("real=%ss user=%ss sys=%ss max_rss_bytes=%s (%.2f GiB)" % (m.group(1), m.group(2), m.group(3), r.group(1), int(r.group(1)) / 2**30) if m and r else "no-time-l-output")
' <<< "$out")"
        if [ "$rc" -eq 0 ]; then
            append_log "fresh/$tag" "commit=$commit $vals exit=0 offline=1"
        else
            append_log "fresh/$tag" "commit=$commit BUILD-FAILED exit=$rc offline=1 $vals; last lines: $(printf '%s\n' "$out" | tail -n 20 | tr '\n' '|')"
        fi
    fi
    record_size "$tag-worktree" "$wt"
    record_size "$tag-target" "$tgt"
    remove_worktree "$wt"
    run rm -rf "$tgt"
    check_clean
    if [ "$rc" -ne 0 ]; then die 8 "the build $tag at $commit failed (offline); recorded, stopping, no fix"; fi
}

pair() { # pair <prefix> <commit>: two builds back to back
    note "pair $1 at $2"
    build_one "${1}1" "$2"
    build_one "${1}2" "$2"
}

timings_empty() { # Q10, empty-target state: one empty target directory, three commands in order, each with --timings
    local tgt=/tmp/m10-timings-target n=0 spec name out rc vals compiled
    need_literal "$tgt"
    note "empty-target --timings record: one empty target $tgt, three commands in this order, run from the measuring worktree (commit $COMMIT)"
    if [ "$DRY" != 1 ] && [ -e "$tgt" ]; then die 7 "$tgt exists already"; fi
    track "$tgt"
    for spec in \
        "kernel-lib:cargo build -p querymt-agent-kernel --timings" \
        "kernel-test:cargo test -p querymt-agent-kernel --lib --tests --no-run --timings" \
        "mesh-test:cargo test -p querymt-agent-mesh --lib --tests --no-run --timings"; do
        n=$((n + 1))
        name="${spec%%:*}"
        out=""
        rc=0
        df_check
        wait_idle
        check_clean
        started "timings command $n ($name; output captured)"
        if [ "$DRY" = 1 ]; then
            # shellcheck disable=SC2086
            show bash -c 'cd "$1" && export CARGO_TARGET_DIR="$2" && shift 2 && exec /usr/bin/time -l "$@"' _ "$REPO_ROOT" "$tgt" ${spec#*:}
            out="<output>"
        else
            # shellcheck disable=SC2086
            out="$(bash -c 'cd "$1" && export CARGO_TARGET_DIR="$2" && shift 2 && exec /usr/bin/time -l "$@"' _ "$REPO_ROOT" "$tgt" ${spec#*:} 2>&1)" || rc=$?
        fi
        if [ "$DRY" = 1 ] || [ -f "$tgt/cargo-timings/cargo-timing.html" ]; then
            run cp "$tgt/cargo-timings/cargo-timing.html" "$KEEP/timings-empty-$n-$name.html"
        else
            note "no timing report was written by command $n ($name)"
        fi
        if [ "$DRY" = 1 ]; then
            note "result: real, user, sys, maximum resident set size from /usr/bin/time -l; whether 'Compiling querymt-agent-kernel' is in the output (compiled, not fresh); exit status"
            append_log "timings-empty/$n-$name" "commit=$COMMIT real=<s> user=<s> sys=<s> max_rss_bytes=<bytes> kernel_compiled=<0|1> exit=0 html=$KEEP/timings-empty-$n-$name.html"
        else
            vals="$(python3 -c '
import re, sys
t = sys.stdin.read()
m = re.search(r"([0-9.]+)\s+real\s+([0-9.]+)\s+user\s+([0-9.]+)\s+sys", t)
r = re.search(r"(\d+)\s+maximum resident set size", t)
print("real=%ss user=%ss sys=%ss max_rss_bytes=%s" % (m.group(1), m.group(2), m.group(3), r.group(1)) if m and r else "no-time-l-output")
' <<< "$out")"
            compiled=0
            if [[ "$out" == *"Compiling querymt-agent-kernel "* ]]; then compiled=1; fi
            append_log "timings-empty/$n-$name" "commit=$COMMIT $vals kernel_compiled=$compiled exit=$rc html=$KEEP/timings-empty-$n-$name.html"
        fi
        if [ "$rc" -ne 0 ]; then
            record_size "timings-target" "$tgt"
            run rm -rf "$tgt"
            die 8 "the command $n ($name) failed; recorded, stopping"
        fi
        check_clean
    done
    record_size "timings-target" "$tgt"
    run rm -rf "$tgt"
}

OLD_C="063141420"
HEAD_C=""
TIMINGS=0
NO_OLD=0
while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run) DRY=1 ;;
        --log) LOG="$2"; shift ;;
        --old) OLD_C="$2"; shift ;;
        --head) HEAD_C="$2"; shift ;;
        --no-old) NO_OLD=1 ;;
        --timings) TIMINGS=1 ;;
        -h | --help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
if [ "$TIMINGS" = 0 ] && [ -z "$HEAD_C" ]; then usage >&2; exit 2; fi

cd "$REPO_ROOT"
note "fresh-worktree.sh; dry-run=$DRY; worktree $REPO_ROOT; log $LOG; sccache log $SCCACHE_LOG"
check_env
no_dot_cargo
unset CARGO_TARGET_DIR
if [ -x /opt/homebrew/bin/python3.15 ]; then
    export PYO3_PYTHON="${PYO3_PYTHON:-/opt/homebrew/bin/python3.15}"
    note "PYO3_PYTHON=$PYO3_PYTHON (as in 8.10)"
fi
COMMIT="$(git rev-parse --short=9 HEAD)"
WT_BEFORE="$(wt_count)"
note "measuring worktree commit $COMMIT; git worktree list | wc -l = $WT_BEFORE (must be the same at the end)"
if [ "$DRY" = 1 ]; then show rustc -V; else RUSTC_V="$(rustc -V)"; fi
check_clean
append_log "session/start" "old=$OLD_C head=$HEAD_C timings=$TIMINGS no_old=$NO_OLD worktrees=$WT_BEFORE"
if [ "$TIMINGS" = 1 ]; then
    run mkdir -p "$KEEP"
    timings_empty
else
    if [ "$NO_OLD" = 0 ]; then pair old "$OLD_C"; fi
    pair head "$HEAD_C"
fi
if [ "$DRY" = 1 ]; then
    show git worktree list
    note "stop (exit 7) if 'git worktree list | wc -l' is not $WT_BEFORE"
else
    [ "$(wt_count)" = "$WT_BEFORE" ] || die 7 "git worktree list | wc -l changed: $WT_BEFORE -> $(wt_count)"
    append_log "session/end" "worktrees=$(wt_count)"
fi
note "done"
