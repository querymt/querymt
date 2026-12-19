#!/usr/bin/env bash
# Task 10.1 (openspec change split-runtime-into-kernel-and-extensions): the image-case A/B runner.
# Written for this task only (the user's 10.1 answers Q1, Q4, Q5, Q6, Q11, Q12, deviations.md DEV-219).
# The case: package querymt-agent, bench target turn_step, filter messages_400_images, 7.13's features.
#
# Usage: ab-runner.sh [--dry-run] [--log FILE] early [--head COMMIT] [--old COMMIT]
#        ab-runner.sh [--dry-run] [--log FILE] final --head COMMIT [--early COMMIT] [--old COMMIT]
#   early  A = the head (default 52b6f4ca8), B = 2f4898d83. Builds each side once with `cargo bench --no-run`,
#          keeps both binaries in ~/m10-keep/ with their sha256, runs direct runs in the order A B B A A B.
#          If a side's runs span more than 3% of its mean, or the gap is between +3% and +7%: three more per
#          side, order B A A B B A, all six used. A gap above +5% fires the profile (exit 3).
#   final  three sides in one session: the final head, the kept early-head binary (rebuilt only if the log
#          has no build of that commit with the same `rustc -V`), 2f4898d83 (the same rule); three rounds,
#          a different order each round (F K O / O F K / K O F), three more rounds (F O K / K F O / O K F)
#          if the rule asks for them. The 5% rule is final head against 2f4898d83; early head against final
#          head is reported as the effect of 10.3 and 10.8. At the end it removes everything under /tmp/m10-ab.
#   --dry-run  prints every command in order (also the conditional ones, marked), runs none of them. It reads
#              files and git only; it does not call uptime, ps, rustc, cargo, pmset, shasum or the binaries.
#   --log FILE default: raw-ab.tsv next to this script (date, rustc -V, 1-minute load, commit, label, result).
#
# Every run that enters the rule is a direct run: <binary> --bench messages_400_images with CRITERION_HOME set
# to that side's own directory under /tmp/m10-ab/, from the directory crates/agent of the measuring worktree
# (the directory cargo uses for a bench), output checked for a `time: [low mid high]` line; the value of a run
# is the middle value. No cargo bench run enters the rule. Before the session: load, pmset -g batt and pmset -g
# are logged; mains power and no low power mode are required (exit 7). Before each run: 1-minute load below 3
# and no other cargo or rustc (cap LOAD_WAIT_CAP_SECS, default 900, exit 4). `df -h` before each build; below
# 60 GiB available the script stops (exit 6). Each worktree is removed right after its build is recorded:
# `git worktree remove --force <literal path>`, then the directory; the target of the build is removed after the
# binary is copied, except the target of the 2f4898d83 side in `early` (the user's Q1: kept between the two
# runs). `git worktree list | wc -l` must be the same at the end (exit 7 otherwise). On a stop (any exit but
# 0 and 3) an EXIT trap removes the worktrees and the /tmp/m10-ab directories this run created (literal paths;
# a target kept from an earlier run is left), so the worktree count returns to its start value.
# If the rule fires: the same session, one profile per binary, the head then the old one, with the same command
# (<binary> --bench --profile-time 40 messages_400_images, /usr/bin/sample <pid> 30 -file ~/m10-keep/sample-<mode>-<commit>.txt,
# started 5 s in); nothing more is done on the image case (exit 3).
# Exit codes: 2 usage, 3 the rule fired and the profiles are taken, 4 load cap, 6 disk, 7 pre-check failed or
# sample could not attach, 8 a build or a run failed.
# Uses: bash, python3 (standard library), git, ps, uptime, rustc, cargo, pmset, df, du, shasum, /usr/bin/sample,
# sleep, mkdir, cp, rm, date, tr.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "$HERE" rev-parse --show-toplevel)"
KEEP="$HOME/m10-keep"
LOG="$HERE/raw-ab.tsv"
STATUS_EXCLUDE=':(exclude,glob)openspec/changes/split-runtime-into-kernel-and-extensions/measure-10.1/raw-*'
LOAD_WAIT_CAP_SECS="${LOAD_WAIT_CAP_SECS:-900}"
FEATURES="dashboard-server,oauth,zbus-secret-service,systemd-credentials,remote"
FILTER="messages_400_images"
AB=/tmp/m10-ab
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

RUNS="" # lines "<tag> <low> <mid> <high>" in ms
RUN_NO=0

