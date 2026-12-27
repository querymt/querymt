#!/usr/bin/env python3
"""Check the boundary of the agent kernel (design D15 of
openspec/changes/split-runtime-into-kernel-and-extensions).

Fails when

  * the production lines of the kernel files exceed the budget in
    scripts/agent-kernel-allowance.json;
  * the kernel package depends on a feature package, or a feature package
    depends on another feature package that the allowance file does not list;
  * the public items of the kernel files differ from the committed list
    scripts/agent-kernel-public-api.txt (regenerate it with --write-api, so a
    change to the kernel's surface is a visible diff in review);
  * a kernel-list file names a file, a public type or a distinctive public
    function of a package that has left the kernel (the reference scan; today
    querymt-agent-scheduler), or a feature package names such an item of
    another feature package that the allowance file does not list as an edge
    (--verbose prints every reference with file and line);
  * a non-test `.rs` file of crates/agent-kernel/src is on neither the
    kernel list nor DESTINATIONS (the package and task that move it) nor the
    named list TEST_SUPPORT_STAYS ("test support that stays in the kernel",
    deviations.md DEV-195), or a DESTINATIONS entry matches no such file
    (deviations.md DEV-125); or a file of that list is reachable without
    `any(test, feature = "test-support")` on its `mod` declaration, or an entry of
    it matches no file;
  * the items that are `pub` only under `test-support` (scripts/agent-kernel-test-support.txt,
    one line per item, grouped as single items, macro entries, fixture modules and gated
    test files; --write-api regenerates it) differ from the list, or their number exceeds
    `test_support_items` of the allowance (DEV-140 point 3; it only goes down; the
    production line count and the public-item list do not read these items).

The kernel is the package crates/agent-kernel. Its file list is KERNEL_INCLUDE
minus KERNEL_EXCLUDE (design D1) inside crates/agent-kernel/src; the files that
the list leaves out are test support (TEST_SUPPORT_STAYS). The boundary itself
is the package graph that check_edges reads from the manifests and the
reference scan. There is no word count (design D15): it could not tell a seam
from a renamed dependency.

Usage:
  scripts/check-agent-kernel.py              check against the committed files
  scripts/check-agent-kernel.py --measure    print the measured values as JSON
  scripts/check-agent-kernel.py --write-api  regenerate the public-item list
  scripts/check-agent-kernel.py --verbose    also print every reference
  scripts/check-agent-kernel.py --measure-file REL[:START-END]
                                             production lines of one file of
                                             crates/agent-kernel/src (or of a line
                                             range of its production part), as the
                                             line budget reads them
  scripts/check-agent-kernel.py --root DIR   check a checkout other than this one

Standard library only (Python 3.9+).
"""
import argparse
import json
import fnmatch
import re
import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
KERNEL_SRC = "crates/agent-kernel/src"
KERNEL_PACKAGE = "querymt-agent-kernel"

# The kernel file list of design D1, relative to KERNEL_SRC. A pattern that
# ends in "/" is a directory (every .rs file below it), anything else is a file.
KERNEL_INCLUDE = [
    "agent/execution/",
    *[
        f"agent/{name}.rs"
        for name in (
            "session_actor session_registry session_materializer messages core agent_config "
            "agent_config_builder turn_control tools utils objective event_chunk mcp mcp_skills "
            "mcp_server_set mcp_server_change native_mcp session_mcp session_tool_inventory "
            "load_telemetry protocol undo snapshots undo_tests undo_integration_tests mod "
            "local_session local_endpoint derive_member file_proxy repository_delivery "
            "member_installers"
        ).split()
    ],
    "agent/builtin_tools/",
    "session/",
    *[
        f"middleware/{name}.rs"
        for name in "middleware_driver driver factory state assembly error flow mod".split()
    ],
    "lib.rs",
    "profile_host.rs",
    "knowledge/mod.rs",
    "mcp_auth.rs",
    "elicitation.rs",
    "error.rs",
    "send_agent.rs",
    "chat_session.rs",
    # The slim `acp/mod.rs` (deviations.md DEV-185, Q1): the kernel's ACP vocabulary
    # is `ACP_KEPT`; until task 9.3 the file also declares and re-exports the
    # modules that move to the ACP package (`acp_mod_exception`).
    "acp/mod.rs",
    "acp/client_bridge.rs",
    "acp/cwd.rs",
    "acp/trace_context.rs",
    "control/mod.rs",
    "control/capabilities.rs",
    "control/tool_inventory.rs",
    "control/notifications.rs",
    "control/delegate_models.rs",
    # The kernel half of agent/handle/ (design D3).
    *[
        f"agent/handle/{name}.rs"
        for name in (
            "mod core session_control session_lifecycle session_config session_operation "
            "send_agent_impl send_agent_lifecycle send_agent_config agent_handle_impl "
            "admin_cancel runtime_observation session_holds handoff_steps "
            "ext utils ext_methods ext_session_ops ext_session_history"
        ).split()
    ],
    # The extension API (design D2).
    "extension/",
]
KERNEL_EXCLUDE = [
    "agent/builtin_tools/delegate.rs",
    "agent/builtin_tools/route_delegation_to_peer.rs",
    "agent/builtin_tools/use_remote_provider.rs",
]

# Test support that stays in the kernel (deviations.md DEV-195, the user's answer
# Q2 and Q3; no `querymt-agent-testkit` is built in this change). These files are
# not on the kernel list, so their lines are not `production_lines`; their line
# total is printed as a separate figure (task 10.2 records it). The check fails
# when a file of the list is reachable without `any(test, feature = "test-support")`
# on the `mod` declaration (of its root module, for a directory entry), and when an
# entry matches no file. `test_support_items` does not read these files.
TEST_SUPPORT_STAYS_NAME = "test support that stays in the kernel"
TEST_SUPPORT_STAYS = [
    "test_utils/",
    "control/capabilities_fixtures.rs",
    "control/capabilities_ownership.rs",
    "mcp_auth/test_support.rs",
]
STAYS_GATE = 'any(test, feature = "test-support")'

# Where the runtime files that are not on the kernel list go (design D1 rows),
# with the task that moves them (deviations.md DEV-125, user decision (c),
# points 4 and 5). Patterns as for KERNEL_INCLUDE; a file on the kernel list is
# never matched. The check fails on a non-test file of KERNEL_SRC that is on
# neither list, and on an entry that matches no such file: remove an entry when
# its task has moved the files.
# Empty since task 9.6 (deviations.md DEV-199 Q1 point 4): the files that stay in
# the kernel (`agent/repository_delivery.rs`, `agent/member_installers.rs`,
# `profile_host.rs`, `knowledge/mod.rs`) are on the kernel list and counted.
DESTINATIONS: list[tuple[str, str, str]] = []

# Feature packages of design D1. The kernel may depend on none of them.
FEATURE_PACKAGES = [
    "querymt-agent-mesh",
    "querymt-agent-worktree",
    "querymt-agent-delegation",
    "querymt-agent-skills",
    "querymt-agent-dotagents",
    "querymt-agent-hooks",
    "querymt-agent-scheduler",
    "querymt-agent-providers",
    "querymt-agent-middleware",
    "querymt-agent-acp",
]

