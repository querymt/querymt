#!/usr/bin/env bash
set -euo pipefail

# Never evaluate an ACP field as shell code. Return exactly one JSON value.
request=$(jq -ces '
    if length != 1 then error("expected one permission request") else first end |
    if .method != "session/request_permission" or (.params.toolCall | type) != "object"
        or (.params.options | type) != "array" then error("invalid permission request") else . end
')
: "${POLICY_ROOT:?}" "${POLICY_AUDIT:?}" "${POLICY_AGENT:?}"
kind=$(jq -c '.params.toolCall.kind' <<< "$request")
decision=reject
rule=unknown-kind

inside_edit_roots() {
    local root path component current
    local -a parts
    root=$(cd -- "$POLICY_ROOT" && pwd -P) || return 1
    [[ $root != / ]] || return 1
    jq -e '.params.toolCall.locations | type == "array" and length > 0 and
        all(.[]; .path | type == "string" and length > 0 and (test("[\\x00-\\x1f\\x7f]") | not))' \
        <<< "$request" >/dev/null || return 1
    while IFS= read -r path; do
        if [[ $path == /* ]]; then
            [[ $path == "$root/"* ]] || return 1
            path=${path#"$root/"}
        fi
        while [[ $path == ./* ]]; do path=${path#./}; done
        case $path in src/?*|test/?*) ;; *) return 1;; esac
        # No traversal or symlink components, including dangling links and targets not yet created.
        IFS=/ read -r -a parts <<< "$path"
        current=$root
        for component in "${parts[@]}"; do
            [[ -n $component && $component != . && $component != .. ]] || return 1
            current+=/$component
            [[ ! -L $current ]] || return 1
        done
    done < <(jq -r '.params.toolCall.locations[].path' <<< "$request")
}

case $kind in
    '"read"'|'"search"'|'"think"') decision=allow; rule=read-only ;;
    '"edit"')
        rule=edit-outside-roots
        if inside_edit_roots; then decision=allow; rule=edit-in-roots; fi ;;
    '"delete"'|'"move"') rule=delete-or-move ;;
    '"execute"')
        rule=execute-not-allowed
        # Compact JSON preserves trailing newlines; neither newlines nor shell suffixes can match the allowlist.
        command=$(jq -c '.params.toolCall | (.rawInput | if type == "object" then .command
            elif type == "string" then . else null end) // .title // ""' <<< "$request")
        deny='(^|[^[:alnum:]_])((rm|curl|wget|sudo)([^[:alnum:]_]|$)|git[[:space:]]+push([^[:alnum:]_]|$))'
        if [[ $command =~ $deny ]]; then
            rule='deny-command'
        elif [[ $command == '"npm test"' || $command == '"node --test"' ]]; then
            decision=allow; rule=test-command
        fi ;;
esac

option=$(jq -c --arg kind "${decision}_once" '[.params.options[] | objects |
    select(.kind == $kind and (.optionId | type == "string" and length > 0))] | first.optionId' <<< "$request")
if [[ $option == null ]]; then
    decision=cancel; rule=no-once-option
fi
row=$(jq -c --arg agent "$POLICY_AGENT" --arg decision "$decision" --arg rule "$rule" '
    {time: (now | todateiso8601), agent: $agent, kind: (.params.toolCall.kind // "unknown"),
     title: (.params.toolCall.title // ""), decision: $decision, rule: $rule}' <<< "$request")
printf '%s\n' "$row" >> "$POLICY_AUDIT"
if [[ $option == null ]]; then
    printf '%s\n' '{"outcome":{"outcome":"cancelled"}}'
else
    printf '{"outcome":{"outcome":"selected","optionId":%s}}\n' "$option"
fi