power_check() {
    local batt pwr
    capture batt pmset -g batt || true
    capture pwr pmset -g || true
    if [ "$DRY" = 1 ]; then
        note "stop (exit 7) unless 'pmset -g batt' says 'AC Power' and 'pmset -g' has neither 'lowpowermode 1' nor 'powermode 1' (low power)"
        append_log "session/pmset-batt" "<pmset -g batt>"
        append_log "session/pmset-g" "<pmset -g, low power mode and power mode lines>"
        return 0
    fi
    append_log "session/pmset-batt" "${batt//$'\n'/ / }"
    append_log "session/pmset-g" "${pwr//$'\n'/ / }"
    [[ "$batt" == *"AC Power"* ]] || die 7 "not on mains power: $batt"
    # this machine's pmset -g names the key `powermode` (0 automatic, 1 low power); older ones `lowpowermode`
    [[ ! "$pwr" =~ (^|[[:space:]])(low)?powermode[[:space:]]+1([^0-9]|$) ]] || die 7 "low power mode is on"
}

lookup_build() { # lookup_build <commit>: the sha256 of the last logged build of that commit with this rustc -V
    python3 - "$LOG" "$1" "$RUSTC_V" << 'PY'
import sys

log, commit, rustc = sys.argv[1:4]
sha = ""
try:
    for line in open(log, encoding="utf-8"):
        f = line.rstrip("\n").split("\t")
        if len(f) >= 6 and f[4] == "build/" + commit and f[1] == rustc:
            for word in f[5].split():
                if word.startswith("sha256="):
                    sha = word[7:]
except FileNotFoundError:
    pass
print(sha)
PY
}

build_side() { # build_side <tag> <commit> [keep-target]: worktree, cargo bench --no-run, copy and hash, remove
    local tag="$1" commit="$2" keep_target="${3:-}" wt="$AB/at-$1" tgt="$AB/target-$1" out="" bin sha csha keep
    keep="$KEEP/turn_step-$commit"
    need_literal "$wt"
    need_literal "$tgt"
    note "build side $tag at $commit (worktree $wt, target $tgt)"
    verify_commit "$commit"
    df_check
    wait_idle
    if [ "$DRY" != 1 ] && [ -e "$wt" ]; then die 7 "$wt exists already"; fi
    if [ -e "$tgt" ]; then note "$tgt exists (kept); it is not removed on a stop"; else track "$tgt"; fi
    track "wt:$wt"
    run git worktree add --detach "$wt" "$commit"
    started "build of side $tag ($commit; output captured, shown only on a failure)"
    if ! capture out bash -c 'cd "$1" && CARGO_TARGET_DIR="$2" exec cargo bench -p querymt-agent --bench turn_step --features "$3" --no-run' _ "$wt" "$tgt" "$FEATURES"; then
        append_log "build/$commit" "BUILD-FAILED side=$tag: ${out//$'\n'/ / }"
        remove_worktree "$wt"
        die 8 "the bench build of $commit failed"
    fi
    if [ "$DRY" = 1 ]; then
        bin="$tgt/release/build/querymt-agent/<hash>/out/turn_step-<hash>"
        note "the executable path is read from the line 'Executable benches/turn_step.rs (<path>)' of the build output (the early A/B's cargo printed <target>/release/build/querymt-agent/<hash>/out/turn_step-<hash>, DEV-222)"
    else
        [[ "$out" =~ Executable\ benches/turn_step\.rs\ \(([^\)]+)\) ]] || die 8 "no 'Executable benches/turn_step.rs (...)' line in the build output"
        bin="${BASH_REMATCH[1]}"
    fi
    run shasum -a 256 "$bin"
    run cp "$bin" "$keep"
    run shasum -a 256 "$keep"
    if [ "$DRY" = 1 ]; then
        sha="<sha256>"
    else
        sha="$(shasum -a 256 "$bin")"
        sha="${sha%% *}"
        csha="$(shasum -a 256 "$keep")"
        [ "${csha%% *}" = "$sha" ] || die 8 "the copy in $KEEP differs from the built binary"
    fi
    append_log "build/$commit" "side=$tag commit=$commit built=$bin kept=$keep sha256=$sha rustc=$RUSTC_V"
    record_size "$tag-worktree" "$wt"
    remove_worktree "$wt"
    if [ "$keep_target" = keep-target ]; then
        note "target $tgt is kept (the user's Q1: the 2f4898d83 target directory stays between the two runs)"
        record_size "$tag-target-kept" "$tgt"
    else
        sized_remove "$tag-target" "$tgt"
    fi
}