# Where each extracted feature package used to live in the kernel crate: the
# module paths and file names that no kernel file may name any more. Task (a)
# of every extraction (group 8, tasks 6.1 and 9.2) adds its entry; a feature
# package that exists in crates/ and has no entry fails the check.
# Public types and distinctive functions of a package are read from its sources.
MOVED_FILES = {
    "querymt-agent-acp": [
        r"\bacp::(?:shared|delivery|stdio|shutdown|transport|plans|extension|snapshot_view|server)\b",
        r"\bacp::(?:extension|relocated)_tests\b",
        r"\bcontrol::elicitation_recovery\b",
        r"acp/(?:shared|delivery|stdio|shutdown|transport|plans|extension|snapshot_view|server)\.rs",
        r"control/elicitation_recovery\.rs",
    ],
    "querymt-agent-middleware": [
        r"\bmiddleware::(?:builtin|context|dedup_check|limits|modes|output_limit|parallel_edit_guard|presets)\b",
        r"\bmiddleware::context_warning_tests\b",
        r"\bmiddleware::dedup_check_tests\b",
        r"middleware/(?:builtin|context|dedup_check|limits|modes|output_limit|parallel_edit_guard|presets)\.rs",
    ],
    "querymt-agent-scheduler": [
        r"\bcrate::scheduler\b",
        r"\bcontrol::schedules\b",
        r"\bext_schedules\b",
        r"\bhandle::scheduler\b",
        r"agent/handle/scheduler\.rs",
        r"control/schedules\.rs",
    ],
    "querymt-agent-hooks": [
        r"\bcrate::hooks\b",
        r"\bhooks::(?:engine|extension|output_parser|runner|schema)\b",
        r"src/hooks/",
    ],
    "querymt-agent-worktree": [
        r"\bext_worktree_ops\b",
        r"agent/handle/ext_worktree_ops\.rs",
    ],
    "querymt-agent-delegation": [
        r"\bcrate::delegation\b",
        r"\bquerymt_agent_kernel::delegation\b",
        r"\bagent::delegation_loop_(?:fixtures|tests)\b",
        r"\bbuiltin_tools::delegate\b",
        r"\bhandle::(?:ext_roster|roster_changes)\b",
        r"\btest_utils::delegation\b",
        r"src/delegation/",
        r"agent/handle/(?:ext_roster|roster_changes)\.rs",
    ],
    "querymt-agent-skills": [
        r"\bcrate::skills\b",
        r"\bquerymt_agent_kernel::skills\b",
        r"\bcrate::slash_commands\b",
        r"\bquerymt_agent_kernel::slash_commands\b",
        r"\bagent::slash_reload\b",
        r"src/skills/",
        r"src/slash_commands/",
        r"agent/slash_reload\.rs",
    ],
    "querymt-agent-dotagents": [
        r"\bcrate::dotagents\b",
        r"\bquerymt_agent_kernel::dotagents\b",
        r"src/dotagents/",
    ],
    "querymt-agent-providers": [
        r"\bcrate::auth\b",
        r"\bquerymt_agent_kernel::auth\b",
        r"\b(?:crate|querymt_agent_kernel)::(?:model_inventory|model_registry)\b",
        r"\bhandle::ext_(?:providers|auth|models|recipes)\b",
        r"\bsession::recipes\b",
        r"\bagent::recipe_downloads\b",
        r"agent/handle/ext_(?:providers|auth|models|recipes)\.rs",
        r"agent/recipe_downloads\.rs",
        r"session/recipes(?:/|\.rs)",
        r"\b(?:model_inventory|model_registry)\.rs",
    ],
    "querymt-agent-mesh": [
        r"\bagent::remote\b",
        r"\bcontrol::(?:mesh|remote)\b",
        r"\bapi::mesh\b",
        r"\bhandle::(?:ext_mesh|ext_remote|remote_\w+)\b",
        r"agent/remote/",
        r"route_delegation_to_peer",
        r"use_remote_provider",
    ],
}
# Public type names of a moved package that are too generic to mean the package
# (a kernel type of the same name is skipped automatically; add the rest here
# with the reason).
GENERIC_TYPES = {
    "querymt-agent-acp": {
        # the mesh's own `Admitted` (an invite admission) has the name of
        # `delivery::Admitted`, an event the delivery queue has admitted
        "Admitted",
    },
    "querymt-agent-mesh": {
        # a test double of the scheduler's own tests
        "TestPeer",
    },
    "querymt-agent-delegation": {
        # `MeshLocalRole::Member` of the mesh is a variant, not the roster's type
        "Member",
        # the alias of `root_fixtures` (task 9.2, what `scripted` records); the
        # middleware's own mode tests define a struct of the same name
        "Seen",
    },
    "querymt-agent-skills": {
        # the kernel's `mcp_skills.rs` names rmcp's `Skill`, and the kernel
        # and core name their own `SlashCommandSource` (the event enum)
        "Skill", "SlashCommandSource",
    },
    "querymt-agent-scheduler": {
        # message names of the scheduler's actor; other actors use them too
        "Shutdown", "Reconcile", "GetMetrics", "ProcessEvent", "SetSelfRef",
    },
}
# A public function of a moved package is a "distinctive" reference when its
# name contains one of these words (case-insensitive); `new`, `get`, `start`
# and the like would match every file.
DISTINCTIVE_FN_WORDS = {
    "querymt-agent-scheduler": ["schedul"],
}

# References from the production code of a kernel file to the mesh, while the
# mesh is still in place (design D1, task 6.1): its feature gate, its files
# and the mesh items of `querymt-remote`. Test code is not scanned: the tests
# that need the mesh move with their files in task 6.6. The count is held
# against `references.mesh` of the allowance file, which only goes down, and is
# zero when task 6.1 is done. Once the package `querymt-agent-mesh` exists, the
# reference scan below covers it like every other package.
MESH_REFERENCES = [
    r'feature = "remote"',
    r"\b(?:agent|super)::remote\b",
    r"\b(?:handle|super)::remote_(?:connect|mesh|nodes|sessions|session_load)\b",
    r"\bquerymt_remote::(?:MeshHandle|MeshRuntimeHandle|MeshAccessStore|MeshStateStore|MeshScopeId|release_session_stream_receivers)\b",
    r"\b(?:MeshHandle|MeshRuntimeHandle|MeshEndpoints|RemoteState|RemoteNodeManager)\b",
]

# The mesh files of design D1 (task 6.3 widened the scan to every other file of
# the runtime; they are the files task 6.4 moves). Patterns as for KERNEL_INCLUDE.
MESH_FILES = [
    "agent/remote/**",
    "agent/handle/remote_connect.rs",
    "agent/handle/remote_history.rs",
    "agent/handle/remote_mesh.rs",
    "agent/handle/remote_nodes.rs",
    "agent/handle/remote_session_load.rs",
    "agent/handle/remote_sessions.rs",
    "agent/handle/ext_mesh.rs",
    "agent/handle/ext_mesh/**",
    "agent/handle/ext_remote.rs",
    "agent/builtin_tools/route_delegation_to_peer.rs",
    "agent/builtin_tools/use_remote_provider.rs",
    "control/mesh.rs",
    "control/remote.rs",
    "api/mesh.rs",
    "api/mesh/**",
]

