#!/usr/bin/env python3
"""Count what the Cargo feature `test-support` compiles into a library (task 11.3).

For every module (`mod x;` file or `mod x { .. }` inline) that is gated by
`cfg(feature = "test-support")` or `cfg(any(test, feature = "test-support"))` the
script prints its lines and the number of `#[test]` / `#[tokio::test]`
functions inside. A module gated by the feature that holds a test function is a
violation of the rule "a file with tests is never a `pub mod` under
test-support"; the exit status is 1 when there is one. Items gated one by one
(a `#[cfg(..)] fn`) are counted separately as `item lines`, by their braces.

    scripts/count-test-support.py crates/agent-runtime/src [crates/agent-mesh/src ...]

Read-only; standard library only. Braces inside strings and comments are
skipped with a simple scanner, which is exact for this code base's gated
modules (checked against `wc -l` of the module files).
"""
import re
import sys
from pathlib import Path

# Named exceptions of task 11.8 (deviations.md DEV-60, user decision (a) of
# 2026-12-16): gated modules that still hold tests, pinned at today's size. The
# script fails when one of them grows in lines or in tests (it may shrink), and
# prints them as exceptions. Key: (declaring file suffix, module name).
# mcp_resume_tests when its mesh user is next touched. (delegation_loop_tests
# and handoff_tests were split in 8.3: the first is `cfg(test)` with its shared
# scenario in the gated test-free `delegation_loop_fixtures`, the second is
# `cfg(test)`; their two exceptions are gone.)
PINNED = {
    ("agent/handle/mod.rs", "mcp_resume_tests"): (1975, 36),
}

GATE = re.compile(r'#\[cfg\((?:any\(test, feature = "test-support"\)|feature = "test-support")\)\]')
MOD = re.compile(r"^\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s+(\w+)\s*(;|\{)")
TEST = re.compile(r"#\[(?:tokio::)?test\b")
ITEM = re.compile(r"^\s*(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|impl|trait|const|static|use|type)\b")


def is_test_fn(line):
    """A `#[test]` attribute, not a mention of it in a comment."""
    return bool(TEST.search(line)) and not line.lstrip().startswith("//")


def brace_end(lines, start):
    """Index of the line where the block that opens at/after `start` closes."""
    depth = 0
    opened = False
    in_block_comment = False
    for i in range(start, len(lines)):
        line = lines[i]
        j = 0
        in_str = False
        while j < len(line):
            c = line[j]
            two = line[j : j + 2]
            if in_block_comment:
                if two == "*/":
                    in_block_comment = False
                    j += 1
            elif in_str:
                if c == "\\":
                    j += 1
                elif c == '"':
                    in_str = False
            elif two == "//":
                break
            elif two == "/*":
                in_block_comment = True
                j += 1
            elif c == '"':
                in_str = True
            elif c == "'" and re.match(r"'(\\.|[^\\'])'", line[j:]):
                j += len(re.match(r"'(\\.|[^\\'])'", line[j:]).group(0)) - 1
            elif c == "{":
                depth += 1
                opened = True
            elif c == "}":
                depth -= 1
                if opened and depth == 0:
                    return i
            elif c == ";" and not opened and depth == 0:
                return i
            j += 1
    return len(lines) - 1


CFG_TEST = re.compile(r"#\[cfg\(test\)\]")
MOD_DECL = re.compile(r"^\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s+(\w+)\s*;")


def feature_lines(lines):
    """The lines that a build with the feature and without `cfg(test)` compiles:
    an item under a plain `#[cfg(test)]` is skipped. Returns (lines, skipped file mods)."""
    out = []
    skipped_mods = []
    i = 0
    while i < len(lines):
        if CFG_TEST.search(lines[i]):
            j = i + 1
            while j < len(lines) and lines[j].strip().startswith("#["):
                j += 1
            if j < len(lines):
                d = MOD_DECL.match(lines[j])
                if d:
                    skipped_mods.append(d.group(1))
                    i = j + 1
                    continue
                i = brace_end(lines, j) + 1
                continue
        out.append(lines[i])
        i += 1
    return out, skipped_mods


def main():
    roots = [Path(a) for a in sys.argv[1:]] or [Path("crates/agent-runtime/src")]
    violations = 0
    exceptions = 0
    module_lines = 0
    item_lines = 0
    for root in roots:
        for path in sorted(root.rglob("*.rs")):
            lines = path.read_text(errors="ignore").split("\n")
            i = 0
            while i < len(lines):
                if not GATE.search(lines[i]):
                    i += 1
                    continue
                j = i + 1
                while j < len(lines) and lines[j].strip().startswith("#["):
                    j += 1
                if j >= len(lines):
                    break
                m = MOD.match(lines[j])
                if m and m.group(2) == "{":
                    end = brace_end(lines, j)
                    body, _ = feature_lines(lines[i : end + 1])
                    n = len(body)
                    tests = sum(1 for line in body if is_test_fn(line))
                    kind = "inline"
                    i = end + 1
                elif m:
                    name = m.group(1)
                    cands = [path.parent / f"{name}.rs", path.parent / name / "mod.rs"]
                    if path.name not in ("mod.rs", "lib.rs", "main.rs"):
                        cands.insert(0, path.parent / path.stem / f"{name}.rs")
                    target = next((c for c in cands if c.exists()), None)
                    if target is None:
                        i = j + 1
                        continue
                    # Child modules: `x/mod.rs` has its children in `x/`, `x.rs` in `x/` next to it.
                    child_dir = target.parent if target.name == "mod.rs" else target.parent / target.stem
                    files = [target] + (sorted(child_dir.rglob("*.rs")) if child_dir.is_dir() else [])
                    n = 0
                    tests = 0
                    excluded = set()
                    for f in dict.fromkeys(files):
                        if f in excluded:
                            continue
                        text = f.read_text(errors="ignore").split("\n")
                        if text and text[-1] == "":
                            text.pop()
                        body, skipped = feature_lines(text)
                        for s in skipped:
                            excluded.add(f.parent / f"{s}.rs")
                            excluded.add(f.parent / s / "mod.rs")
                        n += len(body)
                        tests += sum(1 for line in body if is_test_fn(line))
                    kind = "file"
                    i = j + 1
                elif ITEM.match(lines[j]):
                    end = brace_end(lines, j)
                    item_lines += end - i + 1
                    i = end + 1
                    continue
                else:
                    i = j
                    continue
                module_lines += n
                flag = "  <-- has tests" if tests else ""
                pin = next((v for (suffix, name), v in PINNED.items()
                            if name == m.group(1) and path.as_posix().endswith(suffix)), None)
                if tests and pin:
                    if n > pin[0] or tests > pin[1]:
                        flag = f"  <-- EXCEPTION GREW (pinned {pin[0]} lines, {pin[1]} tests)"
                        violations += 1
                    else:
                        flag = f"  <-- exception (pinned {pin[0]} lines, {pin[1]} tests; may not grow)"
                        exceptions += 1
                elif tests:
                    violations += 1
                print(f"{n:6} lines {tests:4} tests  {kind:6} {path}:{i if kind == 'file' else i - n + 1}  mod {m.group(1)}{flag}")
    print(f"gated modules: {module_lines} lines; gated single items: {item_lines} lines; "
          f"modules with tests: {violations} (+ {exceptions} pinned exceptions)")
    return 1 if violations else 0


if __name__ == "__main__":
    sys.exit(main())
