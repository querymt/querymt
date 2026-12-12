#!/usr/bin/env python3
"""Package boundary check from resolved references (rust-analyzer SCIP indexes).

`scripts/check-agent-kernel.py` keeps the line budget and the public-item list.
This tool replaces its text scan: every reference that rust-analyzer resolved
(re-exports, globs, macros and `super::` paths included) is attributed to the
package that owns the file of the referencing code and to the package that
owns the file of the definition. A reference from package X into package Y is
printed when design D1 of openspec/changes/split-runtime-into-kernel-and-extensions
has no X -> Y edge. Packages that are not extracted yet are real packages for
this tool: a runtime file belongs to the package that D1 gives it (PACKAGE_RULES).

Produce one index per crate (about 4 minutes each, they can run in parallel):

    rust-analyzer scip crates/agent-runtime   --output target/scip/runtime.scip
    rust-analyzer scip crates/agent-mesh      --output target/scip/mesh.scip
    rust-analyzer scip crates/agent-scheduler --output target/scip/scheduler.scip
    rust-analyzer scip crates/agent-testkit   --output target/scip/testkit.scip   # when it exists

Decode (needs `protobuf`; `uv` provides it ad hoc; `scripts/scip_pb2.py` is
generated from sourcegraph/scip's scip.proto with `protoc --python_out=scripts`):

    uv run --with protobuf scripts/arch-boundary.py --dir target/scip
    uv run --with protobuf scripts/arch-boundary.py --dir target/scip --verbose
    uv run --with protobuf scripts/arch-boundary.py --dir target/scip --expect-zero 'mesh->*' --expect-zero 'scheduler->*'

`--dir` loads `runtime`, `mesh`, `scheduler`, `testkit`, `agent` (the
composition root) `.scip` files that exist; `--index crates/x=file` adds one by
hand. A definition in a crate that has no index is attributed by crate name
only when the referencing crate is indexed too, so index every package that
should be visible as a target.

Output: per edge (X -> Y) the number of references, per file pair the count and
the most referenced symbols, and with --verbose every reference as
file:line symbol. A reference counts once per occurrence; module-path segments
(`crate::a::b::`) are counted too and shown separately ("modules") so that an
item-only number is available. Test code is skipped (files named *tests*,
test_utils/, tests/, `test_*.rs`, in-file modules named `tests`, `*_tests`,
`test_*`); --include-tests keeps it.
Exit status 1 when an --expect-zero pattern (`src->dst`, `*` allowed) matches
an edge that has references, so the tool can run in CI over fresh indexes.
"""
import argparse
import collections
import fnmatch
import importlib.util
import sys
from pathlib import Path

ROLE_DEFINITION = 0x1

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent

# crate directory -> package name for crates whose whole source is one package.
CRATE_PACKAGE = {
    "crates/agent-mesh": "mesh",
    "crates/agent-scheduler": "scheduler",
    "crates/agent-testkit": "testkit",
    "crates/agent": "root",
    "crates/agent-kernel": "kernel",
    "crates/agent-config": "config",
    "crates/agent-worktree": "worktree",
    "crates/agent-delegation": "delegation",
    "crates/agent-skills": "skills",
    "crates/agent-dotagents": "dotagents",
    "crates/agent-hooks": "hooks",
    "crates/agent-providers": "providers",
    "crates/agent-middleware": "middleware",
    "crates/agent-acp": "acp",
}
RUNTIME_CRATE = "crates/agent-runtime"
DEFAULT_INDEXES = {
    "runtime": RUNTIME_CRATE,
    "mesh": "crates/agent-mesh",
    "scheduler": "crates/agent-scheduler",
    "hooks": "crates/agent-hooks",
    "testkit": "crates/agent-testkit",
    "agent": "crates/agent",
}