# The four names of `crate::acp` that stay in the kernel (deviations.md DEV-185,
# Q1: the final home, "the ACP vocabulary the kernel speaks"). `crate::acp::`
# followed by any other name is a reference into the ACP package, and so is
# `control::elicitation_recovery` (it goes with the package); the production
# code of the kernel list has none. A fifth name needs the user's word.
ACP_KEPT = ("protocol", "client_bridge", "cwd", "trace_context")
ELICITATION_PATH = re.compile(r"\b(?:control|crate|super)::elicitation_recovery\b")
# The one exception until task 9.3: `acp/mod.rs` declares and re-exports the
# modules that move (`mod shared;`, `pub use stdio::{..};`); 9.3's Verify says
# these lines are gone.
ACP_MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(?P<name>\w+)\s*;")
ACP_MOD_USE = re.compile(r"^\s*pub\s+use\s+(?P<name>\w+)::")

TEST_FILE = re.compile(r"(^|/)(tests|[^/]*_tests?)\.rs$")
CFG_TEST = re.compile(
    r"^\s*#\[cfg\((?:test|all\(test,[^\n]*\)|any\(test, feature = \"test-support\"\))\)\]\s*$"
)
MOD_LINE = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?mod\s")
PUB_ITEM = re.compile(
    r"^(?P<indent>\s*)pub\s+(?:unsafe\s+)?(?:async\s+)?(?:const\s+)?"
    r"(?P<kind>fn|struct|enum|trait|type|const|static|mod|use|union)\s+(?P<rest>[^\n]*)"
)
PUB_FIELD = re.compile(r"^(?P<indent>\s+)pub\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*:")
TRAIT_MEMBER = re.compile(
    r"^\s*(?:unsafe\s+)?(?:async\s+)?(?P<kind>fn|type|const)\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)"
)
IMPL_HEAD = re.compile(r"^(?P<indent>\s*)(?:unsafe\s+)?impl\b(?P<rest>[^{;]*)")


def matches(rel: str, patterns):
    return any(rel.startswith(p) if p.endswith("/") else rel == p for p in patterns)


def kernel_files(root: Path):
    src = root / KERNEL_SRC
    out = []
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(src).as_posix()
        if matches(rel, KERNEL_INCLUDE) and not matches(rel, KERNEL_EXCLUDE):
            out.append((rel, path))
    return out


def destination_check(root: Path):
    """Errors for the runtime files the line budget does not count (DESTINATIONS).

    Every `.rs` file of KERNEL_SRC that is not a test file (`TEST_FILE`) is
    either on the kernel list or matched by a DESTINATIONS entry; an entry
    that matches no such file fails too, so the list shrinks as tasks finish."""
    src = root / KERNEL_SRC
    kernel = {rel for rel, _ in kernel_files(root)}
    used = {pattern: 0 for pattern, _, _ in DESTINATIONS}
    errors = []
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(src).as_posix()
        if rel in kernel or TEST_FILE.search(rel):
            continue
        if matches(rel, TEST_SUPPORT_STAYS):
            continue  # the named list, checked by stay_check
        hits = [pattern for pattern, _, _ in DESTINATIONS if matches(rel, [pattern])]
        for pattern in hits:
            used[pattern] += 1
        if not hits:
            lines = len(production_lines(rel, path.read_text(encoding="utf-8")))
            errors.append(
                f"runtime file on neither the kernel list nor DESTINATIONS: {KERNEL_SRC}/{rel} "
                f"({lines} production lines); put it on KERNEL_INCLUDE or name its package and task"
            )
    for pattern, package, task in DESTINATIONS:
        if not used[pattern]:
            errors.append(
                f"DESTINATIONS entry matches no uncounted runtime file: {pattern} ({package}, task {task}); "
                f"remove it"
            )
    return errors


def cfg_requires_gate(attribute: str) -> bool:
    """True when `attribute` is `#[cfg(P)]` and P holds only where STAYS_GATE holds:
    P is the gate itself or an `all(..)` with an argument that requires it. A gate
    inside `not(..)` or beside other options in `any(..)` does not count."""
    text = re.sub(r"\s+", "", attribute.strip())
    if not (text.startswith("#[cfg(") and text.endswith(")]")):
        return False
    gate = re.sub(r"\s+", "", STAYS_GATE)

    def requires(predicate: str) -> bool:
        if predicate == gate:
            return True
        if not (predicate.startswith("all(") and predicate.endswith(")")):
            return False
        args, depth, start, inner = [], 0, 0, predicate[4:-1]
        for index, char in enumerate(inner):
            if char == "(":
                depth += 1
            elif char == ")":
                depth -= 1
            elif char == "," and depth == 0:
                args.append(inner[start:index])
                start = index + 1
        args.append(inner[start:])
        return any(requires(arg) for arg in args)

    return requires(text[len("#[cfg(") : -len(")]")])


def stay_check(root: Path):
    """(errors, line total) for the list "test support that stays in the kernel".

    Every entry matches at least one `.rs` file of KERNEL_SRC. The `mod` declaration
    of the entry's root module (the file itself, or the directory's module) is found
    in lib.rs, `mod.rs` or `<parent>.rs`; one attribute line right above it must be a
    `cfg` that requires `any(test, feature = "test-support")` (cfg_requires_gate), so
    no build without the feature
    compiles the files. The total counts every line of every matched file."""
    src = root / KERNEL_SRC
    errors, total = [], 0
    for entry in TEST_SUPPORT_STAYS:
        files = [p for p in sorted(src.rglob("*.rs")) if matches(p.relative_to(src).as_posix(), [entry])]
        if not files:
            errors.append(f"{TEST_SUPPORT_STAYS_NAME}: entry matches no file: {entry}")
            continue
        total += sum(len(p.read_text(encoding="utf-8").split("\n")) - 1 for p in files)
        module = Path(entry.rstrip("/"))
        name, parent = module.stem, module.parent
        if parent == Path("."):
            holders = [Path("lib.rs")]
        else:
            holders = [parent / "mod.rs", parent.with_suffix(".rs")]
        declaration = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?mod\s+" + re.escape(name) + r"\s*;")
        found = False
        for holder in holders:
            path = src / holder
            if not path.is_file():
                continue
            lines = path.read_text(encoding="utf-8").split("\n")
            for number, line in enumerate(lines):
                if not declaration.match(line):
                    continue
                found = True
                attributes, j = [], number - 1
                while j >= 0:
                    stripped = lines[j].strip()
                    if stripped.startswith("//"):
                        j -= 1
                    elif stripped.startswith("#["):
                        attributes.append(lines[j])
                        j -= 1
                    elif stripped.endswith("]"):
                        # The tail of an attribute rustfmt wrote over several lines (a lint
                        # attribute between the gate and the `mod`): read it whole.
                        k = j
                        while k >= 0 and not lines[k].strip().startswith("#["):
                            k -= 1
                        if k < 0:
                            break
                        attributes.append(" ".join(part.strip() for part in lines[k : j + 1]))
                        j = k - 1
                    else:
                        break
                if not any(cfg_requires_gate(a) for a in attributes):
                    errors.append(
                        f"{TEST_SUPPORT_STAYS_NAME}: {entry} is reachable without {STAYS_GATE} on "
                        f"its mod declaration {KERNEL_SRC}/{holder.as_posix()}:{number + 1}"
                    )
        if not found:
            errors.append(f"{TEST_SUPPORT_STAYS_NAME}: no mod declaration of {name} found for {entry}")
    return errors, total


