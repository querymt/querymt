#!/usr/bin/env bash
# Task 10.8 (openspec change split-runtime-into-kernel-and-extensions): the X/Y session runner.
# Written for this task only (the user's 10.8 answers Q4, Q5, Q9, E3; deviations.md DEV-232, DEV-234, DEV-235).
# Nothing in measure-10.1/ is used or edited; the helper block below is a copy of its helper text.
#
# Variants. X = the commit given by --x (commit 5 of the 10.8 order: everything committed so far, the hack as it
# is). Y = X plus one patch, y-exclusion.patch next to this script (.config/hakari.toml exclusion of kameo, libp2p,
# libp2p-iroh, iroh, iroh-relay, iroh-metrics, noq, noq-proto, plus the hack and Cargo.lock that `cargo hakari
# generate` produced from it), applied with `git apply` in a /tmp worktree; its sha256 must equal Y_PATCH_SHA256
# below (exit 7 otherwise) and is logged with `git diff --stat`. No branch and no commit carries the exclusion.
#
# Usage: runner.sh [--dry-run] [--log FILE] --x COMMIT deciding (1|2|3|4|all)
#        runner.sh [--dry-run] [--log FILE] --x COMMIT deciding extra-X|extra-Y --n N
#        runner.sh [--dry-run] [--log FILE] --x COMMIT sccache (1|2|3|4|all)
#   deciding   the deciding sessions, NO compiler cache, order 1 X, 2 Y, 3 Y, 4 X (Q5 points 1 to 3). Every
#              measured command runs as `/usr/bin/time -l env -u RUSTC_WRAPPER -u CARGO_BUILD_RUSTC_WRAPPER
#              CARGO_TARGET_DIR=<target> CARGO_NET_OFFLINE=true cargo <alias> --no-run`. One session:
#                an empty target; cold `cargo t-kernel --no-run`, `cargo t-mesh --no-run`, `cargo t-agent --no-run`;
#                the kernel probe (crates/agent-kernel/src/agent/session_actor.rs:53, one line inserted after the
#                line, as scripts/measure-agent-edit-loop.sh "shift" does), then `t-kernel --no-run` and
#                `t-mesh --no-run` (Wk), the probe reverted, `git status --short` checked;
#                the warm-up (the user's 10.8 Ws answer): `t-kernel --no-run` then `t-mesh --no-run` with nothing
#                edited, logged as `<session>/Wk-revert/<alias>`; it enters neither Wk nor Ws nor the Q4 rule, and
#                there is none after the services probe is reverted (no modification time is restored instead);
#                the services probe (crates/agent-services/src/worktree/service.rs:103), the same two commands, the
#                probe reverted, `git status --short` checked; then `du -sh` of the target, and its removal.
#              Before each session: no cargo config in effect names rustc-wrapper (exit 7), CARGO_INCREMENTAL unset
#              (exit 7), RUSTC_WORKSPACE_WRAPPER and CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER unset (exit 7), the sccache server already running (exit 7; the script never starts, stops, restarts or
#              reconfigures it, it only runs `sccache --show-stats`). `Compile requests` of `sccache --show-stats`
#              is logged before and after each session and must not move (exit 9 if it does).
#   extra      a third session of a variant (the user's 10.8 mean answer point 2), only if `decide.py --needs-third
#              <X|Y>` says its two sessions differ by more than 10% on a command (exit 7 otherwise); at most one per
#              variant. --n gives its number (5 or more). It is MANDATORY: `deciding all` and `deciding 4` run it by
#              themselves after session 4 (X as session 5, Y as session 6, X first), each when that command exits 0,
#              after the space stop below; any exit other than 0 or 1 stops the run (exit 7)
#              (the dry run shows the check and the notes, not the sessions: see dry-run-extra.txt for one).
#              Whenever a third session was run or was needed and not run, decide.py's outcome is "stop and report".
#   sccache    four sessions, order 1 X, 2 Y, 3 Y, 4 X, cold commands only (the three above, no warm cells), the
#              wrapper as the environment has it (RUSTC_WRAPPER must be sccache, exit 7). The first session of each
#              variant is the warm-up and is recorded, the second is the measured one. `sccache --show-stats` is
#              recorded before and after each session.
#   --dry-run  prints every command in order (also the conditional ones, marked), runs none of them. It reads files
#              and git only (the probe lines are checked, the patch hash is computed); it does not run uptime, ps,
#              rustc, cargo, sccache, pmset, df or du.
#   --log FILE default: raw-deciding.tsv (deciding, extra) or raw-sccache.tsv (sccache) next to this script. One line
#              per run, tab-separated: date, rustc -V, 1-minute load, commit, variant, label, result. The sccache
#              statistics are appended in full to raw-sccache-stats.txt next to the log.
#
# Rules (the user's Q5 answers and the 10.1 rules): 1-minute load below 3 and no other cargo, rustc, rustdoc or
# nextest process before every measured command (wait up to LOAD_WAIT_CAP_SECS, default 900, then exit 4, nothing
# measured); mains power and no low power mode (pmset -g batt, pmset -g: `powermode` and `lowpowermode`; exit 7;
# logged at the start of each session and checked again before every measured command); in every session
# CARGO_BUILD_BUILD_DIR unset and no cargo config naming build-dir (exit 7: the intermediates stay in the target);
# df stop below 60 GiB available on /tmp before each session (exit 6) and, when another session follows in this run,
# a stop (exit 6) if the space available after the removal minus this session's du of the target is below 60 GiB
# (the user's rule is "after the first session"; this script applies it after every session that has a successor,
# a stricter form); removals only of literal /tmp/m10-8-* paths (need_literal; no glob, no git worktree prune);
# CARGO_NET_OFFLINE=true; /usr/bin/time -l; `git worktree list | wc -l` the same before and after (exit 7). For every
# command the list of `Compiling querymt-*` lines is logged (Q4 point 5), and every Compiling line as name@version
# (`compiling=[...]`; kameo and the third-party crates), and the Compiling lines without a path, the registry and
# git crates, as `third=[...]` (decide.py lists from them the third-party crates compiled again in a t-mesh or
# t-agent step, the user's 10.8 verify point 2). A failed command is logged and stops the
# run (exit 8); the EXIT trap removes the worktrees and /tmp/m10-8-* paths this run created. A session's
# session/end line is written once the session is complete and its sccache check passed, before the space stop.
# --log must be measure-10.8/raw-* or under /tmp (exit 2): the clean check ignores only measure-10.8/raw-*.
# Exit codes: 2 usage, 4 load cap, 5 dirty worktree, 6 disk, 7 pre-check failed, 8 a command failed, 9 sccache moved.
# Uses: bash, python3 (standard library), git, ps, uptime, rustc, cargo (also `cargo hakari --version` and
# `cargo nextest --version`, Q4 point 10), sccache, pmset, df, du, shasum,
# /usr/bin/time, sleep, mkdir, cp, rm, touch, date, tr, sed.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "$HERE" rev-parse --show-toplevel)"
LOG=""
STATS_TXT="$HERE/raw-sccache-stats.txt"
PATCH="$HERE/y-exclusion.patch"
Y_PATCH_SHA256="4d6ff8bcc94afedf8817ead1a068ab20cbac5e0063a9a931fda01f895e54f322"
Y_EXPECT_STATUS=" M .config/hakari.toml
 M Cargo.lock
 M crates/workspace-hack/Cargo.toml"