# D1 file-to-package map of the files that are still in crates/agent-runtime/src
# (paths relative to it; "x/" is a directory, a glob has `*`). The first match
# wins; what matches nothing is the kernel (see --show-map).
PACKAGE_RULES = [
    ("config", ["config/", "template.rs"]),
    ("testkit", ["test_utils/"]),
    ("worktree", ["agent/handle/ext_worktree_ops.rs"]),
    (
        "delegation",
        [
            "delegation/",
            "agent/builtin_tools/delegate.rs",
            "agent/handle/delegation_hold.rs",
            "agent/handle/roster_changes.rs",
            "agent/handle/ext_roster.rs",
            "agent/delegation_loop_tests.rs",
        ],
    ),
    ("skills", ["skills/", "slash_commands/", "agent/slash_reload.rs"]),
    ("dotagents", ["dotagents/"]),
    (
        "providers",
        [
            "auth/",
            "mcp_auth.rs",
            "model_inventory.rs",
            "model_registry.rs",
            "agent/handle/ext_auth.rs",
            "agent/handle/ext_models.rs",
            "agent/handle/model_registry.rs",
            "session/recipes.rs",
            "session/recipes/",
            "agent/recipe_downloads.rs",
            "agent/handle/ext_recipes.rs",
        ],
    ),
    (
        "middleware",
        [
            f"middleware/{n}.rs"
            for n in "output_limit dedup_check parallel_edit_guard context modes limits presets".split()
        ],
    ),
    (
        "root",
        [
            "api/",
            "profile_host.rs",
            "agent/handle/ext_profiles.rs",
            "agent/handle/ext_plugins.rs",
            "plugin_update.rs",
            "knowledge/",
            "agent/repository_delivery.rs",
        ],
    ),
    # The kernel keeps these acp/ files and constants (D1); everything else in
    # acp/ and the elicitation-recovery control file is the acp package.
    ("kernel", ["acp/client_bridge.rs", "acp/cwd.rs", "acp/trace_context.rs"]),
    ("acp", ["acp/", "control/elicitation_recovery.rs"]),
]

# D1 edges. Every package may use the kernel and config; testkit is used from
# tests only (dev edge), so a non-test reference into it is a violation.
ALLOWED = {
    "kernel": {"config"},
    "config": set(),
    "testkit": {"kernel", "config"},
    "delegation": {"kernel", "config", "worktree"},
    "dotagents": {"kernel", "config", "delegation", "skills"},
    "root": None,  # the composition root may use every package
}
DEFAULT_ALLOWED = {"kernel", "config"}

# Named exceptions (design D1, deviations.md DEV-59 (f), user decision f1 of
# 2026-12-16; tasks 11.6, 7.9, 9.6). An exception covers the references of one
# source file into a set of definition files, pinned at a total that may only go
# down: a total above the pin, or a reference from any other file, is a
# violation. Task 7.9 removes the entry when it cuts the profile-host calls, and
# 9.6 moves the profile handlers. No new profile-host call from the mesh before.
# The pin is checked on production code; --include-tests does not check it.
EXCEPTIONS = [
    {
        "name": "mesh node_manager -> profile host (7.9, 9.6)",
        "edge": ("mesh", "root"),
        "src": "crates/agent-mesh/src/node_manager.rs",
        "dst": [
            "crates/agent-runtime/src/profile_host.rs",
            "crates/agent-runtime/src/agent/handle/ext_profiles.rs",
        ],
        "pinned": 25,
    },
]