LINT_ATTRIBUTE = re.compile(r"^#!?\[(?:cfg_attr\(.*?,\s*)?(?:expect|allow|warn|deny|forbid)\(", re.DOTALL)


def lint_attribute_lines(lines):
    """Indices of the lines of lint attributes (`#[expect(..)]`, `#![warn(..)]`, a `cfg_attr`
    around one), over any number of lines, and of the `//` comment lines right above them.
    They are guardrails, not kernel logic, so the line budget does not count them: a budget
    that counted them would charge the kernel for the lints that keep it small."""
    found = set()
    index = 0
    while index < len(lines):
        if not lines[index].lstrip().startswith(("#[", "#![")):
            index += 1
            continue
        start, depth, parts = index, 0, []
        while index < len(lines):
            code = LITERAL.sub('""', lines[index]).split("//", 1)[0]
            depth += code.count("[") - code.count("]")
            parts.append(lines[index].strip())
            index += 1
            if depth <= 0:
                break
        if LINT_ATTRIBUTE.match(" ".join(parts)):
            found.update(range(start, index))
            above = start - 1
            while above >= 0 and lines[above].lstrip().startswith("//") and not lines[above].lstrip().startswith("///"):
                found.add(above)
                above -= 1
    return found


def counted_lines(production):
    """The number of production lines the budget counts."""
    return len(production) - len(lint_attribute_lines(production))


def production_lines(rel: str, text: str):
    """The lines before the first `#[cfg(test)] mod` (a test file has none)."""
    lines = text.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    if TEST_FILE.search(rel):
        return []
    for index, line in enumerate(lines):
        if not CFG_TEST.match(line):
            continue
        # The attribute applies to a module when the next item line is `mod`.
        for follow in lines[index + 1 :]:
            if follow.strip().startswith("#["):
                continue
            if MOD_LINE.match(follow):
                # `#[cfg(test)] mod name;` declares a file and ends nothing:
                # production code may follow it.
                if follow.split("//", 1)[0].rstrip().endswith(";"):
                    break
                return lines[:index]
            break
    return lines


CHAR_LITERAL = re.compile(r"'(?:\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f]{1,6}\}|.)|[^\\'\n])'")
RAW_STRING_START = re.compile(r'b?r(#*)"')


def strip_comments_outside_strings(lines):
    """The lines without `//` and `/* */` comments, reading string and char
    literals (raw strings included) so that `"target/**"` or `"https://..."`
    is not taken for a comment. Line numbers are kept. Used by the reference
    scan."""
    out = []
    depth = 0  # nested block comments
    raw_end = None  # closing delimiter of the raw string being read
    in_str = False
    for line in lines:
        result, i, n = [], 0, len(line)
        while i < n:
            if depth:
                if line.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif line.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
            elif raw_end is not None:
                if line.startswith(raw_end, i):
                    result.append(raw_end)
                    i += len(raw_end)
                    raw_end = None
                else:
                    result.append(line[i])
                    i += 1
            elif in_str:
                if line[i] == "\\":
                    result.append(line[i : i + 2])
                    i += 2
                else:
                    if line[i] == '"':
                        in_str = False
                    result.append(line[i])
                    i += 1
            elif line.startswith("//", i):
                break
            elif line.startswith("/*", i):
                depth, i = 1, i + 2
            else:
                prev = line[i - 1] if i else " "
                raw = None if (prev.isalnum() or prev == "_") else RAW_STRING_START.match(line, i)
                char = CHAR_LITERAL.match(line, i) if line[i] == "'" else None
                if raw:
                    raw_end = '"' + raw.group(1)
                    result.append(raw.group(0))
                    i = raw.end()
                elif char:
                    result.append(char.group(0))
                    i = char.end()
                else:
                    if line[i] == '"':
                        in_str = True
                    result.append(line[i])
                    i += 1
        out.append("".join(result))
    return out


def public_items(rel: str, lines):
    """`kind path` of every public item of the production part of a file."""
    return [text for _, text in public_item_lines(rel, lines)]