STATUS_EXCLUDE=':(exclude,glob)openspec/changes/split-runtime-into-kernel-and-extensions/measure-10.8/raw-*'
LOAD_WAIT_CAP_SECS="${LOAD_WAIT_CAP_SECS:-900}"
DRY=0
LOAD="<load>"
RUSTC_V="<rustc -V>"
COMMIT="<commit>"
VAR="-"
TAB=$'\t'

# ---- common helpers (the text of the 10.1 scripts; the log line has one more column, the variant) ----
q() { printf '%q ' "$@"; }
show() { # one command, quoted; a `bash -c '<script>' _ args` is shown with its script readable
    local s
    if [ "$1" = bash ] && [ "${2:-}" = -c ]; then
        s="$(q "${@:4}")"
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
check_clean() { # the measuring worktree (it holds this script and the raw logs)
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
        line="<date>${TAB}${RUSTC_V}${TAB}${LOAD}${TAB}${COMMIT}${TAB}${VAR}${TAB}$1${TAB}$2"
        printf '+ append to %s: %s\n' "${LOG#"$REPO_ROOT"/}" "$line"
    else
        line="$(date +%Y-%m-%dT%H:%M:%S%z)${TAB}${RUSTC_V}${TAB}${LOAD}${TAB}${COMMIT}${TAB}${VAR}${TAB}$1${TAB}$2"
        printf '%s\n' "$line" >> "$LOG"
    fi
}
# ---- end of the common helpers ----

# ---- build and removal helpers (the text of the 10.1 scripts, the path rule narrowed to /tmp/m10-8-*) ----
need_literal() { # a path this script removes or creates must be a literal /tmp/m10-8-* path: no glob, no ..
    [[ "$1" =~ ^/tmp/m10-8-[A-Za-z0-9._/-]+$ ]] && [[ "$1" != *..* ]] || die 7 "refusing to use the path '$1'"
}
df_check() { # df -h before each session; below 60 GiB available: stop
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
no_dot_cargo() { # no .cargo directory in /tmp or /private (a config there would reach the /tmp builds)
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
CREATED="" # literal /tmp/m10-8-* paths this run created (worktrees as wt:<path>); removed by on_exit after a stop
track() { if [ "$DRY" != 1 ]; then CREATED="$CREATED $1"; fi; }
on_exit() { # any exit other than 0: remove the worktrees, then the paths this run created
    local rc=$? p
    trap - EXIT
    if [ "$DRY" != 1 ] && [ "$rc" != 0 ] && [ -n "$CREATED" ]; then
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

power_check() {
    local batt pwr
    capture batt pmset -g batt || die 7 "pmset -g batt failed: $batt"
    capture pwr pmset -g || die 7 "pmset -g failed: $pwr"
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

power_quiet() { # before every measured command: still on mains power, no low power mode (exit 7); not logged
    if [ "$DRY" = 1 ]; then
        note "power: stop (exit 7) unless pmset -g batt says 'AC Power' and pmset -g has no 'powermode 1' / 'lowpowermode 1'"
        return 0
    fi
    local batt pwr
    batt="$(pmset -g batt 2>&1)" || die 7 "pmset -g batt failed: $batt"
    pwr="$(pmset -g 2>&1)" || die 7 "pmset -g failed: $pwr"
    [[ "$batt" == *"AC Power"* ]] || die 7 "not on mains power before $SESS-$VAR: $batt"
    [[ ! "$pwr" =~ (^|[[:space:]])(low)?powermode[[:space:]]+1([^0-9]|$) ]] || die 7 "low power mode is on before $SESS-$VAR"
}

sccache_running() { # the server must already run; this script never starts, stops, restarts or reconfigures it
    if [ "$DRY" = 1 ]; then
        note "stop (exit 7) unless a process named sccache is in ps (the server is not started, stopped, restarted or reconfigured by this script)"
        return 0
    fi
    local c b found=0
    while read -r c; do
        b="${c##*/}"
        if [ "$b" = sccache ]; then found=1; fi
    done < <(ps -axo comm=)
    [ "$found" = 1 ] || die 7 "no sccache process in ps: the server is not running and this script does not start it"
}

CR_BEFORE=""
sccache_stats() { # sccache_stats <before|after>: full text to raw-sccache-stats.txt, key figures to the log
    local when="$1" st="" key="" line cr=""
    capture st sccache --show-stats || die 8 "sccache --show-stats failed: $st"
    if [ "$DRY" = 1 ]; then
        printf '+ append the full text to %s under the header "== %s %s"\n' "${STATS_TXT#"$REPO_ROOT"/}" "$SESS-$VAR" "$when"
        append_log "sccache/$when" "<Compile requests, Cache hits, Cache misses, Cache hits rate, Cache errors>"
        if [ "$KIND" = d ]; then note "Compile requests before and after the session must be equal (exit 9 otherwise; nothing is stopped or reconfigured)"; fi
        return 0
    fi
    printf '== %s-%s %s (%s, %s)\n%s\n\n' "$SESS" "$VAR" "$when" "$(date +%Y-%m-%dT%H:%M:%S%z)" "$RUSTC_V" "$st" >> "$STATS_TXT"
    while IFS= read -r line; do
        case "$line" in
            # "Compile requests executed" also begins with "Compile requests ": it is logged, but the check reads the
            # "Compile requests" line itself (Q5 point 2)
            "Compile requests executed"*) key="$key | $(printf '%s' "$line" | tr -s ' ')" ;;
            "Compile requests "*) cr="$(printf '%s' "$line" | tr -s ' ')"; key="$key | $cr" ;;
            "Cache hits "* | "Cache misses "* | "Cache errors "* | "Non-cacheable"*) key="$key | $(printf '%s' "$line" | tr -s ' ')" ;;
        esac
    done <<< "$st"
    append_log "sccache/$when" "${key# | }"
    if [ "$when" = before ]; then
        CR_BEFORE="$cr"
    elif [ "$KIND" = d ] && [ "$cr" != "$CR_BEFORE" ]; then
        append_log "sccache/MOVED" "before: ${CR_BEFORE} after: ${cr}"
        SCCACHE_MOVED=1
    fi
}
SCCACHE_MOVED=0

config_wrapper_check() { # no cargo config in effect names rustc-wrapper (deciding sessions) or build-dir (all sessions)
    if [ "$DRY" = 1 ]; then
        note "stop (exit 7) if a cargo config names $(if [ "$NOCACHE" = 1 ]; then printf 'rustc-wrapper or '; fi)build-dir: .cargo/config.toml or .cargo/config of the session worktree and of every parent directory up to /, \$CARGO_HOME (default ~/.cargo) config.toml and config; the patterns are $(if [ "$NOCACHE" = 1 ]; then printf 'rustc[-_](workspace[-_])?wrapper and '; fi)build[-_]dir, read by python3"
        return 0
    fi
    python3 - "$WT" "$NOCACHE" << 'PY' || die 7 "the cargo config check failed (above)"
import os
import re
import sys

wt = os.path.realpath(sys.argv[1])
# build-dir (cargo 1.91+) would put the intermediates outside the empty session target: stop in every session;
# rustc-wrapper only in the deciding (no-cache) sessions
exprs = [r"build[-_]dir"] + ([r"rustc[-_](workspace[-_])?wrapper"] if sys.argv[2] == "1" else [])
pat = re.compile("|".join(exprs), re.I)
dirs = []
d = wt
while True:
    dirs.append(os.path.join(d, ".cargo"))
    parent = os.path.dirname(d)
    if parent == d:
        break
    d = parent
dirs.append(os.environ.get("CARGO_HOME") or os.path.expanduser("~/.cargo"))
bad = []
seen = []
for d in dirs:
    for name in ("config.toml", "config"):
        p = os.path.join(d, name)
        if p in seen or not os.path.isfile(p):
            continue
        seen.append(p)
        for n, line in enumerate(open(p, encoding="utf-8", errors="replace"), 1):
            if pat.search(line) and not line.lstrip().startswith("#"):
                bad.append("%s:%d: %s" % (p, n, line.strip()))
print("cargo configs read: " + (", ".join(seen) or "none"))
if bad:
    sys.exit("STOP (7): a cargo config names rustc-wrapper or build-dir:\n" + "\n".join(bad))
PY
}

# ---- one measured command ----
SESS=""
KIND=""
NOCACHE=1
WT=""
TGT=""

parse_result() { # stdin: the output of the command and of /usr/bin/time -l; one line out
    python3 -c '
import re, sys
t = sys.stdin.read()
t = re.sub(r"\x1b\[[0-9;]*m", "", t)
m = re.search(r"([0-9.]+)\s+real\s+([0-9.]+)\s+user\s+([0-9.]+)\s+sys", t)
r = re.search(r"(\d+)\s+maximum resident set size", t)
comp = re.findall(r"^\s*Compiling (querymt-\S+) v", t, re.M)
all_ = ["%s@%s" % x for x in re.findall(r"^\s*Compiling (\S+) v(\S+)", t, re.M)]
# third-party = a Compiling line without a path (a workspace crate is shown as `Compiling name vX (/path)`)
third = ["%s@%s" % (n, v) for n, v, rest in re.findall(r"^\s*Compiling (\S+) v(\S+)(.*)$", t, re.M) if "(/" not in rest]
head = "wall=%ss user=%ss sys=%ss max_rss_bytes=%s (%.2f GiB)" % (m.group(1), m.group(2), m.group(3), r.group(1), int(r.group(1)) / 2**30) if m and r else "no-time-l-output"
# compiling=[...]: every Compiling line, name@version (kameo of Q4 point 5 and the third-party crates are not querymt-*)
print("%s compiled_total=%d querymt_compiled=%d [%s] compiling=[%s] third=[%s]" % (head, len(all_), len(comp), ",".join(comp), ",".join(all_), ",".join(third)))
'
}

timed() { # timed <cell/command label> <cargo alias> : one measured command in the session worktree
    local label="$1" alias="$2" out="" rc=0 res
    wait_idle
    power_quiet
    started "$SESS-$VAR $label (output captured)"
    if [ "$DRY" = 1 ]; then
        if [ "$NOCACHE" = 1 ]; then
            show bash -c 'cd "$1" && shift && exec /usr/bin/time -l "$@"' _ "$WT" env -u RUSTC_WRAPPER -u CARGO_BUILD_RUSTC_WRAPPER "CARGO_TARGET_DIR=$TGT" CARGO_NET_OFFLINE=true cargo "$alias" --no-run
        else
            show bash -c 'cd "$1" && shift && exec /usr/bin/time -l "$@"' _ "$WT" env "CARGO_TARGET_DIR=$TGT" CARGO_NET_OFFLINE=true cargo "$alias" --no-run
        fi
        append_log "$SESS/$label" "wall=<s> user=<s> sys=<s> max_rss_bytes=<bytes> compiled_total=<n> querymt_compiled=<n> [<Compiling querymt-* names>] compiling=[<every Compiling line, name@version>] third=[<those without a path>] exit=0"
        return 0
    fi
    RUSTC_V="$(rustc -V)"
    if [ "$NOCACHE" = 1 ]; then
        out="$(bash -c 'cd "$1" && shift && exec /usr/bin/time -l "$@"' _ "$WT" env -u RUSTC_WRAPPER -u CARGO_BUILD_RUSTC_WRAPPER "CARGO_TARGET_DIR=$TGT" CARGO_NET_OFFLINE=true cargo "$alias" --no-run 2>&1)" || rc=$?
    else
        out="$(bash -c 'cd "$1" && shift && exec /usr/bin/time -l "$@"' _ "$WT" env "CARGO_TARGET_DIR=$TGT" CARGO_NET_OFFLINE=true cargo "$alias" --no-run 2>&1)" || rc=$?
    fi
    res="$(parse_result <<< "$out")"
    if [ "$rc" -ne 0 ]; then
        append_log "$SESS/$label" "FAILED exit=$rc $res; last lines: $(printf '%s\n' "$out" | tail -n 20 | tr '\n' '|')"
        die 8 "the command failed (exit $rc): $SESS-$VAR $label"
    fi
    append_log "$SESS/$label" "$res exit=0"
}

# ---- the session worktree (X, or Y = X + the patch) ----
check_wt_status() { # the session worktree: empty for X, exactly the three patch files for Y
    local want="" s
    if [ "$VAR" = Y ]; then want="$Y_EXPECT_STATUS"; fi
    if [ "$DRY" = 1 ]; then
        show git -C "$WT" status --short
        if [ "$VAR" = Y ]; then note "stop (exit 5) unless that output is exactly the three lines of the patch: ${Y_EXPECT_STATUS//$'\n'/ | }"; else note "stop (exit 5) if that output is not empty"; fi
        return 0
    fi
    s="$(git -C "$WT" status --short)"
    [ "$s" = "$want" ] || die 5 "git status --short of $WT is not as expected: '$s'"
}

prepare_worktree() {
    local out
    need_literal "$WT"
    need_literal "$TGT"
    if [ "$DRY" != 1 ] && { [ -e "$WT" ] || [ -e "$TGT" ]; }; then die 7 "$WT or $TGT exists already"; fi
    track "$TGT"
    track "wt:$WT"
    run git worktree add --detach "$WT" "$X_COMMIT"
    if [ "$VAR" = Y ]; then
        if [ "$DRY" = 1 ]; then
            show shasum -a 256 "$PATCH"
            note "stop (exit 7) unless the sha256 equals Y_PATCH_SHA256 = $Y_PATCH_SHA256 (this dry run computed it: $(shasum -a 256 "$PATCH" | cut -d' ' -f1))"
            append_log "patch/sha256" "<sha256 of y-exclusion.patch> (expected $Y_PATCH_SHA256)"
            show git -C "$WT" apply "$PATCH"
            capture out git -C "$WT" diff --stat
            append_log "patch/diffstat" "<git diff --stat of the worktree>"
        else
            out="$(shasum -a 256 "$PATCH")"
            out="${out%% *}"
            [ "$out" = "$Y_PATCH_SHA256" ] || die 7 "the sha256 of $PATCH is $out, expected $Y_PATCH_SHA256"
            append_log "patch/sha256" "$out"
            git -C "$WT" apply "$PATCH"
            out="$(git -C "$WT" diff --stat)"
            append_log "patch/diffstat" "${out//$'\n'/ / }"
        fi
    fi
    check_wt_status
}

# ---- the probes (the same lines and the same edit as 10.1: one line inserted after the probe line) ----
PF=""
PL=""
PN=""
BAK=""
probe_def() {
    case "$1" in
        kernel) PF=crates/agent-kernel/src/agent/session_actor.rs; PL=53; PN="fn parse_transport_model_id(" ;;
        services) PF=crates/agent-services/src/worktree/service.rs; PL=103; PN="fn fresh(" ;;
        *) die 2 "unknown probe $1" ;;
    esac
}
probe_check() { # prints the text of the probed line (in the session worktree; the dry run reads the measuring worktree); stops (7) unless it is a single-line fn ... { in production code
    local root="$WT"
    if [ "$DRY" = 1 ]; then root="$REPO_ROOT"; fi
    python3 - "$1" "$root/$PF" "$PL" "$PN" << 'PY' || die 7 "the probe line check failed (above)"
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
probe_apply() { # probe_apply <kernel|services>: backup, then one line inserted after line PL
    probe_def "$1"
    probe_check "$1"
    BAK="/tmp/m10-8-$SESS-$VAR-probe-$1.bak"
    need_literal "$BAK"
    if [ "$DRY" = 1 ]; then
        show cp -p "$WT/$PF" "$BAK"
        note "the probe edit: python3 inserts the line '<indent of line $PL>    let _qmt_probe = <stamp>u64;' after line $PL of $PF (shift mode of scripts/measure-agent-edit-loop.sh)"
        append_log "probe/$1" "applied $PF:$PL"
        return 0
    fi
    track "$BAK"
    cp -p "$WT/$PF" "$BAK"
    python3 - "$WT/$PF" "$PL" << 'PY'
import re, sys, time

path, n = sys.argv[1], int(sys.argv[2])
with open(path, encoding="utf-8") as fh:
    lines = fh.read().split("\n")
indent = re.match(r"\s*", lines[n - 1]).group(0) + "    "
stamp = int(time.time() * 1000) % 1_000_000_000
lines.insert(n, indent + "let _qmt_probe = %du64;" % stamp)
with open(path, "w", encoding="utf-8") as fh:
    fh.write("\n".join(lines))
PY
    append_log "probe/$1" "applied $PF:$PL"
}
probe_revert() { # probe_revert <kernel|services>: restore the file (a fresh mtime, as the measure script does), check git status
    if [ "$DRY" = 1 ]; then
        show cp "$BAK" "$WT/$PF"
        show touch "$WT/$PF"
        show rm -f "$BAK"
    else
        cp "$BAK" "$WT/$PF"
        touch "$WT/$PF"
        rm -f "$BAK"
    fi
    append_log "probe/$1" "reverted $PF:$PL"
    check_wt_status
}

cold_commands() {
    timed cold/t-kernel t-kernel
    timed cold/t-mesh t-mesh
    timed cold/t-agent t-agent
}

warm_cells() {
    local p
    for p in kernel services; do
        note "warm cell: the $p probe, then t-kernel --no-run and t-mesh --no-run (summed wall is W$(if [ "$p" = kernel ]; then printf k; else printf s; fi)); the probe is reverted after both"
        probe_apply "$p"
        timed "probe-$p/t-kernel" t-kernel
        timed "probe-$p/t-mesh" t-mesh
        probe_revert "$p"
        if [ "$p" = kernel ]; then
            # the user's 10.8 Ws answer: after the kernel probe is reverted and `git status --short` is checked, a
            # warm-up before the services probe. It is a second kernel-edit rebuild (the revert gives the file a fresh
            # modification time): its two wall times are logged as Wk-revert, not used by Wk, Ws or the Q4 rule.
            # `timed` waits (load below 3, no other cargo, rustc, rustdoc or nextest process) before each command, so
            # the wait applies before the warm-up and again before the measured Ws commands. No warm-up after the
            # services revert, and no modification time is restored instead of warming up.
            note "warm-up (Wk-revert; outside Wk and Ws, not used by the Q4 rule): t-kernel --no-run then t-mesh --no-run, nothing edited, before the services probe"
            timed "Wk-revert/t-kernel" t-kernel
            timed "Wk-revert/t-mesh" t-mesh
        fi
    done
    note "no warm-up after the services probe is reverted: the session ends here"
}

session() { # session <kind d|s> <n> <variant X|Y> <more-follows 0|1>
    KIND="$1"
    VAR="$3"
    local n="$2" more="$4" tgt_kb=0 kb
    SESS="$KIND$n"
    WT="/tmp/m10-8-$SESS-$VAR"
    TGT="$WT-target"
    if [ "$KIND" = d ]; then NOCACHE=1; else NOCACHE=0; fi
    note "session $SESS: variant $VAR, commit $X_COMMIT$(if [ "$VAR" = Y ]; then printf ' + y-exclusion.patch'; fi), $(if [ "$NOCACHE" = 1 ]; then printf 'no compiler cache (env -u RUSTC_WRAPPER -u CARGO_BUILD_RUSTC_WRAPPER on every measured command)'; else printf 'wrapper as the environment has it; cold commands only'; fi)"
    note "worktree $WT, empty target $TGT"
    if [ "$DRY" = 1 ]; then show rustc -V; else RUSTC_V="$(rustc -V)"; fi
    check_clean
    no_dot_cargo
    if [ -n "${CARGO_INCREMENTAL+x}" ]; then
        if [ "$DRY" != 1 ]; then die 7 "CARGO_INCREMENTAL is set ('$CARGO_INCREMENTAL'); it must stay unset"; fi
    fi
    note "CARGO_INCREMENTAL must be unset (exit 7 otherwise)"
    if [ -n "${CARGO_BUILD_BUILD_DIR:-}" ] && [ "$DRY" != 1 ]; then die 7 "CARGO_BUILD_BUILD_DIR is set ('$CARGO_BUILD_BUILD_DIR'): the intermediates would not be in the empty target"; fi
    note "CARGO_BUILD_BUILD_DIR must be unset (exit 7 otherwise)"
    if [ "$NOCACHE" = 1 ]; then
        note "the environment's RUSTC_WRAPPER is not used: every measured command removes it with env -u"
        # a workspace wrapper (a cache for the workspace members) is not removed by the user's env -u form: stop instead
        if [ -n "${RUSTC_WORKSPACE_WRAPPER:-}${CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER:-}" ] && [ "$DRY" != 1 ]; then die 7 "RUSTC_WORKSPACE_WRAPPER or CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER is set"; fi
        note "RUSTC_WORKSPACE_WRAPPER and CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER must be unset (exit 7 otherwise)"
    else
        case "${RUSTC_WRAPPER:-}" in
            sccache | */sccache) note "RUSTC_WRAPPER=$RUSTC_WRAPPER" ;;
            *) if [ "$DRY" = 1 ]; then note "stop (exit 7) unless RUSTC_WRAPPER is sccache"; else die 7 "RUSTC_WRAPPER must be sccache for the sccache sessions; it is '${RUSTC_WRAPPER:-}'"; fi ;;
        esac
    fi
    sccache_running
    df_check
    wait_idle
    power_check
    append_log "session/start" "session=$SESS commit=$X_COMMIT worktrees=$WT_BEFORE no_cache=$NOCACHE"
    prepare_worktree
    config_wrapper_check
    sccache_stats before
    cold_commands
    if [ "$KIND" = d ]; then warm_cells; fi
    record_size "$SESS-target" "$TGT"
    if [ "$DRY" != 1 ] && [ -e "$TGT" ]; then
        kb="$(du -sk "$TGT")"
        tgt_kb="${kb%%[[:space:]]*}"
    fi
    sccache_stats after
    run rm -rf "$TGT"
    remove_worktree "$WT"
    if [ "$SCCACHE_MOVED" = 1 ]; then die 9 "Compile requests of sccache moved during $SESS (before: $CR_BEFORE); the session is not valid; stopping"; fi
    # the session is complete and valid here: the space stop below is about the next session, so it must not
    # leave this one without its session/end line (decide.py uses only sessions that have one)
    append_log "session/end" "session=$SESS"
    LAST_TGT_KB="$tgt_kb"
    if [ "$more" = 1 ]; then space_before_next; fi
}