def load_kernel_lists():
    """KERNEL_INCLUDE / KERNEL_EXCLUDE of check-agent-kernel.py (design D1 kernel row)."""
    path = HERE / "check-agent-kernel.py"
    spec = importlib.util.spec_from_file_location("check_agent_kernel", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.KERNEL_INCLUDE, module.KERNEL_EXCLUDE


def matches(rel, patterns):
    for p in patterns:
        if "*" in p:
            if fnmatch.fnmatch(rel, p):
                return True
        elif p.endswith("/"):
            if rel.startswith(p):
                return True
        elif rel == p:
            return True
    return False


class PackageMap:
    def __init__(self):
        self.kernel_include, self.kernel_exclude = load_kernel_lists()

    def of(self, path: str) -> str:
        """Package of a repo-relative path."""
        if path.startswith(RUNTIME_CRATE + "/src/"):
            rel = path[len(RUNTIME_CRATE + "/src/"):]
            for name, patterns in PACKAGE_RULES:
                if matches(rel, patterns):
                    return name
            # An explicit kernel-list file, or (default) a file D1 does not
            # place elsewhere.
            return "kernel"
        for crate, name in CRATE_PACKAGE.items():
            if path.startswith(crate + "/"):
                return name
        return "other:" + "/".join(path.split("/")[:2])

    def explicit_kernel(self, rel: str) -> bool:
        return matches(rel, self.kernel_include) and not matches(rel, self.kernel_exclude)


def is_test_path(rel: str) -> bool:
    parts = rel.split("/")
    name = parts[-1]
    return (
        "test_utils" in parts
        or "tests" in parts
        or name in ("tests.rs", "test_support.rs")
        or name.startswith("test_")
        or name.endswith("_tests.rs")
        or name.endswith("_test.rs")
        or "_tests" in name
    )


def split_symbol(sym: str):
    parts = sym.split(" ", 4)
    if len(parts) < 5:
        return None
    return parts[2], parts[4]


def load_index(path: Path):
    for candidate in (HERE, path.parent):
        if (candidate / "scip_pb2.py").exists():
            sys.path.insert(0, str(candidate))
            break
    import scip_pb2  # noqa: E402

    idx = scip_pb2.Index()
    idx.ParseFromString(path.read_bytes())
    return idx


def is_test_module_symbol(sym: str) -> bool:
    """An in-file module named like test code: `tests`, `*_tests`, `test_*`, `tests_common`."""
    if not sym.endswith("/"):
        return False
    name = sym.rstrip("/").rsplit("/", 1)[-1]
    return name in ("tests", "tests_common") or name.endswith("_tests") or name.startswith("test_")


def test_module_lines(doc):
    """Line ranges of the in-file test modules of a document (enclosing ranges of their definitions)."""
    out = []
    for occ in doc.occurrences:
        if not occ.symbol_roles & ROLE_DEFINITION:
            continue
        if not is_test_module_symbol(occ.symbol):
            continue
        r = list(occ.enclosing_range)
        if r:
            out.append((r[0], r[0] if len(r) == 3 else r[2]))
    return out


def occ_line(occ) -> int:
    return occ.range[0] if occ.range else -1


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--dir", help="directory with runtime.scip, mesh.scip, scheduler.scip, testkit.scip, agent.scip")
    ap.add_argument("--index", action="append", default=[], metavar="CRATE_DIR=FILE")
    ap.add_argument("--include-tests", action="store_true")
    ap.add_argument("--verbose", action="store_true", help="print every reference")
    ap.add_argument("--from", dest="only_from", help="only edges from this package")
    ap.add_argument("--to", dest="only_to", help="only edges into this package")
    ap.add_argument("--top", type=int, default=6, help="symbols shown per file pair")
    ap.add_argument("--expect-zero", action="append", default=[], metavar="SRC->DST")
    ap.add_argument("--show-map", action="store_true", help="print the file-to-package map and exit")
    ap.add_argument("--all-edges", action="store_true", help="also print the allowed edges")
    args = ap.parse_args()

    pm = PackageMap()
    indexes = []
    if args.dir:
        for stem, crate in DEFAULT_INDEXES.items():
            p = Path(args.dir) / f"{stem}.scip"
            if p.exists():
                indexes.append((crate, p))
    for spec in args.index:
        crate, _, file = spec.partition("=")
        indexes.append((crate.rstrip("/"), Path(file)))
    if not indexes:
        ap.error("no index: use --dir or --index")

    loaded = [(crate, load_index(path)) for crate, path in indexes]

    # symbol -> repo-relative file of its definition, over every index
    defs = {}
    for crate, idx in loaded:
        for doc in idx.documents:
            for occ in doc.occurrences:
                if occ.symbol_roles & ROLE_DEFINITION and not occ.symbol.startswith("local "):
                    defs.setdefault(occ.symbol, f"{crate}/{doc.relative_path}")

    if args.show_map:
        for crate, idx in loaded:
            for doc in sorted(idx.documents, key=lambda d: d.relative_path):
                path = f"{crate}/{doc.relative_path}"
                pkg = pm.of(path)
                # A runtime file that falls to the kernel by default without
                # being on the kernel list of check-agent-kernel.py is marked.
                if pkg == "kernel" and path.startswith(RUNTIME_CRATE + "/src/"):
                    if not pm.explicit_kernel(path[len(RUNTIME_CRATE + "/src/"):]):
                        pkg = "kernel?"
                print(f"{pkg:12} {path}")
        return 0

    # (src package, dst package) -> {(src file, dst file): Counter(symbol)} and lines
    edges = collections.defaultdict(lambda: collections.defaultdict(collections.Counter))
    lines = collections.defaultdict(list)
    modules = collections.Counter()
    modules_pair = collections.Counter()
    for crate, idx in loaded:
        for doc in idx.documents:
            rel = f"{crate}/{doc.relative_path}"
            if not args.include_tests and is_test_path(rel):
                continue
            src_pkg = pm.of(rel)
            tr = [] if args.include_tests else test_module_lines(doc)
            for occ in doc.occurrences:
                sym = occ.symbol
                if not sym or sym.startswith("local ") or occ.symbol_roles & ROLE_DEFINITION:
                    continue
                dst = defs.get(sym)
                if not dst or dst == rel:
                    continue
                if tr:
                    ln = occ_line(occ)
                    if any(a <= ln <= b for a, b in tr):
                        continue
                dst_pkg = pm.of(dst)
                # A production reference into test code is dropped, except into
                # the testkit: D1 gives it a dev edge only, so that one counts.
                if not args.include_tests and is_test_path(dst) and dst_pkg != "testkit":
                    continue
                if dst_pkg == src_pkg:
                    continue
                # A top-level module is defined by its `mod` line in the crate
                # root, which says nothing about the package of its files.
                if sym.endswith("/") and dst.endswith("/src/lib.rs"):
                    continue
                name = split_symbol(sym)[1]
                edges[(src_pkg, dst_pkg)][(rel, dst)][name] += 1
                lines[(src_pkg, dst_pkg)].append((rel, occ_line(occ) + 1, name, dst))
                if sym.endswith("/"):
                    modules[(src_pkg, dst_pkg)] += 1
                    modules_pair[(rel, dst)] += 1

    # Named exceptions: take the pinned file pairs out of the violations.
    exception_rows = []
    for ex in EXCEPTIONS:
        edge = ex["edge"]
        pairs = edges.get(edge, {})
        count = 0
        for key in [k for k in pairs if k[0] == ex["src"] and k[1] in ex["dst"]]:
            count += sum(pairs[key].values())
            modules[edge] -= modules_pair[key]
            del pairs[key]
        lines[edge] = [l for l in lines.get(edge, []) if not (l[0] == ex["src"] and l[3] in ex["dst"])]
        if not pairs:
            edges.pop(edge, None)
        over = count > ex["pinned"] and not args.include_tests
        exception_rows.append((ex, count, over))

    def allowed(src, dst):
        if src in ALLOWED and ALLOWED[src] is None:
            return True
        return dst in ALLOWED.get(src, DEFAULT_ALLOWED)

    rows = []
    for (src, dst), pairs in edges.items():
        total = sum(sum(c.values()) for c in pairs.values())
        rows.append((src, dst, total, modules[(src, dst)], allowed(src, dst)))
    rows.sort(key=lambda r: (r[4], -r[2]))

    print("indexes: " + ", ".join(f"{c} ({len(i.documents)} files)" for c, i in loaded))
    print(f"{'edge':34} {'refs':>6} {'modules':>8}  D1")
    violations = 0
    for src, dst, total, mods, ok in rows:
        if args.only_from and src != args.only_from or args.only_to and dst != args.only_to:
            continue
        if ok and not args.all_edges:
            continue
        if not ok:
            violations += total
        print(f"{src + ' -> ' + dst:34} {total:6} {mods:8}  {'allowed' if ok else 'NO EDGE'}")
        if ok:
            continue
        pairs = edges[(src, dst)]
        for (a, b), syms in sorted(pairs.items(), key=lambda kv: -sum(kv[1].values())):
            n = sum(syms.values())
            top = ", ".join(f"{s.rstrip('/').rsplit('/', 1)[-1]}x{k}" for s, k in syms.most_common(args.top))
            print(f"    {n:5}  {a} -> {b}\n           {top}")
        if args.verbose:
            for f, ln, name, _ in sorted(lines[(src, dst)]):
                print(f"      {f}:{ln} {name}")
    print(f"\nreferences without a D1 edge: {violations}")

    failed = False
    for ex, count, over in exception_rows:
        print(f"exception: {ex['name']}: {ex['edge'][0]}->{ex['edge'][1]} {count} references "
              f"(pinned at {ex['pinned']}, may only go down; {ex['src']} -> {', '.join(ex['dst'])})")
        if over:
            print(f"FAIL: exception '{ex['name']}' has {count} references, above its pin of {ex['pinned']}")
            failed = True
        elif count < ex["pinned"] and not args.include_tests:
            print(f"      note: lower the pin of '{ex['name']}' to {count}")
    for pattern in args.expect_zero:
        for src, dst, total, _, ok in rows:
            if fnmatch.fnmatch(f"{src}->{dst}", pattern) and not ok and total:
                print(f"FAIL: {src}->{dst} has {total} references (expected none: {pattern})")
                failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