def public_item_lines(rel: str, lines):
    """(line index, `rel: kind path`) of every public item of `lines`."""
    items = []
    context = []  # (indent, name) of enclosing impl/trait/mod headers
    for number, line in enumerate(lines):
        stripped = line.strip()
        if not stripped or stripped.startswith(("//", "#[", "*")):
            continue
        indent = len(line) - len(line.lstrip())
        while context and context[-1][0] >= indent:
            context.pop()
        head = IMPL_HEAD.match(line)
        if head and not PUB_ITEM.match(line):
            name = " ".join(head.group("rest").split())
            name = re.sub(r"<[^>]*>", "", name, count=1) if name.startswith("<") else name
            context.append((indent, f"impl {name}"))
            continue
        item = PUB_ITEM.match(line)
        if item:
            kind, rest = item.group("kind"), item.group("rest")
            name = re.split(r"[\s<({:;=,]", rest, maxsplit=1)[0] if kind != "use" else rest.rstrip("; ")
            path = "::".join([c[1] for c in context] + [name])
            items.append((number, f"{rel}: {kind} {path}"))
            if kind in ("struct", "enum", "trait", "mod", "union") and "{" in line and "}" not in line:
                context.append((indent, f"{kind} {name}"))
            continue
        if re.match(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|mod|union)\s", line) and "{" in line and "}" not in line:
            name = re.split(r"[\s<({:;=,]", re.sub(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|mod|union)\s+", "", line), maxsplit=1)[0]
            context.append((indent, name))
            continue
        # Members of a public trait are public without a `pub` token.
        if context and context[-1][1].startswith("trait ") and indent == context[-1][0] + 4:
            member = TRAIT_MEMBER.match(line)
            if member:
                items.append(
                    (number, f"{rel}: {member.group('kind')} {'::'.join(c[1] for c in context)}::{member.group('name')}")
                )
                continue
        field = PUB_FIELD.match(line)
        if field and context:
            items.append((number, f"{rel}: field {'::'.join(c[1] for c in context)}::{field.group('name')}"))
    return items


def measure(root: Path):
    files = kernel_files(root)
    total = 0
    api = []
    for rel, path in files:
        text = path.read_text(encoding="utf-8")
        production = production_lines(rel, text)
        total += counted_lines(production)
        api.extend(public_items(rel, production))
    return {"files": len(files), "production_lines": total}, sorted(api)


# The test-support count (deviations.md DEV-140 point 3, user answer (b)): items that are
# `pub` only under the `test-support` feature and expose a kernel item to another
# package's tests. A pattern of its own: CFG_TEST stays as it is, because the production
# line count and the edge scan read it. A gate counts when its predicate names
# `feature = "test-support"` and is not negated (`not(any(test, ..))` gates the opposite).
TEST_SUPPORT_GATE = re.compile(r'^\s*#\[cfg\([^\n]*feature = "test-support"[^\n]*\)\]\s*$')
TEST_SUPPORT_MACRO = re.compile(r"^\s*test_support_pub!\s*\{")
CFG_TEST_ONLY = re.compile(r"^\s*#\[cfg\(test\)\]\s*$")
GATED_MOD_FILE = re.compile(r"^\s*pub\s+mod\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)\s*;")
GATED_MOD_BLOCK = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+[A-Za-z_][A-Za-z0-9_]*\s*\{")
TEST_SUPPORT_GROUPS = ["single items", "macro entries", "fixture modules", "gated test files"]


def is_test_support_gate(line: str):
    return bool(TEST_SUPPORT_GATE.match(line)) and "not(" not in line


def gated_span(lines, gate: int):
    """(first line of the item, line after its end) of what the attribute at `gate` gates.
    Attributes and comments between the `cfg` and the item are skipped. The span ends at
    the item's closing brace, at a `;`, or, for a field or a statement, at a `,` outside
    every bracket."""
    first = gate + 1
    while first < len(lines):
        stripped = lines[first].strip()
        if not stripped or stripped.startswith("//"):
            first += 1
        elif stripped.startswith("#["):
            # An attribute, over as many lines as rustfmt gave it.
            depth = 0
            while first < len(lines):
                code = LITERAL.sub('""', lines[first]).split("//", 1)[0]
                depth += code.count("[") - code.count("]")
                first += 1
                if depth <= 0:
                    break
        else:
            break
    depth, opened, j = 0, False, first
    while j < len(lines):
        code = LITERAL.sub('""', lines[j]).split("//", 1)[0]
        depth += sum(code.count(c) for c in "{([") - sum(code.count(c) for c in "})]")
        opened = opened or "{" in code
        j += 1
        if opened and depth <= 0:
            break
        if not opened and depth <= 0 and code.rstrip().endswith((";", ",")):
            break
    return first, j


def cfg_test_lines(lines):
    """Indices of the lines of `#[cfg(test)]` items, which no other package sees."""
    skip = set()
    for gate, line in enumerate(lines):
        if CFG_TEST_ONLY.match(line):
            _, end = gated_span(lines, gate)
            skip.update(range(gate, end))
    return skip


def test_support_items(root: Path):
    """{group: sorted items} of the items that are `pub` only under `test-support` in the
    kernel files: single items (also the gated items of an `impl`), the `test_support_pub!`
    entries, the items of gated `mod` blocks, and the items of whole test files that a gated
    `pub mod name;` line makes reachable (read from line 1). A `pub mod name;` line and a
    struct field are not items (the module's items and the struct count). A gated
    `pub use` counts once per name it re-exports that a kernel file defines as a
    non-module item (it exposes that kernel item); a re-export of another package's item
    or of a module whose items count is not an item. Files of the list "test support that
    stays in the kernel" are not kernel files and are not read."""
    files = dict(kernel_files(root))
    groups = {group: [] for group in TEST_SUPPORT_GROUPS}
    whole = {}  # rel of a whole gated file -> the line that reaches it
    texts = {rel: path.read_text(encoding="utf-8").split("\n") for rel, path in files.items()}
    defined = set()  # names of the non-module public items the kernel files define
    for rel, lines in texts.items():
        for _, text in public_item_lines(rel, lines):
            kind, path = text.split(": ", 1)[1].split(" ", 1)
            if kind not in ("mod", "use", "field") and "impl " not in path and "trait " not in path:
                defined.add(path.split("::")[-1])
    src = root / KERNEL_SRC
    destinations = [pattern for pattern, _, _ in DESTINATIONS] + TEST_SUPPORT_STAYS
    for rel, lines in list(texts.items()):
        parent = Path(rel).parent
        base = parent if Path(rel).name in ("mod.rs", "lib.rs") else parent / Path(rel).stem
        test_only = cfg_test_lines(lines)
        for gate, line in enumerate(lines):
            if not is_test_support_gate(line):
                continue
            first, _ = gated_span(lines, gate)
            if first in test_only:
                continue
            mod_file = GATED_MOD_FILE.match(lines[first]) if first < len(lines) else None
            if not mod_file:
                continue
            for candidate in (base / f"{mod_file.group('name')}.rs", base / mod_file.group("name") / "mod.rs"):
                name = candidate.as_posix()
                # A test file a kernel file declares (`agent/handle/mcp_resume_tests.rs`) is
                # read too unless it has a destination: it is a gated module of a kernel file.
                if name not in files and TEST_FILE.search(name) and (src / name).is_file():
                    if not matches(name, destinations):
                        texts[name] = (src / name).read_text(encoding="utf-8").split("\n")
                if name in texts:
                    whole[name] = f"{rel}:{gate + 1}"
    gaps = []  # what the scan cannot read; the check fails on each
    for rel, lines in texts.items():
        skip = cfg_test_lines(lines)
        for number, line in enumerate(lines):
            if TEST_SUPPORT_MACRO.match(line) and number not in skip:
                entry = " ".join(line.split())
                if entry.endswith("{"):
                    # A multi-line entry is listed by its item line: the first line inside the
                    # braces that is not a doc comment or an attribute (an attribute may span
                    # lines). A one-line entry (`test_support_pub! { mod x; }`) is listed as is.
                    j, depth = number + 1, 0
                    while j < len(lines):
                        stripped = lines[j].strip()
                        if depth == 0 and stripped and not stripped.startswith(("//", "#[")):
                            entry = f"{entry} {' '.join(stripped.split())}"
                            break
                        if stripped.startswith("#[") or depth:
                            code = LITERAL.sub('""', stripped)
                            depth += code.count("[") - code.count("]")
                        j += 1
                groups["macro entries"].append(f"{rel}: {entry}")
            # A gate is read on one line; one split over lines would go uncounted.
            if line.strip().startswith("#[cfg(") and not line.rstrip().endswith("]"):
                attribute = " ".join(lines[number : number + 8]).split("]", 1)[0]
                if 'feature = "test-support"' in attribute:
                    gaps.append(f"{rel}:{number + 1}: a test-support gate over several lines; write it on one line")
            # A whole gated file is read alone; a module file it declares would go uncounted.
            if rel in whole and re.match(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*;", line):
                gaps.append(f"{rel}:{number + 1}: a module file declared in a gated test file is not read")
        spans = []  # (item start, end, opens a block of fixtures)
        if rel in whole:
            spans.append((0, len(lines), "gated test files"))
        else:
            for gate, line in enumerate(lines):
                if is_test_support_gate(line):
                    first, end = gated_span(lines, gate)
                    kind = "fixture modules" if first < len(lines) and GATED_MOD_BLOCK.match(lines[first]) else "single items"
                    spans.append((first, end, kind))
        if not spans:
            continue
        for number, text in public_item_lines(rel, lines):
            if number in skip:
                continue
            for start, end, kind in spans:
                if start <= number < end:
                    head = text.split(": ", 1)[1]
                    # A `mod` line (its items count) and a field (the struct counts) are
                    # not items; a re-export counts once per kernel item it names.
                    if head.startswith(("mod ", "field ")):
                        break
                    if head.startswith("use "):
                        statement, j = "", number
                        while j < len(lines) and ";" not in statement:
                            statement += " " + lines[j].split("//", 1)[0]
                            j += 1
                        body = statement.split("use", 1)[1].split(";", 1)[0].strip()
                        # A path into std or another querymt package names no kernel item.
                        if re.match(r"(::|std::|core::|alloc::|querymt)", body):
                            break
                        if "*" in body:
                            gaps.append(f"{rel}:{number + 1}: a gated wildcard re-export is not counted; name its items")
                            break
                        for path in re.split(r"[{},]", body):
                            name = path.strip().split(" as ", 1)[0].split("::")[-1].strip()
                            if name in defined:
                                groups[kind].append(f"{rel}: use {name}")
                        break
                    groups[kind].append(text)
                    break
    return {group: sorted(items) for group, items in groups.items()}, gaps


def dependencies(manifest: Path, include_dev: bool = True):
    """Names of the `[dependencies]`, `[build-dependencies]` and `[dev-dependencies]`
    of a Cargo.toml (the target-specific tables included; without the
    dev-dependencies when `include_dev` is false). A renamed dependency
    (`alias = { package = "..." }`) is listed under both names."""
    names, table = [], None
    package_key = re.compile(r"""\bpackage\s*=\s*["']([^"']+)["']""")
    for line in manifest.read_text(encoding="utf-8").splitlines():
        # A header may carry a trailing comment: `[dependencies] # ...`.
        header = re.match(r"^\s*\[(.+?)\]\s*(?:#.*)?$", line)
        if header:
            table = header.group(1).strip()
            sub = re.search(r"(?:^|\.)(?:dev-|build-)?dependencies\.([A-Za-z0-9_-]+)$", table)
            if sub and (include_dev or not re.search(r"(?:^|\.)dev-dependencies\.", table)):
                names.append(sub.group(1))
            continue
        if table is None:
            continue
        if not include_dev and re.search(r"(^|\.)dev-dependencies$", table):
            continue
        if not include_dev and re.search(r"(?:^|\.)dev-dependencies\.[A-Za-z0-9_-]+$", table):
            continue
        if re.search(r"(^|\.)(dev-|build-)?dependencies$", table):
            key = re.match(r"^\s*([A-Za-z0-9_.-]+)\s*=", line)
            if key:
                names.append(key.group(1).split(".")[0])
                renamed = package_key.search(line)
                if renamed:
                    names.append(renamed.group(1))
        elif re.search(r"(?:^|\.)(?:dev-|build-)?dependencies\.[A-Za-z0-9_-]+$", table):
            renamed = re.match(r"""^\s*package\s*=\s*["']([^"']+)["']""", line)
            if renamed:
                names.append(renamed.group(1))
    return sorted(set(names))


def package_name(manifest: Path):
    match = re.search(r'^\s*name\s*=\s*"([^"]+)"', manifest.read_text(encoding="utf-8"), re.M)
    return match.group(1) if match else None


def check_edges(root: Path, allowance):
    errors = []
    allowed = allowance.get("allowed_edges", {})
    for manifest in sorted((root / "crates").glob("*/Cargo.toml")):
        name = package_name(manifest)
        if name is None:
            continue
        deps = dependencies(manifest)
        if name == KERNEL_PACKAGE:
            for dep in deps:
                if dep in FEATURE_PACKAGES:
                    errors.append(f"the kernel package {name} depends on the feature package {dep}")
        elif name in FEATURE_PACKAGES:
            # A test-only edge (DEV-135) is allowed as a dev-dependency only: a
            # `[dependencies]` or `[build-dependencies]` entry for the pair still fails.
            production = dependencies(manifest, include_dev=False)
            test_only = allowance.get("test_only_edges", {}).get(name, [])
            for dep in deps:
                if dep not in FEATURE_PACKAGES or dep in allowed.get(name, []):
                    continue
                if dep in test_only and dep not in production:
                    continue
                errors.append(
                    f"{name} depends on the feature package {dep}, which "
                    f"scripts/agent-kernel-allowance.json does not list"
                    + (" as an edge (it lists a test-only edge, which a dev-dependency only may use)" if dep in test_only else "")
                )
    return errors


TYPE_DEF = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|type|union)\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)"
)
PUB_TYPE_DEF = re.compile(
    r"^\s*pub\s+(?:struct|enum|trait|type|union)\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)"
)
FN_DEF = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)")
PUB_FN_DEF = re.compile(r"^\s*pub\s+(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?fn\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)")