ensure_binary() { # ensure_binary <tag> <commit> [keep-target]: reuse the kept binary or build it
    local tag="$1" commit="$2" sha=""
    shift 2
    if [ "$DRY" = 1 ]; then
        note "if $KEEP/turn_step-$commit exists, its sha256 equals the one logged for 'build/$commit' and that line has the same rustc -V: reuse it, no build. Otherwise:"
    else
        sha="$(lookup_build "$commit")"
        if [ -n "$sha" ] && [ -f "$KEEP/turn_step-$commit" ]; then
            local have
            have="$(shasum -a 256 "$KEEP/turn_step-$commit")"
            if [ "${have%% *}" = "$sha" ]; then
                append_log "reuse/$commit" "side=$tag kept=$KEEP/turn_step-$commit sha256=$sha"
                note "reusing the kept binary of $commit"
                return 0
            fi
        fi
    fi
    build_side "$tag" "$commit" "$@"
}

do_run() { # do_run <tag> <commit>: one direct run
    local tag="$1" commit="$2" bin="$KEEP/turn_step-$2" out="" rc=0 vals
    RUN_NO=$((RUN_NO + 1))
    wait_idle
    started "run $RUN_NO: side $tag ($commit; output captured)"
    if [ "$DRY" = 1 ]; then
        show env "CRITERION_HOME=$AB/criterion-$tag" "$bin" --bench "$FILTER"
        note "(cwd: crates/agent of the measuring worktree) the output must have a 'time: [low mid high]' line (else exit 8); the value of the run is the middle one"
        append_log "run$RUN_NO/$tag" "commit=$commit low=<ms> mid=<ms> high=<ms> raw=<the time: line>"
        return 0
    fi
    RUSTC_V="$(rustc -V)"
    [ -e "$AB/criterion-$tag" ] || track "$AB/criterion-$tag"
    out="$(cd "$REPO_ROOT/crates/agent" && env "CRITERION_HOME=$AB/criterion-$tag" "$bin" --bench "$FILTER" 2>&1)" || rc=$?
    vals="$(python3 -c '
import re, sys
text = sys.stdin.read()
unit = {"ns": 1e-6, "us": 1e-3, "\u00b5s": 1e-3, "ms": 1.0, "s": 1e3}
num = r"([0-9.]+)\s*(ns|us|\u00b5s|ms|s)"
m = re.search(r"time:\s*\[\s*" + num + r"\s+" + num + r"\s+" + num + r"\s*\]", text)
if not m:
    sys.exit(1)
g = m.groups()
v = [float(g[i]) * unit[g[i + 1]] for i in (0, 2, 4)]
print("%.4f %.4f %.4f | %s" % (v[0], v[1], v[2], m.group(0)))
' <<< "$out")" || true
    if [ -z "$vals" ] || [ "$rc" -ne 0 ]; then
        append_log "run$RUN_NO/$tag" "commit=$commit FAILED exit=$rc no-time-line-or-bad-exit: ${out//$'\n'/ / }"
        die 8 "run $RUN_NO ($tag) failed or printed no time: line"
    fi
    set -- ${vals%% |*}
    RUNS="$RUNS$tag $1 $2 $3"$'\n'
    append_log "run$RUN_NO/$tag" "commit=$commit low=$1 mid=$2 high=$3 (ms) raw=${vals#*| }"
}