LAST_TGT_KB=0 # du -sk of the last session's target (KiB), for the space stop before a session that follows it
space_before_next() { # after a session, before the next one in this run: available minus the last target >= 60 GiB
    local kb avail
    if [ "$DRY" = 1 ]; then
        show df -k /tmp
        note "stop (exit 6) if the available space after the removal minus this session's du of the target (du -sk, in KiB) is below 60 GiB (62914560 KiB)"
    else
        kb="$(df -k /tmp | sed -n 2p)"
        set -- $kb
        avail="$4"
        append_log "session/space" "available_kib=$avail target_kib=$LAST_TGT_KB"
        [ $((avail - LAST_TGT_KB)) -ge 62914560 ] || die 6 "available $avail KiB minus the target's $LAST_TGT_KB KiB is below 60 GiB; stopping before the next session"
    fi
}

preflight() {
    cd "$REPO_ROOT"
    note "runner.sh $MODE $WHICH; dry-run=$DRY; measuring worktree $REPO_ROOT; log $LOG"
    verify_commit "$X_COMMIT"
    if [ "$DRY" != 1 ]; then
        COMMIT="$(git rev-parse --short=9 "$X_COMMIT^{commit}")"
        X_COMMIT="$COMMIT"
    else
        COMMIT="$X_COMMIT"
    fi
    unset CARGO_TARGET_DIR
    if [ -x /opt/homebrew/bin/python3.15 ]; then
        export PYO3_PYTHON="${PYO3_PYTHON:-/opt/homebrew/bin/python3.15}"
        note "PYO3_PYTHON=$PYO3_PYTHON (as in 10.1 and 8.10)"
    fi
    # Q4 point 10: `cargo hakari --version` and `cargo nextest --version` first; stop if either fails
    if [ "$DRY" = 1 ]; then
        show cargo hakari --version
        show cargo nextest --version
        note "stop (exit 7) if either fails"
    else
        cargo hakari --version > /dev/null || die 7 "cargo hakari is not available"
        cargo nextest --version > /dev/null || die 7 "cargo nextest is not available"
    fi
    WT_BEFORE="$(wt_count)"
    note "X = commit $X_COMMIT; git worktree list | wc -l = $WT_BEFORE (must be the same at the end)"
    if [ "$DRY" = 1 ]; then show git worktree list; fi
}