def package_dirs(root: Path):
    """name -> directory of every package under crates/."""
    out = {}
    for manifest in sorted((root / "crates").glob("*/Cargo.toml")):
        name = package_name(manifest)
        if name:
            out[name] = manifest.parent
    return out


def source_files(directory: Path):
    return [(path.relative_to(directory).as_posix(), path) for path in sorted(directory.rglob("*.rs"))]


def code_lines(path: Path):
    """The lines of a file without comments (test code included)."""
    return strip_comments_outside_strings(path.read_text(encoding="utf-8").split("\n"))


def defined_names(files, pattern):
    names = set()
    for _, path in files:
        for line in code_lines(path):
            match = pattern.match(line)
            if match:
                names.add(match.group("name"))
    return names


# Public functions of a moved package whose names other packages use for their
# own methods (the mesh's node manager calls the schedule methods of the
# `ScheduleControl` port, which the scheduler implements).
IGNORED_FNS = {
    "querymt-agent-scheduler": {"create_schedule", "list_schedules"},
}
# The same, ignored only in the files of one other feature package (moved
# package, scanned package) -> names; kernel files are still scanned for them.
# The dotagents reconciler calls `get_schedule` and `delete_schedule` on the
# `ScheduleRepository` of `querymt-agent-core`, not on the scheduler.
IGNORED_FNS_IN = {
    ("querymt-agent-scheduler", "querymt-agent-dotagents"): {"delete_schedule", "get_schedule"},
}


def moved_package_items(root: Path, name: str, directory: Path, kernel_defs):
    """(type names, function names) that name a package that left the kernel."""
    files = source_files(directory / "src")
    types = defined_names(files, PUB_TYPE_DEF)
    types -= GENERIC_TYPES.get(name, set())
    types -= kernel_defs["types"]  # a kernel type of the same name is not a reference
    words = [w.lower() for w in DISTINCTIVE_FN_WORDS.get(name, [])]
    fns = {
        fn
        for fn in defined_names(files, PUB_FN_DEF)
        if any(w in fn.lower() for w in words)
    }
    fns -= kernel_defs["fns"]
    fns -= IGNORED_FNS.get(name, set())
    return types, fns