stats() { # stats <A tag> <B tag> <label>: gap (A - B) / B over all runs so far; prints and logs; sets ST
    if [ "$DRY" = 1 ]; then
        note "stats $3: per side the mean of the mid values, spread (max - min) / mean, low/mid/high of every run; gap = (A - B) / B in %, in ms per run and in ms per model request (6 per run); RERUN=1 if a spread is above 3% or the gap is in [+3%, +7%]; SPREAD=1 if a spread is above 3%; FIRE=1 if the gap is above +5%"
        append_log "stats/$3" "<mean, spread, gap, RERUN, FIRE>"
        ST="<stats>"
        return 0
    fi
    ST="$(python3 -c '
import sys
a, b = sys.argv[1], sys.argv[2]
rows = [l.split() for l in sys.stdin.read().splitlines() if l.strip()]
def side(t):
    return [(float(r[1]), float(r[2]), float(r[3])) for r in rows if r[0] == t]
sa, sb = side(a), side(b)
def mean(s):
    return sum(m for _, m, _ in s) / len(s)
def spread(s):
    mids = [m for _, m, _ in s]
    return (max(mids) - min(mids)) / mean(s) * 100
ma, mb = mean(sa), mean(sb)
gap = (ma - mb) / mb * 100
for t, s in ((a, sa), (b, sb)):
    print("side %s: runs=%d mean=%.3f ms spread=%.2f%% runs(low/mid/high)=%s" % (t, len(s), mean(s), spread(s), "; ".join("%.3f/%.3f/%.3f" % r for r in s)))
print("gap (%s - %s) / %s = %+.2f%% = %+.3f ms per run = %+.3f ms per model request" % (a, b, b, gap, ma - mb, (ma - mb) / 6))
print("RERUN=%d" % (1 if spread(sa) > 3 or spread(sb) > 3 or 3 <= gap <= 7 else 0))
print("SPREAD=%d" % (1 if spread(sa) > 3 or spread(sb) > 3 else 0))
print("FIRE=%d" % (1 if gap > 5 else 0))
' "$1" "$2" <<< "$RUNS")"
    printf '%s\n' "$ST"
    append_log "stats/$3" "${ST//$'\n'/ ; }"
}

profile() { # profile <tag> <commit>: <binary> --bench --profile-time 40 <filter>, sampled 30 s from 5 s in
    local tag="$1" commit="$2" bin="$KEEP/turn_step-$2" help="" pid sfile="$KEEP/sample-$MODE-$2.txt"
    note "profile side $tag ($commit)"
    capture help "$bin" --help || true
    if [ "$DRY" = 1 ]; then
        note "if the --help output has no --profile-time: sample during the normal measurement instead and say so (the script then runs: $bin --bench $FILTER)"
    elif [[ "$help" != *"--profile-time"* ]]; then
        append_log "profile/$tag" "NO --profile-time in --help; sampling the normal measurement"
    fi
    wait_idle
    started "profile of side $tag ($commit)"
    if [ "$DRY" = 1 ]; then
        printf '+ env CRITERION_HOME=%s %s --bench --profile-time 40 %s &   # in the background, cwd crates/agent of the measuring worktree\n' "$AB/criterion-$tag" "$bin" "$FILTER"
        show sleep 5
        printf '+ /usr/bin/sample <pid of the bench> 30 -file %s\n' "$sfile"
        note "stop (exit 7) if sample cannot attach; then wait for the bench to end"
        append_log "profile/$tag" "commit=$commit sample=$sfile"
        return 0
    fi
    if [[ "$help" == *"--profile-time"* ]]; then
        (cd "$REPO_ROOT/crates/agent" && exec env "CRITERION_HOME=$AB/criterion-$tag" "$bin" --bench --profile-time 40 "$FILTER" > /dev/null 2>&1) &
    else
        (cd "$REPO_ROOT/crates/agent" && exec env "CRITERION_HOME=$AB/criterion-$tag" "$bin" --bench "$FILTER" > /dev/null 2>&1) &
    fi
    pid=$!
    sleep 5
    kill -0 "$pid" 2> /dev/null || die 7 "the bench of $tag ended before it could be sampled"
    if ! /usr/bin/sample "$pid" 30 -file "$sfile"; then
        kill "$pid" 2> /dev/null || true
        append_log "profile/$tag" "commit=$commit SAMPLE-FAILED"
        die 7 "sample could not attach to the bench of $tag"
    fi
    wait "$pid" || true
    append_log "profile/$tag" "commit=$commit sample=$sfile"
}

run_order() { # run_order <tag:commit>...
    local s
    for s in "$@"; do do_run "${s%%:*}" "${s#*:}"; done
}

cleanup() { # cleanup <keep-old-target|remove-all> <side tags of this session>...
    local mode="$1" t
    shift
    for t in "$@"; do sized_remove "criterion-$t" "$AB/criterion-$t"; done
    if [ "$mode" = remove-all ]; then
        sized_remove "target-old" "$AB/target-old"
        need_literal "$AB"
        run rmdir "$AB"
    fi
}