finish() {
    if [ "$DRY" = 1 ]; then
        show git worktree list
        note "stop (exit 7) if 'git worktree list | wc -l' is not $WT_BEFORE"
        note "done"
        exit 0
    fi
    [ "$(wt_count)" = "$WT_BEFORE" ] || die 7 "git worktree list | wc -l changed: $WT_BEFORE -> $(wt_count)"
    check_clean
    note "git worktree list | wc -l = $(wt_count)"
    note "done"
    exit 0
}

ORDER="X Y Y X"

mandatory_thirds() { # the user's 10.8 mean answer point 2: the third session of a variant is not optional
    local v n=5 rc
    for v in X Y; do
        note "third session of $v: mandatory if the two sessions of $v differ by more than 10% on a command (decide.py --needs-third $v exits 0); at most one extra per variant; its session number is $n"
        if [ "$DRY" = 1 ]; then
            show python3 "$HERE/decide.py" --log "$LOG" --needs-third "$v"
            note "stop (exit 7) if that exits other than 0 or 1 (an error must not skip a mandatory session)"
            note "conditional: if that exits 0, the space stop (df -k /tmp: exit 6 if the available space minus the last session's du of the target is below 60 GiB), then session d$n of $v runs here exactly as in dry-run-extra.txt (deciding extra-$v --n $n); the outcome is then 'stop and report'"
        else
            rc=0
            python3 "$HERE/decide.py" --log "$LOG" --needs-third "$v" || rc=$?
            case "$rc" in
                0)
                    note "the third session of $v is mandatory: running session d$n"
                    space_before_next
                    session d "$n" "$v" 0
                    ;;
                1) note "no third session of $v (it does not differ by more than 10% on a command, or its sessions are not two)" ;;
                *) die 7 "decide.py --needs-third $v failed (exit $rc): whether its third session is mandatory is not known; nothing more is run" ;;
            esac
        fi
        n=$((n + 1))
    done
}