def scan_lines(lines, patterns, types, fns, crate_ident):
    """Yield (line number, what, text) for every reference in comment-free lines."""
    word = lambda names: re.compile(r"\b(?:%s)\b" % "|".join(sorted(map(re.escape, names)))) if names else None
    type_re = word(types)
    # A function is named by a call or a path (`.name(`, `::name`), so the word
    # in a string literal or a identifier of another shape is not a reference.
    fn_re = (
        re.compile(r"(?:\.|::)\s*(?:%s)\b" % "|".join(sorted(map(re.escape, fns)))) if fns else None
    )
    crate_re = re.compile(r"\b%s\b" % re.escape(crate_ident))
    file_res = [re.compile(p) for p in patterns]
    for number, line in enumerate(lines, 1):
        if crate_re.search(line):
            yield number, f"the package path `{crate_ident}`", line
        for regex in file_res:
            hit = regex.search(line)
            if hit:
                yield number, f"the moved file or module `{hit.group(0)}`", line
        if type_re:
            hit = type_re.search(line)
            if hit:
                yield number, f"the public type `{hit.group(0)}`", line
        if fn_re:
            hit = fn_re.search(line)
            if hit:
                yield number, f"the public function `{hit.group(0).lstrip('.: ')}`", line


LITERAL = re.compile(r""""(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])'""")


def strip_cfg_test_items(lines):
    """The lines without the items a `#[cfg(test)]` attribute of their own gates (the
    line numbers are kept): a test-only edge's package may name the other package there.
    Braces inside one-line string and char literals do not count."""
    out, i = [], 0
    while i < len(lines):
        if not CFG_TEST.match(lines[i]):
            out.append(lines[i])
            i += 1
            continue
        depth, j, opened = 0, i + 1, False
        while j < len(lines):
            code = LITERAL.sub('""', lines[j])
            depth += code.count("{") - code.count("}")
            opened = opened or "{" in code
            j += 1
            if (opened and depth <= 0) or (not opened and code.rstrip().endswith(";")):
                break
        out.extend([""] * (j - i))
        i = j
    return out


def production_code_lines(rel: str, path: Path):
    """The comment-free lines of a file without its `#[cfg(test)]` items (test modules
    included), so production code after a test module is still read; a test file has none."""
    if TEST_FILE.search(rel):
        return []
    return strip_cfg_test_items(code_lines(path))


def reference_scan(root: Path, allowance):
    """Design D15: names of a package that has left the kernel, in kernel files
    and in other feature packages. Returns (errors, every reference found)."""
    errors, found = [], []
    dirs = package_dirs(root)
    extracted = [name for name in FEATURE_PACKAGES if name in dirs]
    for name in extracted:
        if name not in MOVED_FILES:
            errors.append(
                f"{name} is a package but has no entry in MOVED_FILES of scripts/check-agent-kernel.py "
                f"(add the module paths and files it took out of the kernel)"
            )
    kernel = kernel_files(root)
    kernel_defs = {"types": defined_names(kernel, TYPE_DEF), "fns": defined_names(kernel, FN_DEF)}
    allowed = allowance.get("allowed_edges", {})
    for name in extracted:
        crate_ident = name.replace("-", "_")
        types, fns = moved_package_items(root, name, dirs[name], kernel_defs)
        patterns = MOVED_FILES.get(name, [])
        # (1) kernel-list files, test code included
        for rel, path in kernel:
            for number, what, text in scan_lines(code_lines(path), patterns, types, fns, crate_ident):
                where = f"{KERNEL_SRC}/{rel}:{number}"
                found.append(f"{where}: names {what}: {text.strip()}")
                errors.append(f"kernel file {where} names {what} of {name}")
        # (2) other feature packages, unless the edge is allowed
        for other in extracted:
            if other == name or name in allowed.get(other, []):
                continue
            other_dir = dirs[other]
            other_fns = fns - IGNORED_FNS_IN.get((name, other), set())
            # A test-only edge (DEV-135): the production code of `other` is still scanned.
            test_only = name in allowance.get("test_only_edges", {}).get(other, [])
            for rel, path in source_files(other_dir / "src"):
                lines = production_code_lines(rel, path) if test_only else code_lines(path)
                for number, what, text in scan_lines(lines, patterns, types, other_fns, crate_ident):
                    where = f"{other_dir.relative_to(root).as_posix()}/src/{rel}:{number}"
                    found.append(f"{where}: names {what}: {text.strip()}")
                    errors.append(f"{other} ({where}) names {what} of {name}, which design D1 does not allow")
    return errors, found


def _group_children(text: str, start: int):
    """The immediate children of the `{...}` use group that opens at `text[start]`
    (nested groups are skipped: `client_bridge::{A, B}` gives `client_bridge`)."""
    names, depth, current = [], 0, ""
    for char in text[start:]:
        if char == "{":
            depth += 1
            if depth == 1:
                continue
        elif char == "}":
            depth -= 1
            if depth == 0:
                break
        if depth == 1 and char == ",":
            names.append(current)
            current = ""
        elif depth >= 1:
            current += char
    names.append(current)
    return [name.strip().split("::")[0].split(" ")[0].strip() for name in names if name.strip()]


def _use_statement(lines, index: int) -> str:
    """The line at `index`, joined with the lines that follow while a use group it
    opens is not closed (rustfmt writes long groups over several lines)."""
    text = lines[index]
    if not re.search(r"\b(?:acp|control)::\{", text):
        return text
    following = index + 1
    while text.count("{") > text.count("}") and following < len(lines):
        text += " " + lines[following].strip()
        following += 1
    return text


def acp_references(root: Path):
    """(references, exception lines): production lines of the kernel list that name the
    ACP package (`crate::acp::` followed by a name outside `ACP_KEPT`, or
    `control::elicitation_recovery`, single or in a use group, also over several
    lines), and the lines of `acp/mod.rs` that declare or re-export a module that
    moves (the exception until task 9.3)."""
    found, exception = [], []
    for rel, path in kernel_files(root):
        lines = production_code_lines(rel, path)
        for number, line in enumerate(lines, 1):
            statement = _use_statement(lines, number - 1)
            names = []
            for match in re.finditer(r"\bacp::(?:(\{)|(\w+))", statement):
                names += _group_children(statement, match.start(1)) if match.group(1) else [match.group(2)]
            grouped = [
                child
                for match in re.finditer(r"\bcontrol::\{", statement)
                for child in _group_children(statement, match.end() - 1)
            ]
            if any(name and name not in ACP_KEPT for name in names) or (
                ELICITATION_PATH.search(statement) or "elicitation_recovery" in grouped
            ):
                found.append((rel, number, line.strip()))
            if rel == "acp/mod.rs":
                for pattern in (ACP_MOD_DECL, ACP_MOD_USE):
                    match = pattern.match(line)
                    kept = re.search(r"::(?:%s)\s*;" % "|".join(ACP_KEPT), line)
                    if match and match.group("name") not in ACP_KEPT and not kept:
                        exception.append((number, line.strip()))
    return found, exception


