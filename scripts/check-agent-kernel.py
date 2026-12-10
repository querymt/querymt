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
  * until task 10.2 removes this count: a progress word (mesh, peer, ...)
    occurs more often outside comments in the kernel files than the allowance
    says.

While everything is one crate (phases 2 to 8 of the change) Cargo cannot see
the boundary, so the kernel is the file list KERNEL_INCLUDE minus
KERNEL_EXCLUDE (design D1) inside crates/agent-runtime/src. The word count is
a progress meter and not the boundary: it cannot tell a seam from a renamed
dependency.

Usage:
  scripts/check-agent-kernel.py              check against the committed files
  scripts/check-agent-kernel.py --measure    print the measured values as JSON
  scripts/check-agent-kernel.py --write-api  regenerate the public-item list
  scripts/check-agent-kernel.py --verbose    also print every counted word
  scripts/check-agent-kernel.py --root DIR   check a checkout other than this one

Standard library only (Python 3.9+).
"""
import argparse
import json
import re
import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
KERNEL_SRC = "crates/agent-runtime/src"
KERNEL_PACKAGE = "querymt-agent-runtime"  # becomes querymt-agent-kernel in task 9.x

# The kernel file list of design D1, relative to KERNEL_SRC. A pattern that
# ends in "/" is a directory (every .rs file below it), anything else is a file.
KERNEL_INCLUDE = [
    "agent/execution/",
    *[
        f"agent/{name}.rs"
        for name in (
            "session_actor session_registry session_materializer messages core agent_config "
            "agent_config_builder turn_control tools utils objective event_chunk mcp "
            "mcp_server_set mcp_server_change session_mcp session_tool_inventory "
            "load_telemetry protocol undo snapshots undo_tests undo_integration_tests mod "
            "local_session"
        ).split()
    ],
    "agent/builtin_tools/",
    "session/",
    *[
        f"middleware/{name}.rs"
        for name in "middleware_driver driver factory state assembly error flow mod".split()
    ],
    "elicitation.rs",
    "error.rs",
    "send_agent.rs",
    "chat_session.rs",
    "acp/client_bridge.rs",
    "acp/cwd.rs",
    "acp/trace_context.rs",
    "control/tool_inventory.rs",
    "control/notifications.rs",
    # The kernel half of agent/handle/ (design D3).
    *[
        f"agent/handle/{name}.rs"
        for name in (
            "mod core session_control session_lifecycle session_config session_operation "
            "send_agent_impl send_agent_lifecycle send_agent_config agent_handle_impl "
            "admin_cancel runtime_observation"
        ).split()
    ],
    # The extension API (design D2).
    "extension/",
]
KERNEL_EXCLUDE = [
    "agent/builtin_tools/delegate.rs",
    "agent/builtin_tools/route_delegation_to_peer.rs",
    "agent/builtin_tools/use_remote_provider.rs",
    "session/recipes.rs",
    "session/recipes/",
]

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

# Progress words (design D15), counted case-insensitively as substrings.
WORDS = ["mesh", "peer", "delegat", "worktree", "skill", "schedul", "dotagent", "hook", "recipe"]

TEST_FILE = re.compile(r"(^|/)(tests|[^/]*_tests?)\.rs$")
CFG_TEST = re.compile(r"^\s*#\[cfg\(test\)\]\s*$")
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


def kernel_files(root: Path):
    src = root / KERNEL_SRC

    def matches(rel: str, patterns):
        return any(rel.startswith(p) if p.endswith("/") else rel == p for p in patterns)

    out = []
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(src).as_posix()
        if matches(rel, KERNEL_INCLUDE) and not matches(rel, KERNEL_EXCLUDE):
            out.append((rel, path))
    return out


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
                return lines[:index]
            break
    return lines


def strip_comments(lines):
    """The lines without `//` and `/* */` comments (strings are left as they are)."""
    out, in_block = [], False
    for line in lines:
        result, i = [], 0
        while i < len(line):
            if in_block:
                end = line.find("*/", i)
                if end < 0:
                    i = len(line)
                else:
                    in_block, i = False, end + 2
            elif line.startswith("//", i):
                break
            elif line.startswith("/*", i):
                in_block, i = True, i + 2
            else:
                result.append(line[i])
                i += 1
        out.append("".join(result))
    return out


def public_items(rel: str, lines):
    """`kind path` of every public item of the production part of a file."""
    items = []
    context = []  # (indent, name) of enclosing impl/trait/mod headers
    for line in lines:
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
            items.append(f"{rel}: {kind} {path}")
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
                    f"{rel}: {member.group('kind')} {'::'.join(c[1] for c in context)}::{member.group('name')}"
                )
                continue
        field = PUB_FIELD.match(line)
        if field and context:
            items.append(f"{rel}: field {'::'.join(c[1] for c in context)}::{field.group('name')}")
    return items


def measure(root: Path, verbose: bool = False):
    files = kernel_files(root)
    total = 0
    words = {word: 0 for word in WORDS}
    api = []
    for rel, path in files:
        text = path.read_text(encoding="utf-8")
        production = production_lines(rel, text)
        total += len(production)
        code = strip_comments(production)
        for number, line in enumerate(code, 1):
            lowered = line.lower()
            for word in WORDS:
                hits = lowered.count(word)
                if hits:
                    words[word] += hits
                    if verbose:
                        print(f"{word}: {KERNEL_SRC}/{rel}:{number}: {line.strip()}", file=sys.stderr)
        api.extend(public_items(rel, production))
    return {"files": len(files), "production_lines": total, "words": words}, sorted(api)


def dependencies(manifest: Path):
    """Names of the `[dependencies]`, `[build-dependencies]` and `[dev-dependencies]`
    of a Cargo.toml (the target-specific tables included). A renamed dependency
    (`alias = { package = "..." }`) is listed under both names."""
    names, table = [], None
    package_key = re.compile(r"""\bpackage\s*=\s*["']([^"']+)["']""")
    for line in manifest.read_text(encoding="utf-8").splitlines():
        # A header may carry a trailing comment: `[dependencies] # ...`.
        header = re.match(r"^\s*\[(.+?)\]\s*(?:#.*)?$", line)
        if header:
            table = header.group(1).strip()
            sub = re.search(r"(?:^|\.)(?:dev-|build-)?dependencies\.([A-Za-z0-9_-]+)$", table)
            if sub:
                names.append(sub.group(1))
            continue
        if table is None:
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
            for dep in deps:
                if dep in FEATURE_PACKAGES and dep not in allowed.get(name, []):
                    errors.append(
                        f"{name} depends on the feature package {dep}, which "
                        f"scripts/agent-kernel-allowance.json does not list"
                    )
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=SCRIPTS.parent)
    parser.add_argument("--measure", action="store_true")
    parser.add_argument("--write-api", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args()
    root = args.root.resolve()

    measured, api = measure(root, args.verbose)
    if args.measure:
        print(json.dumps(measured, indent=2))
        return 0
    api_file = SCRIPTS / "agent-kernel-public-api.txt"
    if args.write_api:
        api_file.write_text("\n".join(api) + "\n", encoding="utf-8")
        print(f"wrote {len(api)} public items to {api_file}")
        return 0

    allowance = json.loads((SCRIPTS / "agent-kernel-allowance.json").read_text(encoding="utf-8"))
    errors = []
    budget = allowance["production_lines"]
    if measured["production_lines"] > budget:
        errors.append(
            f"kernel production lines: {measured['production_lines']} exceed the budget {budget}"
        )
    for word, count in measured["words"].items():
        limit = allowance.get("words", {}).get(word)
        if limit is None:
            errors.append(f"word `{word}` has no allowance")
        elif count > limit:
            errors.append(f"word `{word}`: {count} occurrences exceed the allowance {limit}")
    errors.extend(check_edges(root, allowance))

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

    for word, count in measured["words"].items():
        limit = allowance.get("words", {}).get(word, count)
        if count < limit:
            print(f"note: lower the allowance of `{word}` from {limit} to {count}")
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
    return 0


if __name__ == "__main__":
    sys.exit(main())