run_sessions() { # run_sessions <kind d|s>
    local kind="$1" i=0 v pick="$WHICH" total=4
    note "session order: 1 X, 2 Y, 3 Y, 4 X$(if [ "$kind" = s ]; then printf ' (the first of each variant is the warm-up, the second is the measured one)'; fi)"
    for v in $ORDER; do
        i=$((i + 1))
        if [ "$pick" = all ] || [ "$pick" = "$i" ]; then
            if [ "$pick" = all ] && [ "$i" -lt "$total" ]; then session "$kind" "$i" "$v" 1; else session "$kind" "$i" "$v" 0; fi
        fi
    done
    # only the deciding kind has a third session (the sccache guard uses the measured session of each variant)
    if [ "$kind" = d ] && { [ "$pick" = all ] || [ "$pick" = 4 ]; }; then mandatory_thirds; fi
}

MODE=""
WHICH=""
X_COMMIT=""
EXTRA_VAR=""
EXTRA_N=""
while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run) DRY=1 ;;
        --log) LOG="$2"; shift ;;
        --x) X_COMMIT="$2"; shift ;;
        --n) EXTRA_N="$2"; shift ;;
        -h | --help) usage; exit 0 ;;
        deciding | sccache) MODE="$1"; WHICH="${2:-}"; shift ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