def mesh_references(root: Path):
    """Every production line of a kernel file that names the mesh in place."""
    found = []
    regexes = [re.compile(p) for p in MESH_REFERENCES]
    # Every file of the runtime that is not a mesh file (task 6.3).
    src = root / KERNEL_SRC
    files = []
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(src).as_posix()
        if TEST_FILE.search(rel) or any(fnmatch.fnmatch(rel, pattern) for pattern in MESH_FILES):
            continue
        files.append((rel, path))
    for rel, path in files:
        production = production_lines(rel, path.read_text(encoding="utf-8"))
        # Matched on code only: comments are stripped, string literals are
        # kept, so the gate `feature = "remote"` of a `cfg` is still seen.
        code = strip_comments_outside_strings(production)
        for number, (raw_line, code_line) in enumerate(zip(production, code), 1):
            if any(r.search(code_line) for r in regexes):
                found.append((rel, number, raw_line.strip()))
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=SCRIPTS.parent)
    parser.add_argument("--measure", action="store_true")
    parser.add_argument("--write-api", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    parser.add_argument("--measure-file", metavar="REL[:START-END]")
    args = parser.parse_args()
    root = args.root.resolve()

    if args.measure_file:
        rel, _, span = args.measure_file.partition(":")
        production = production_lines(rel, (root / KERNEL_SRC / rel).read_text(encoding="utf-8"))
        start, end = (int(n) for n in span.split("-")) if span else (1, len(production))
        if span and not 1 <= start <= end <= len(production):
            parser.error(f"range {span} is outside the {len(production)} production lines of {rel}")
        print(json.dumps({"file": rel, "lines": f"{start}-{end}", "production_lines": end - start + 1}, indent=2))
        return 0

    measured, api = measure(root)
    if args.measure:
        print(json.dumps(measured, indent=2))
        return 0
    api_file = SCRIPTS / "agent-kernel-public-api.txt"
    support_file = SCRIPTS / "agent-kernel-test-support.txt"
    support, support_gaps = test_support_items(root)
    support_lines = [f"{group} | {item}" for group in TEST_SUPPORT_GROUPS for item in support[group]]
    support_total = len(support_lines)
    if args.write_api:
        api_file.write_text("\n".join(api) + "\n", encoding="utf-8")
        support_file.write_text("\n".join(support_lines) + "\n", encoding="utf-8")
        print(f"wrote {len(api)} public items to {api_file}")
        print(f"wrote {support_total} test-support items to {support_file}")
        return 0

    allowance = json.loads((SCRIPTS / "agent-kernel-allowance.json").read_text(encoding="utf-8"))
    errors = []
    budget = allowance["production_lines"]
    if measured["production_lines"] > budget:
        errors.append(
            f"kernel production lines: {measured['production_lines']} exceed the budget {budget}"
        )
    errors.extend(check_edges(root, allowance))
    errors.extend(destination_check(root))
    stay_errors, stay_total = stay_check(root)
    errors.extend(stay_errors)
    support_limit = allowance.get("test_support_items")
    if support_limit is None:
        errors.append("the allowance file has no `test_support_items`")
    elif support_total > support_limit:
        errors.append(
            f"test-support items: {support_total} exceed the allowance {support_limit} "
            f"(a raise needs its deviation entry first)"
        )
    elif support_total < support_limit:
        print(f"note: lower the allowance of `test_support_items` from {support_limit} to {support_total}")
    errors.extend(f"test-support count: {gap}" for gap in support_gaps)
    committed_support = support_file.read_text(encoding="utf-8").splitlines() if support_file.exists() else []
    if committed_support != support_lines:
        before, after = set(committed_support), set(support_lines)
        for item in sorted(after - before):
            errors.append(f"test-support item not in the committed list: {item}")
        for item in sorted(before - after):
            errors.append(f"test-support item missing from the sources: {item}")
        errors.append("run scripts/check-agent-kernel.py --write-api and review the diff")
    mesh_refs = mesh_references(root)
    mesh_limit = allowance.get("references", {}).get("mesh")
    if mesh_limit is None:
        errors.append("the allowance file has no `references.mesh`")
    elif len(mesh_refs) > mesh_limit:
        errors.append(
            f"kernel-to-mesh references: {len(mesh_refs)} exceed the allowance {mesh_limit} "
            f"(--verbose lists them)"
        )
    elif len(mesh_refs) < mesh_limit:
        print(f"note: lower the allowance of `references.mesh` from {mesh_limit} to {len(mesh_refs)}")
    if args.verbose:
        for rel, number, text in mesh_refs:
            print(f"mesh reference: {KERNEL_SRC}/{rel}:{number}: {text}", file=sys.stderr)
    acp_refs, acp_exception = acp_references(root)
    acp_limit = allowance.get("references", {}).get("acp")
    if acp_limit is None:
        errors.append("the allowance file has no `references.acp`")
    elif len(acp_refs) > acp_limit:
        for rel, number, text in acp_refs:
            errors.append(
                f"kernel file {KERNEL_SRC}/{rel}:{number} names the ACP package (only "
                f"{', '.join(ACP_KEPT)} stay in `crate::acp`): {text}"
            )
        errors.append(f"kernel-to-ACP references: {len(acp_refs)} exceed the allowance {acp_limit}")
    elif len(acp_refs) < acp_limit:
        print(f"note: lower the allowance of `references.acp` from {acp_limit} to {len(acp_refs)}")
    if args.verbose:
        for number, text in acp_exception:
            print(f"acp/mod.rs exception: {KERNEL_SRC}/acp/mod.rs:{number}: {text}", file=sys.stderr)
    scan_errors, scan_found = reference_scan(root, allowance)
    errors.extend(scan_errors)
    if args.verbose:
        for reference in scan_found:
            print(f"reference: {reference}", file=sys.stderr)

    committed = api_file.read_text(encoding="utf-8").splitlines() if api_file.exists() else []
    if committed != api:
        before, after = set(committed), set(api)
        for item in sorted(after - before):
            errors.append(f"public item not in the committed list: {item}")
        for item in sorted(before - after):
            errors.append(f"public item missing from the sources: {item}")
        if committed != api and before == after:
            errors.append("the committed list of public items is not in sorted order")
        errors.append("run scripts/check-agent-kernel.py --write-api and review the diff")

    if measured["production_lines"] < budget:
        print(f"note: lower the line budget from {budget} to {measured['production_lines']}")
    if errors:
        print("agent kernel check FAILED:", file=sys.stderr)
        for error in errors:
            print(f"  - {error}", file=sys.stderr)
        return 1
    print(
        f"agent kernel check passed: {measured['files']} files, "
        f"{measured['production_lines']} production lines (budget {budget}), "
        f"{len(api)} public items"
    )
    print(
        f"references from the kernel list into the ACP package: {len(acp_refs)}; "
        f"acp/mod.rs exception (declarations and re-exports of moving modules, gone in 9.3): {len(acp_exception)} lines"
    )
    counts = ", ".join(f"{group} {len(support[group])}" for group in TEST_SUPPORT_GROUPS)
    print(f"test-support items (list {support_file.name}): {counts}; total {support_total} (allowance {support_limit})")
    print(f"{TEST_SUPPORT_STAYS_NAME} (not in production_lines): {stay_total} lines in {len(TEST_SUPPORT_STAYS)} entries")
    return 0


if __name__ == "__main__":
    sys.exit(main())
