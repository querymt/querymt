#!/usr/bin/env python3
"""Module/crate dependency graph of one crate from a rust-analyzer SCIP index.

The edges come from rust-analyzer's name resolution (every reference is
resolved to its definition), not from matching `use` lines, so re-exports,
globs, macros and `super::` paths are all counted.

Produce the index once (about 4 minutes for agent-runtime):

    rust-analyzer scip crates/agent-runtime --output target/analysis/runtime.scip

Decode it (needs `protobuf` and `networkx`; `uv` provides both ad hoc):

    uv run --with protobuf --with networkx scripts/arch-graph.py \
        --scip target/analysis/runtime.scip --src crates/agent-runtime/src \
        --out target/analysis

`scip_pb2.py` is generated from sourcegraph/scip's scip.proto with
`protoc --python_out=target/analysis scip.proto`; the script looks for it next
to the index. Outputs, all under --out:

    graph-modules.json   module edges, cycles, per-module stats, external use
    graph-modules.dot    weighted module graph (render with graphviz)
    graph-agent.dot      the same one level deeper inside `agent/`
    graph-files.csv      file -> file edges with weights
    hubs.csv             most referenced symbols that cross module borders
    external.csv         module x external package reference counts

--cut A,B,C prints every edge between that set of modules and the rest, which
is the work list for extracting the set into its own crate.

Test code is skipped: files named *tests*, test_utils/, tests/, and anything
inside an in-file `mod tests`. Use --include-tests to keep it.
"""
import argparse
import collections
import csv
import json
import sys
from pathlib import Path

import networkx as nx

ROLE_DEFINITION = 0x1
ROLE_IMPORT = 0x2


def load_index(path: Path):
    sys.path.insert(0, str(path.parent))
    import scip_pb2  # noqa: E402

    idx = scip_pb2.Index()
    idx.ParseFromString(path.read_bytes())
    return idx


def is_test_path(rel: str) -> bool:
    parts = rel.split("/")
    name = parts[-1]
    return (
        parts[0] == "tests"
        or "test_utils" in parts
        or "tests" in parts
        or name in ("tests.rs", "test_support.rs")
        or name.endswith("_tests.rs")
        or "_tests" in name
    )


def module_of(rel: str, src_prefix: str, depth: int) -> str:
    """src/agent/execution/x.rs -> agent::execution (depth 2) or agent (depth 1)."""
    p = rel[len(src_prefix):] if rel.startswith(src_prefix) else rel
    parts = p.split("/")
    if parts[-1].endswith(".rs"):
        stem = parts[-1][:-3]
        parts = parts[:-1] + ([] if stem in ("mod", "lib") else [stem])
    if not parts:
        return "(root)"
    return "::".join(parts[:depth])


def split_symbol(sym: str):
    # "<scheme> <manager> <name> <version> <descriptors>"; spaces inside are doubled.
    parts = sym.split(" ", 4)
    if len(parts) < 5:
        return None
    return parts[2], parts[4]


def test_ranges(doc):
    """Line ranges of in-file `mod tests` so their occurrences can be skipped."""
    out = []
    for occ in doc.occurrences:
        if not occ.symbol_roles & ROLE_DEFINITION:
            continue
        if not (occ.symbol.endswith("/tests/") or occ.symbol.endswith("/tests_common/")):
            continue
        r = list(occ.enclosing_range) or None
        if occ.HasField("single_line_enclosing_range"):
            e = occ.single_line_enclosing_range
            r = [e.line, e.start_character, e.end_character]
        elif occ.HasField("multi_line_enclosing_range"):
            e = occ.multi_line_enclosing_range
            r = [e.start_line, e.start_character, e.end_line, e.end_character]
        if r:
            out.append((r[0], r[0] if len(r) == 3 else r[2]))
    return out


