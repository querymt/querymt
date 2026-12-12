#!/usr/bin/env bash
# Shared runtime for the qmacp demos. Source this before changing directory.

DEMO_ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
REPO=$(cd -- "$DEMO_ROOT/../.." && pwd -P)
OUT=${QMACP_DEMO_OUT:-$REPO/target/qmacp-demos}
[[ $OUT = /* ]] || OUT=$PWD/$OUT
QMACP_BIN=${QMACP_BIN:-$REPO/target/debug/qmacp}
QMTCODE_BIN=${QMTCODE_BIN:-$REPO/target/debug/examples/qmtcode}
QMT_DEMO_CONFIG=${QMT_DEMO_CONFIG:-$DEMO_ROOT/querymt.toml}
[[ $QMACP_BIN = /* ]] || QMACP_BIN=$PWD/$QMACP_BIN
[[ $QMTCODE_BIN = /* ]] || QMTCODE_BIN=$PWD/$QMTCODE_BIN
[[ -z $QMT_DEMO_CONFIG || $QMT_DEMO_CONFIG = /* ]] || QMT_DEMO_CONFIG=$PWD/$QMT_DEMO_CONFIG
T=${QMACP_DEMO_TIMEOUT:-900}
LAB='' RUN_OUT='' PORT='' LOCK='' REASON=''
CHILDREN=() AGENTS=()

say() {
    if [[ -t 1 && -z ${NO_COLOR+x} ]]; then
        printf '\033[36m# %s\033[0m\n' "$*"
    else
        printf '# %s\n' "$*"
    fi
}

show_command() {
    printf '$'
    printf ' %q' "$@"
    printf '\n'
}

# Keep local paths out of the terminal display, not out of the evidence files.
display_paths() {
    LC_ALL=C sed -E "s#(^|[^[:alnum:]_./:])/[^[:space:]\"'<>|,;:()]+/[^[:space:]\"'<>|,;:()]+#\1<local-path>#g"
}

run() {
    show_command "$@" | display_paths >&2
    "$@"
}

pace() { sleep "${QMACP_DEMO_PACE:-0}"; }

# Coalesce adjacent text chunks; flush before every non-text event.
events() {
    jq -nrc --unbuffered '
        foreach (inputs, null) as $e (
            {text: "", role: "", lines: []};
            .lines = [] |
            if $e.type == "text" and (.text == "" or .role == $e.role) then
                .role = $e.role | .text += $e.text
            else
                .lines = ([select(.text != "") | "\(.role): \(.text | gsub("[\r\n]+"; " "))"] +
                    [ $e | if . == null or .type == "text" then empty
                    elif .type == "session" then "session: \(.sessionId)"
                    elif .type == "tool" then "tool: \(.name // .id) [\(.status)]"
                    elif .type == "done" then "done: \(.stopReason) [\(.observationState)]"
                    elif .type == "permission" then "permission: \(.kind // "cancelled")"
                    else tojson end ]) |
                .text = (($e | select(.type == "text") | .text) // "") |
                .role = $e.role
            end;
            .lines[]
        )'
}

prefix() {
    local line
    while IFS= read -r line || [[ -n $line ]]; do
        printf '[%s] %s\n' "$1" "$line"
    done
}

fail() { REASON=$*; exit 1; }
need() { command -v "$1" >/dev/null || fail "missing $1; run demos/qmacp/setup.sh or install $1"; }

stop_child() {
    local pid=$1 i
    kill -TERM "$pid" 2>/dev/null || :
    for ((i=0; i<30; i++)); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    if kill -0 "$pid" 2>/dev/null; then
        kill -KILL "$pid" 2>/dev/null || :
    fi
    wait "$pid" 2>/dev/null || :
}

finish() {
    local rc=$? pid
    trap - EXIT INT TERM
    set +e
    for pid in "${CHILDREN[@]+${CHILDREN[@]}}"; do
        [[ -n $pid ]] && stop_child "$pid"
    done
    if (( rc == 0 )) && [[ -n $LAB ]]; then
        cd -- "$REPO" && rm -rf -- "$LAB" || rc=1
    fi
    [[ -z $LOCK ]] || rmdir -- "$LOCK"
    [[ -z $RUN_OUT ]] || printf '%s\n' "$rc" > "$RUN_OUT/exit"
    if (( rc == 0 )); then
        printf 'PASS\n'
    else
        [[ -z $LAB ]] || say 'Lab kept; see the lab path in the run output directory'
        printf 'FAIL: %s\n' "${REASON:-command exited $rc; see run output}" | display_paths
    fi
    exit "$rc"
}

init_demo() {
    local name=$1 dir resolved bin_dir
    [[ $name =~ ^[a-z0-9][a-z0-9-]*$ ]] || fail "invalid demo name: $name"
    trap finish EXIT
    trap 'REASON=interrupted; exit 130' INT
    trap 'REASON=terminated; exit 143' TERM
    umask 077
    mkdir -p -- "$OUT"
    OUT=$(cd -- "$OUT" && pwd -P)
    mkdir -- "$OUT/.active" || fail "another invocation owns $OUT (remove .active only if it is stale)"
    LOCK=$OUT/.active
    [[ ! -L $OUT/$name ]] || fail "refusing symlink output: $OUT/$name"
    rm -rf -- "${OUT:?}/${name:?}"
    RUN_OUT=$OUT/$name
    mkdir -- "$RUN_OUT"
    : > "$RUN_OUT/audit.ndjson"
    [[ $T =~ ^[1-9][0-9]*$ ]] || fail 'QMACP_DEMO_TIMEOUT must be a positive number of seconds'
    need git; need jq; need node; need timeout
    [[ -x $QMACP_BIN ]] || fail "qmacp not executable: $QMACP_BIN; run demos/qmacp/setup.sh"
    dir=${QMACP_DEMO_LAB:-}
    if [[ -n $dir ]]; then
        # Resolve the parent first so a symlink cannot put the lab in the checkout.
        resolved=$(cd -- "$(dirname -- "$dir")" && pwd -P)/$(basename -- "$dir")
        [[ ! -L $resolved ]] || fail 'QMACP_DEMO_LAB must not be a symlink'
        [[ ! -e $resolved ]] || fail 'QMACP_DEMO_LAB must name a new directory'
        case "$resolved/" in "$REPO/"*) fail 'the demo lab must be outside the repository';; esac
        mkdir -- "$resolved"
    else
        # Do not honor a TMPDIR beneath the checkout.
        resolved=$(mktemp -d /tmp/qmacp-demo.XXXXXX)
    fi
    LAB=$(cd -- "$resolved" && pwd -P)
    case "$LAB/" in "$REPO/"*) LAB=; fail 'the demo lab must be outside the repository';; esac
    printf '%s\n' "$LAB" > "$RUN_OUT/lab-path"
    bin_dir=$(dirname -- "$QMACP_BIN")
    if [[ $(basename -- "$QMACP_BIN") != qmacp ]]; then
        mkdir -- "$LAB/bin"
        ln -s -- "$QMACP_BIN" "$LAB/bin/qmacp"
        bin_dir=$LAB/bin
    fi
    export PATH="$bin_dir:$PATH" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
    export QMACP_CONFIG_DIR="$OUT/config"
    unset QMACP_AGENT QMACP_EXT_PATH
    mkdir -p -- "$QMACP_CONFIG_DIR" "$LAB"/{config,cache,data,state,tmp}
    export XDG_CONFIG_HOME="$LAB/config" XDG_CACHE_HOME="$LAB/cache"
    export XDG_DATA_HOME="$LAB/data" XDG_STATE_HOME="$LAB/state" TMPDIR="$LAB/tmp"
    cd -- "$LAB" || fail "cannot enter $LAB"
    write_config
}

stdio_address() {
    local arg address=stdio: separator=''
    for arg in "$@"; do
        [[ $arg != *"'"* ]] || fail "single quote in stdio argument: $arg"
        address+="$separator'$arg'"
        separator=' '
    done
    jq -n --arg value "$address" '$value'
}

write_config() {
    local claude codex mock
    claude=$(stdio_address "$OUT/tools/node_modules/.bin/claude-agent-acp") || fail 'invalid Claude adapter path'
    codex=$(stdio_address "$OUT/tools/node_modules/.bin/codex-acp") || fail 'invalid Codex adapter path'
    mock=$(stdio_address "$QMACP_BIN" serve --script "$DEMO_ROOT/mock.toml") || fail 'invalid mock agent path'
    {
        echo 'version = 1'
        [[ -z $PORT ]] || echo 'default_agent = "qmt"'
        printf '\n[defaults]\nrequest_timeout_secs = 60\n'
        if [[ -n $PORT ]]; then
            printf '\n[agent.qmt]\naddress = "127.0.0.1:%s"\n' "$PORT"
        fi
        printf '\n[agent.claude]\naddress = %s\n' "$claude"
        printf '\n[agent.codex]\naddress = %s\n' "$codex"
        printf '\n[agent.opencode]\naddress = "stdio:opencode acp"\n'
        printf '\n[agent.mock]\naddress = %s\n' "$mock"
    } > "$QMACP_CONFIG_DIR/config.toml"
}

select_agents() {
    local minimum=$1 agent known
    shift
    local selected=() seen=' '
    read -r -a selected <<< "${QMACP_DEMO_AGENTS-qmt claude codex opencode}"
    for agent in "${selected[@]+${selected[@]}}"; do
        [[ $seen != *" $agent "* ]] || continue
        seen+="$agent "
        known=0
        for candidate in "$@"; do
            [[ $candidate != "$agent" ]] || known=1
        done
        if (( known )); then
            AGENTS+=("$agent")
        else
            say "Skipping @$agent: not supported by this demo"
        fi
    done
    if [[ -z ${AGENTS[*]:-} ]]; then
        fail "needs $minimum supported agent(s); none selected"
    fi
    (( ${#AGENTS[@]} >= minimum )) || fail "needs $minimum supported agents; selected ${#AGENTS[@]}"
}

qmt_start() {
    [[ -x $QMTCODE_BIN ]] || fail "qmtcode not executable: $QMTCODE_BIN"
    local args=() qmt_pid deadline
    if [[ -n $QMT_DEMO_CONFIG ]]; then
        [[ -r $QMT_DEMO_CONFIG ]] || fail "cannot read QMT_DEMO_CONFIG: $QMT_DEMO_CONFIG"
        args+=("$QMT_DEMO_CONFIG")
    fi
    PORT=$(node <<'JS'
const net = require('node:net');
function probe(port) {
  const server = net.createServer();
  server.once('error', () => port < 39399 ? probe(port + 1) : process.exit(1));
  server.listen(port, '127.0.0.1', () => server.close(() => console.log(port)));
}
probe(39300);
JS
    ) || fail 'no free QueryMT port in 39300-39399'
    mkdir -p -- "$LAB/qmt/config"
    write_config
    QMT_CONFIG_DIR="$LAB/qmt/config" QMT_HOME="$LAB/qmt/config" \
        QMT_SESSIONS_DB="$LAB/qmt/sessions.db" QMT_NO_TELEMETRY=1 \
        "$QMTCODE_BIN" ${args[@]+"${args[@]}"} --db "$LAB/qmt/sessions.db" \
        --acp-ws "127.0.0.1:$PORT" > "$RUN_OUT/qmtcode.log" 2>&1 < /dev/null &
    qmt_pid=$!
    CHILDREN+=("$qmt_pid")
    deadline=$((SECONDS + 30))
    while (( SECONDS < deadline )) && kill -0 "$qmt_pid" 2>/dev/null; do
        if timeout -k 1 1 qmacp --quiet --agent @qmt caps > "$RUN_OUT/qmt-caps.json" &&
            jq -e '.querymt != null' "$RUN_OUT/qmt-caps.json" >/dev/null; then
            return 0
        fi
        sleep 0.2
    done
    fail "private QueryMT did not become ready; see $RUN_OUT/qmtcode.log"
}

start_qmt_if_selected() {
    local agent
    for agent in "${AGENTS[@]}"; do
        if [[ $agent == qmt ]]; then
            qmt_start
            break
        fi
    done
}