[ -n "$MODE" ] && [ -n "$X_COMMIT" ] || { usage >&2; exit 2; }
case "$MODE:$WHICH" in
    deciding:1 | deciding:2 | deciding:3 | deciding:4 | deciding:all | sccache:1 | sccache:2 | sccache:3 | sccache:4 | sccache:all) ;;
    deciding:extra-X) EXTRA_VAR=X ;;
    deciding:extra-Y) EXTRA_VAR=Y ;;
    *) usage >&2; exit 2 ;;
esac
if [ -n "$EXTRA_VAR" ]; then
    [[ "$EXTRA_N" =~ ^[5-9]$ ]] || { usage >&2; die 2 "an extra session needs --n 5..9"; }
fi
if [ -z "$LOG" ]; then
    if [ "$MODE" = sccache ]; then LOG="$HERE/raw-sccache.tsv"; else LOG="$HERE/raw-deciding.tsv"; fi
fi
# the clean check of the measuring worktree ignores only measure-10.8/raw-*: a log elsewhere in the repository would
# stop the run at the next session (exit 5) after measuring; refuse it before anything starts
case "$LOG" in
    *..*) die 2 "--log must not contain '..': '$LOG'" ;;
    "$HERE"/raw-*) ;;
    /tmp/*) ;;
    *) die 2 "--log must be $HERE/raw-* or a path under /tmp (absolute): '$LOG'" ;;
esac
cd "$REPO_ROOT"
case "$MODE" in
    deciding)
        preflight
        if [ -n "$EXTRA_VAR" ]; then
            note "a third session of $EXTRA_VAR (Q5 point 9): allowed only if the two sessions of $EXTRA_VAR differ by more than 10% on a command"
            if [ "$DRY" = 1 ]; then
                show python3 "$HERE/decide.py" --log "$LOG" --needs-third "$EXTRA_VAR"
                note "stop (exit 7) unless that command exits 0"
            else
                python3 "$HERE/decide.py" --log "$LOG" --needs-third "$EXTRA_VAR" || die 7 "decide.py says the two sessions of $EXTRA_VAR do not differ by more than 10%: no third session"
            fi
            session d "$EXTRA_N" "$EXTRA_VAR" 0
        else
            run_sessions d
        fi
        finish
        ;;
    sccache)
        preflight
        run_sessions s
        finish
        ;;
esac