def occ_line(occ) -> int:
    if occ.HasField("single_line_range"):
        return occ.single_line_range.line
    if occ.HasField("multi_line_range"):
        return occ.multi_line_range.start_line
    return occ.range[0] if occ.range else -1


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--scip", required=True)
    ap.add_argument("--src", default="crates/agent-runtime/src", help="crate src dir, relative to the repo root")
    ap.add_argument("--out", default="target/analysis")
    ap.add_argument("--include-tests", action="store_true")
    ap.add_argument("--cut", help="comma separated module names (depth 1, or agent::x)")
    args = ap.parse_args()

    scip_path = Path(args.scip)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    idx = load_index(scip_path)

    # crate-relative src prefix, as the index stores paths relative to the crate root
    src_prefix = "src/"

    # pass 1: where is each local symbol defined
    defs: dict[str, str] = {}
    for doc in idx.documents:
        for occ in doc.occurrences:
            if occ.symbol_roles & ROLE_DEFINITION and not occ.symbol.startswith("local "):
                defs.setdefault(occ.symbol, doc.relative_path)

    local_pkg = None
    for sym in defs:
        sp = split_symbol(sym)
        if sp:
            local_pkg = sp[0]
            break

    files = collections.Counter()  # (src_file, dst_file) -> n
    ext = collections.defaultdict(collections.Counter)  # module -> pkg -> n
    hubs = collections.Counter()  # (sym, def_module) -> n of cross-module refs
    hub_users = collections.defaultdict(set)
    loc = collections.Counter()  # module -> lines
    skipped_tests = 0

    for doc in idx.documents:
        rel = doc.relative_path
        if not rel.startswith(src_prefix):
            continue
        if not args.include_tests and is_test_path(rel):
            skipped_tests += 1
            continue
        tr = [] if args.include_tests else test_ranges(doc)
        for occ in doc.occurrences:
            sym = occ.symbol
            if not sym or sym.startswith("local ") or occ.symbol_roles & ROLE_DEFINITION:
                continue
            if tr:
                ln = occ_line(occ)
                if any(a <= ln <= b for a, b in tr):
                    continue
            sp = split_symbol(sym)
            if not sp:
                continue
            pkg, _ = sp
            if pkg == local_pkg:
                dst = defs.get(sym)
                # lib.rs only re-exports; counting it makes every module look
                # reachable from every other one.
                if rel == "src/lib.rs" or dst == "src/lib.rs":
                    continue
                if dst and dst != rel and not (not args.include_tests and is_test_path(dst)):
                    files[(rel, dst)] += 1
                    if not sym.endswith("/"):  # module path segments are not API
                        hubs[sym] += 1
                        hub_users[sym].add(module_of(rel, src_prefix, 1))
            else:
                ext[module_of(rel, src_prefix, 1)][pkg] += 1

    # sizes
    for doc in idx.documents:
        rel = doc.relative_path
        if rel.startswith(src_prefix) and (args.include_tests or not is_test_path(rel)):
            p = Path(args.src).parent / rel
            try:
                loc[module_of(rel, src_prefix, 1)] += sum(1 for _ in p.open(errors="ignore"))
            except OSError:
                pass

    def project(depth_fn):
        g = nx.DiGraph()
        for (a, b), n in files.items():
            ma, mb = depth_fn(a), depth_fn(b)
            if ma == mb:
                continue
            if g.has_edge(ma, mb):
                g[ma][mb]["w"] += n
            else:
                g.add_edge(ma, mb, w=n)
        return g

    def deep_agent(rel):
        return module_of(rel, src_prefix, 2 if rel.startswith("src/agent/") else 1)

    g1 = project(lambda r: module_of(r, src_prefix, 1))
    g2 = project(deep_agent)
    gf = nx.DiGraph()
    for (a, b), n in files.items():
        gf.add_edge(a, b, w=n)

    def sccs(g):
        return sorted((sorted(c) for c in nx.strongly_connected_components(g) if len(c) > 1), key=len, reverse=True)

    def dot(g, path, label):
        with path.open("w") as f:
            f.write(f'digraph "{label}" {{\n  rankdir=LR; node [shape=box,fontsize=10];\n')
            comp = {n: i for i, c in enumerate(sccs(g)) for n in c}
            for n in g.nodes:
                color = "lightcoral" if n in comp else "white"
                f.write(f'  "{n}" [style=filled,fillcolor={color}];\n')
            for a, b, d in g.edges(data=True):
                pen = min(8.0, 0.5 + d["w"] ** 0.5 / 4)
                f.write(f'  "{a}" -> "{b}" [label="{d["w"]}",penwidth={pen:.1f}];\n')
            f.write("}\n")

    dot(g1, out / "graph-modules.dot", "modules")
    dot(g2, out / "graph-agent.dot", "modules (agent expanded)")

    with (out / "graph-files.csv").open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["from", "to", "refs"])
        for (a, b), n in files.most_common():
            w.writerow([a, b, n])
    with (out / "hubs.csv").open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["symbol", "defined_in", "cross_file_refs", "referencing_modules"])
        for sym, n in hubs.most_common(300):
            d = split_symbol(sym)[1]
            w.writerow([d, defs[sym], n, ";".join(sorted(hub_users[sym]))])
    with (out / "external.csv").open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["module", "package", "refs"])
        for m, c in sorted(ext.items()):
            for pkg, n in c.most_common():
                w.writerow([m, pkg, n])

    def edges(g):
        return [{"from": a, "to": b, "refs": d["w"]} for a, b, d in sorted(g.edges(data=True), key=lambda e: -e[2]["w"])]

    def two_cycles(g):
        out_ = []
        for a, b in g.edges:
            if a < b and g.has_edge(b, a):
                out_.append({"a": a, "b": b, "a_to_b": g[a][b]["w"], "b_to_a": g[b][a]["w"]})
        return sorted(out_, key=lambda x: -min(x["a_to_b"], x["b_to_a"]))

    def feedback_edges(g):
        """Eades-Lin-Smyth ordering; the edges that point backwards are a small
        set whose removal makes the graph acyclic (a heuristic, not minimal)."""
        h = g.copy()
        left, right = [], []
        while h.number_of_nodes():
            moved = True
            while moved:
                moved = False
                for n in list(h.nodes):
                    if h.out_degree(n) == 0:
                        right.append(n); h.remove_node(n); moved = True
                    elif h.in_degree(n) == 0:
                        left.append(n); h.remove_node(n); moved = True
            if h.number_of_nodes():
                n = max(h.nodes, key=lambda x: sum(d["w"] for *_, d in h.out_edges(x, data=True))
                        - sum(d["w"] for *_, d in h.in_edges(x, data=True)))
                left.append(n); h.remove_node(n)
        order = left + right[::-1]
        pos = {n: i for i, n in enumerate(order)}
        back = [{"from": a, "to": b, "refs": d["w"]} for a, b, d in g.edges(data=True) if pos[a] > pos[b]]
        return order, sorted(back, key=lambda e: -e["refs"])

    order1, back1 = feedback_edges(g1)
    order2, back2 = feedback_edges(g2)

    stats = {}
    for n in g1.nodes:
        stats[n] = {
            "loc": loc.get(n, 0),
            "fan_out": g1.out_degree(n),
            "fan_in": g1.in_degree(n),
            "refs_out": sum(d["w"] for _, _, d in g1.out_edges(n, data=True)),
            "refs_in": sum(d["w"] for _, _, d in g1.in_edges(n, data=True)),
        }
    result = {
        "local_package": local_pkg,
        "files_indexed": len(idx.documents),
        "test_files_skipped": skipped_tests,
        "modules": stats,
        "module_edges": edges(g1),
        "module_cycles_scc": sccs(g1),
        "module_mutual_pairs": two_cycles(g1),
        "agent_expanded_cycles_scc": sccs(g2),
        "agent_expanded_mutual_pairs": two_cycles(g2)[:60],
        "file_cycles_scc_sizes": [len(c) for c in sccs(gf)],
        "layering_order_top_to_bottom": order1,
        "back_edges": back1,
        "back_edges_refs": sum(e["refs"] for e in back1),
        "agent_expanded_layering": order2,
        "agent_expanded_back_edges": back2,
        "agent_expanded_back_edges_refs": sum(e["refs"] for e in back2),
        "external": {m: dict(c.most_common(15)) for m, c in ext.items()},
    }
    (out / "graph-modules.json").write_text(json.dumps(result, indent=1))

    print(f"local package: {local_pkg}; files in index: {len(idx.documents)}; test files skipped: {skipped_tests}")
    print(f"module graph: {g1.number_of_nodes()} nodes, {g1.number_of_edges()} edges; "
          f"SCCs: {[len(c) for c in sccs(g1)]}; file graph SCC sizes: {[len(c) for c in sccs(gf)][:5]}")

    print(f"layering (top = depends on the rest): {' > '.join(order1)}")
    print(f"back edges to remove for a DAG: {len(back1)} edges, {sum(e['refs'] for e in back1)} of "
          f"{sum(d['w'] for *_, d in g1.edges(data=True))} refs")
    for e in back1[:25]:
        print(f"  {e['refs']:5}  {e['from']} -> {e['to']}")

    if args.cut:
        cut = set(args.cut.split(","))
        member = lambda r: deep_agent(r) in cut or module_of(r, src_prefix, 1) in cut
        rows = collections.Counter()
        for (a, b), n in files.items():
            if member(a) != member(b):
                rows[("OUT" if member(a) else "IN", a, b)] += n
        print(f"\ncut {sorted(cut)}: {len(rows)} crossing file edges, {sum(rows.values())} refs")
        for (dir_, a, b), n in rows.most_common(80):
            print(f"  {dir_:3} {n:5}  {a} -> {b}")


if __name__ == "__main__":
    main()