preflight() {
    cd "$REPO_ROOT"
    note "ab-runner.sh $MODE; dry-run=$DRY; worktree $REPO_ROOT; log $LOG; keep directory $KEEP"
    check_env
    no_dot_cargo
    COMMIT="$(git rev-parse --short=9 HEAD)"
    WT_BEFORE="$(wt_count)"
    note "measuring worktree commit $COMMIT; git worktree list | wc -l = $WT_BEFORE (must be the same at the end)"
    if [ "$DRY" = 1 ]; then show rustc -V; else RUSTC_V="$(rustc -V)"; fi
    if [ ! -e "$AB" ]; then track "$AB"; fi
    run mkdir -p "$KEEP" "$AB"
    check_clean
    wait_idle
    power_check
    append_log "session/start" "mode=$MODE worktrees=$WT_BEFORE"
}

finish() { # finish <exit code>
    if [ "$DRY" = 1 ]; then
        show git worktree list
        note "stop (exit 7) if 'git worktree list | wc -l' is not $WT_BEFORE"
        note "a real run exits $1 here (3 = the rule fired); the dry run exits 0"
        exit 0
    else
        [ "$(wt_count)" = "$WT_BEFORE" ] || die 7 "git worktree list | wc -l changed: $WT_BEFORE -> $(wt_count)"
        check_clean
        append_log "session/end" "worktrees=$(wt_count)"
    fi
    exit "$1"
}

mode_early() {
    local A="head:$HEAD_C" B="old:$OLD_C" rc=0
    preflight
    ensure_binary head "$HEAD_C"
    ensure_binary old "$OLD_C" keep-target
    note "first rounds, order A B B A A B (A = head $HEAD_C, B = $OLD_C)"
    run_order "$A" "$B" "$B" "$A" "$A" "$B"
    stats head old early-6
    if [ "$DRY" = 1 ] || [[ "$ST" == *"RERUN=1"* ]]; then
        note "(only if RERUN=1) three more per side in the same session, order B A A B B A; all six runs are used"
        run_order "$B" "$A" "$A" "$B" "$B" "$A"
        stats head old early-all
    fi
    if [ "$DRY" = 1 ] || [[ "$ST" == *"FIRE=1"* ]]; then
        note "(only if FIRE=1, a gap above +5% over all runs) the profiles, the head and then the old binary, nothing else on the image case"
        profile head "$HEAD_C"
        profile old "$OLD_C"
        rc=3
    fi
    cleanup keep-old-target head old
    finish "$rc"
}

mode_final() {
    local F="final:$HEAD_C" K="early:$EARLY_C" O="old:$OLD_C" rc=0
    preflight
    ensure_binary final "$HEAD_C"
    ensure_binary early "$EARLY_C"
    ensure_binary old "$OLD_C" keep-target
    note "three rounds, each side once per round, a different order each round (F = final head $HEAD_C, K = kept early head $EARLY_C, O = $OLD_C)"
    run_order "$F" "$K" "$O"
    run_order "$O" "$F" "$K"
    run_order "$K" "$O" "$F"
    stats final old final-9
    local rule="$ST"
    stats final early final-vs-early-9
    if [ "$DRY" = 1 ] || [[ "$rule" == *"RERUN=1"* ]] || [[ "$ST" == *"SPREAD=1"* ]]; then
        note "(only if RERUN=1 of final against $OLD_C, or the kept early head's runs span more than 3%) three more rounds in the same session: F O K / K F O / O K F"
        run_order "$F" "$O" "$K"
        run_order "$K" "$F" "$O"
        run_order "$O" "$K" "$F"
        stats final old final-all
        rule="$ST"
        stats final early final-vs-early-all
    fi
    if [ "$DRY" = 1 ] || [[ "$rule" == *"FIRE=1"* ]]; then
        note "(only if FIRE=1, final head against $OLD_C above +5%) the profiles, the final head and then the old binary, nothing else on the image case"
        profile final "$HEAD_C"
        profile old "$OLD_C"
        rc=3
    fi
    cleanup remove-all final early old
    finish "$rc"
}

MODE=""
HEAD_C=""
EARLY_C="52b6f4ca8"
OLD_C="2f4898d83"
while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run) DRY=1 ;;
        --log) LOG="$2"; shift ;;
        --head) HEAD_C="$2"; shift ;;
        --early) EARLY_C="$2"; shift ;;
        --old) OLD_C="$2"; shift ;;
        -h | --help) usage; exit 0 ;;
        early | final) MODE="$1" ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
case "$MODE" in
    early) [ -n "$HEAD_C" ] || HEAD_C="52b6f4ca8"; mode_early ;;
    final) [ -n "$HEAD_C" ] || { usage >&2; die 2 "final needs --head COMMIT"; }; mode_final ;;
    *) usage >&2; exit 2 ;;
esac
