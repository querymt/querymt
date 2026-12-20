#!/usr/bin/env python3
"""Decide what CI runs for a change (design D1 to D9 of openspec/changes/restructure-agent-ci).

Subcommands:

  plan              changed files on stdin (one path per line), event in --event;
                    prints the outputs of the `changes` job of ci.yml and a table
  agent-plan        the resolved package list, test arguments, features, Codecov
                    specs and the standalone matrix of test-agent.yml
  knowledge-key     the cache key of the repository-knowledge executable
  check             the consistency check of design D9 (needs PyYAML)
  gate              the result of the `CI` job, from the JSON of `needs`

The selection comes from the workspace's dependency graph (`cargo metadata`);
scripts/ci-areas.json holds only what the graph cannot know.  Standard library
only, except `check`, which reads YAML.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import posixpath
import re
import subprocess
import sys
from pathlib import Path

try:  # Python 3.11+
    import tomllib
except ModuleNotFoundError:  # pragma: no cover - the runner has 3.12
    import tomli as tomllib  # type: ignore[no-redef]

ROOT = Path(__file__).resolve().parent.parent
AREAS_FILE = "scripts/ci-areas.json"

# ----------------------------------------------------------------------------
# Paths and globs
# ----------------------------------------------------------------------------


def glob_to_regex(pattern: str) -> "re.Pattern[str]":
    """`*` stops at `/`, `**` does not, `**/` also matches no directory, a
    trailing `/**` matches everything below (and not the directory itself)."""
    out = []
    i = 0
    n = len(pattern)
    while i < n:
        c = pattern[i]
        if c == "*":
            if pattern.startswith("**/", i):
                out.append("(?:.*/)?")
                i += 3
                continue
            if pattern.startswith("**", i):
                out.append(".*")
                i += 2
                continue
            out.append("[^/]*")
        elif c == "?":
            out.append("[^/]")
        elif c == "{":
            j = pattern.find("}", i)
            if j == -1:
                out.append(re.escape(c))
            else:
                alts = pattern[i + 1 : j].split(",")
                out.append("(?:" + "|".join(re.escape(a) for a in alts) + ")")
                i = j
        else:
            out.append(re.escape(c))
        i += 1
    return re.compile("^" + "".join(out) + "$")


def glob_match(pattern: str, path: str) -> bool:
    return glob_to_regex(pattern).match(path) is not None


def any_glob(patterns, path: str) -> bool:
    return any(glob_match(p, path) for p in patterns)


# ----------------------------------------------------------------------------
# The workspace graph
# ----------------------------------------------------------------------------


class Graph:
    """Workspace packages, their directories and their path-dependency edges."""

    def __init__(self, packages: dict):
        # name -> {"dir": "crates/x", "normal": set, "build": set, "dev": set}
        self.packages = packages
        self._by_dir = sorted(
            ((p["dir"], name) for name, p in packages.items()),
            key=lambda t: -len(t[0]),
        )
        self.reverse = {name: {"normal": set(), "build": set(), "dev": set()} for name in packages}
        for name, p in packages.items():
            for kind in ("normal", "build", "dev"):
                for dep in p[kind]:
                    if dep in self.reverse:
                        self.reverse[dep][kind].add(name)

    @classmethod
    def from_metadata(cls, metadata: dict, root: Path = ROOT) -> "Graph":
        names = {p["name"] for p in metadata["packages"]}
        packages = {}
        root_s = str(root.resolve())
        for p in metadata["packages"]:
            manifest_dir = posixpath.dirname(p["manifest_path"])
            rel = posixpath.relpath(manifest_dir, root_s)
            entry = {"dir": rel, "normal": set(), "build": set(), "dev": set()}
            for d in p["dependencies"]:
                if d["name"] not in names or d["name"] == p["name"]:
                    continue
                kind = d.get("kind") or "normal"
                if kind in entry:
                    entry[kind].add(d["name"])
            packages[p["name"]] = entry
        return cls(packages)

    @classmethod
    def load(cls, root: Path = ROOT) -> "Graph":
        env = dict(os.environ, RUSTUP_TOOLCHAIN=os.environ.get("RUSTUP_TOOLCHAIN", "stable"))
        out = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--offline", "--format-version", "1"],
            cwd=root,
            env=env,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        return cls.from_metadata(json.loads(out), root)

    def package_of(self, path: str):
        """The package whose directory is the longest prefix of `path`."""
        for d, name in self._by_dir:
            if path == d or path.startswith(d + "/"):
                return name
        return None

    def dir_of(self, name: str) -> str:
        return self.packages[name]["dir"]

    def closure(self, roots, kinds=("normal", "build")) -> set:
        """`roots` and everything they depend on through `kinds`."""
        seen = set(roots)
        stack = list(roots)
        while stack:
            cur = stack.pop()
            for kind in kinds:
                for dep in self.packages[cur][kind]:
                    if dep not in seen:
                        seen.add(dep)
                        stack.append(dep)
        return seen

    def reverse_closure(self, roots, kinds=("normal", "build")) -> set:
        seen = set(roots)
        stack = list(roots)
        while stack:
            cur = stack.pop()
            for kind in kinds:
                for up in self.reverse[cur][kind]:
                    if up not in seen:
                        seen.add(up)
                        stack.append(up)
        return seen

    def affected(self, changed) -> set:
        """Design D2: N(C) is C and every package that reaches C through normal
        or build edges; the affected set adds every package with a dev edge to a
        member of N(C).  Dev edges are not followed further."""
        n = self.reverse_closure(changed)
        out = set(n)
        for name in n:
            out |= self.reverse[name]["dev"]
        return out

    def depends_on(self, reader: str, target: str) -> bool:
        """`reader` reaches `target` through normal or build edges, or its own
        dev edges (a change in `target` selects `reader` anyway)."""
        roots = {reader} | self.packages[reader]["dev"]
        return target in self.closure(roots)


# ----------------------------------------------------------------------------
# Reads outside a package's directory (design D2)
# ----------------------------------------------------------------------------

_SKIP_DIRS = {"target", ".git", "node_modules"}
_MACRO_RE = re.compile(r"\b(include_str|include_bytes|include)!\s*\(")
_PATH_ATTR_RE = re.compile(r'#!?\[\s*path\s*=\s*"([^"]+)"\s*\]')
_MANIFEST_RE = re.compile(r'(?:env!|var_os|var)\(\s*"CARGO_MANIFEST_DIR"\s*\)')
_LIT_RE = re.compile(r'"((?:[^"\\]|\\.)*)"')
_STEP_RE = re.compile(r'\s*\)?\s*(?:\.join\(\s*|,\s*)"((?:[^"\\]|\\.)*)"')


_FORMAT_BEFORE_RE = re.compile(r'"((?:[^"\\]|\\.)*\{\}(?:[^"\\]|\\.)*)"\s*,\s*$')


def _line_of(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def _in_comment(text: str, pos: int) -> bool:
    start = text.rfind("\n", 0, pos) + 1
    return "//" in text[start:pos]


def _macro_args(text: str, open_paren: int) -> str:
    """The text between the parenthesis at `open_paren` and its match."""
    depth = 0
    i = open_paren
    in_str = False
    while i < len(text):
        c = text[i]
        if in_str:
            if c == "\\":
                i += 1
            elif c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                return text[open_paren + 1 : i]
        i += 1
    return text[open_paren + 1 :]


def _manifest_chain(text: str, end: int):
    """String literals that follow `env!("CARGO_MANIFEST_DIR")` as joins or
    `concat!` arguments, in order."""
    lits = []
    pos = end
    while True:
        m = _STEP_RE.match(text, pos)
        if not m:
            return lits
        lits.append(m.group(1))
        pos = m.end()


def scan_file_reads(rel_file: str, text: str, pkg_dir: str):
    """Yield (line, kind, target) for each read in `text` that leaves
    `pkg_dir`.  `target` is a repository-relative, normalised path."""
    file_dir = posixpath.dirname(rel_file)
    found = []

    def add(pos, kind, target):
        target = posixpath.normpath(target)
        if target == pkg_dir or target.startswith(pkg_dir + "/"):
            return
        found.append((_line_of(text, pos), kind, target))

    for m in _MACRO_RE.finditer(text):
        if _in_comment(text, m.start()):
            continue
        args = _macro_args(text, m.end() - 1)
        if "OUT_DIR" in args:
            continue
        if "CARGO_MANIFEST_DIR" in args:
            continue  # handled with the manifest joins below
        lit = _LIT_RE.search(args)
        if lit:
            add(m.start(), m.group(1), posixpath.join(file_dir, lit.group(1)))

    for m in _PATH_ATTR_RE.finditer(text):
        if _in_comment(text, m.start()):
            continue
        add(m.start(), "#[path]", posixpath.join(file_dir, m.group(1)))

    for m in _MANIFEST_RE.finditer(text):
        if _in_comment(text, m.start()):
            continue
        lits = _manifest_chain(text, m.end())
        if not lits:
            # format!("{}/../x/{name}.json", env!("CARGO_MANIFEST_DIR"))
            before = _FORMAT_BEFORE_RE.search(text[max(0, m.start() - 300) : m.start()])
            if before:
                template = before.group(1)
                head, _, rest = template.partition("{}")
                rest = rest.split("{", 1)[0]
                if "/" in rest and "{" in template.partition("{}")[2]:
                    rest = rest[: rest.rfind("/") + 1]
                add(m.start(), "CARGO_MANIFEST_DIR", posixpath.join(pkg_dir, (head + rest).lstrip("/")))
            continue
        target = pkg_dir
        for lit in lits:
            target = posixpath.join(target, lit.lstrip("/")) if lit else target
        add(m.start(), "CARGO_MANIFEST_DIR", target)
    found.sort()
    return found


def scan_reads(graph: Graph, root: Path = ROOT):
    """Every read of a file outside the reading package's directory, in the
    sources, tests, examples and build scripts under `crates/`.

    Returns a list of dicts: reader (package), file, line, kind, target, and
    target_package (the package that owns the target, or None)."""
    out = []
    for name, pkg in sorted(graph.packages.items()):
        base = root / pkg["dir"]
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames[:] = sorted(d for d in dirnames if d not in _SKIP_DIRS)
            for fn in sorted(filenames):
                if not fn.endswith(".rs"):
                    continue
                full = Path(dirpath) / fn
                rel = full.relative_to(root).as_posix()
                if graph.package_of(rel) != name:
                    continue  # a nested package owns it
                try:
                    text = full.read_text(encoding="utf-8")
                except UnicodeDecodeError:
                    continue
                for line, kind, target in scan_file_reads(rel, text, pkg["dir"]):
                    if target in (".", "") or target == "target" or target.startswith("target/"):
                        continue
                    out.append(
                        {
                            "reader": name,
                            "file": rel,
                            "line": line,
                            "kind": kind,
                            "target": target,
                            "target_package": graph.package_of(target),
                        }
                    )
    return out


# ----------------------------------------------------------------------------
# The data file
# ----------------------------------------------------------------------------


def load_areas(root: Path = ROOT) -> dict:
    return json.loads((root / AREAS_FILE).read_text(encoding="utf-8"))


def area_packages(cfg: dict, area: str) -> list:
    pk = cfg["areas"][area]["packages"]
    return list(pk)  # a dict (agent) iterates its keys, a list its items


def all_area_packages(cfg: dict) -> set:
    return {p for a in cfg["areas"] for p in area_packages(cfg, a)}


def relevant_readers(graph: Graph, cfg: dict) -> set:
    """Packages whose reads matter: those in an area, their dependencies
    (normal and build) and their dev-dependencies with theirs."""
    in_areas = all_area_packages(cfg)
    roots = set(in_areas)
    for p in in_areas:
        if p in graph.packages:
            roots |= graph.packages[p]["dev"]
    return graph.closure(roots)


def read_needs_entry(graph: Graph, cfg: dict, read: dict) -> bool:
    """Design D2: the reader is relevant and the target is not inside a
    package the reader already depends on."""
    reader = read["reader"]
    if reader not in relevant_readers(graph, cfg):
        return False
    target = read["target_package"]
    if target is not None and (target == reader or graph.depends_on(reader, target)):
        return False
    return True


def read_glob(root: Path, target: str) -> str:
    return target + "/**" if (root / target).is_dir() else target


def derived_reads(graph: Graph, cfg: dict, root: Path = ROOT) -> dict:
    """The `reads` table the scan requires: glob -> sorted reader packages."""
    out: dict = {}
    for read in scan_reads(graph, root):
        if read_needs_entry(graph, cfg, read):
            out.setdefault(read_glob(root, read["target"]), set()).add(read["reader"])
    return {k: sorted(v) for k, v in sorted(out.items())}


def read_covered(cfg: dict, root: Path, read: dict) -> bool:
    target = read["target"]
    is_dir = (root / target).is_dir()
    for glob, readers in cfg["reads"].items():
        if read["reader"] in readers and (
            glob_match(glob, target) or (is_dir and glob_match(glob, target + "/x"))
        ):
            return True
    return False


def uncovered_reads(graph: Graph, cfg: dict, root: Path = ROOT) -> list:
    """The reads that need an entry in `reads` and have none (design D9)."""
    return [
        r
        for r in scan_reads(graph, root)
        if read_needs_entry(graph, cfg, r) and not read_covered(cfg, root, r)
    ]


# ----------------------------------------------------------------------------
# Aliases of .cargo/config.toml: the features of a package
# ----------------------------------------------------------------------------


def read_aliases(root: Path = ROOT) -> dict:
    data = tomllib.loads((root / ".cargo/config.toml").read_text(encoding="utf-8"))
    return data.get("alias", {})


def alias_args(value) -> list:
    return value.split() if isinstance(value, str) else list(value)


def alias_for(aliases: dict, package: str, prefix: str):
    """The `<prefix>-*` alias whose `-p` names `package`, as (name, args)."""
    for name, value in sorted(aliases.items()):
        if not name.startswith(prefix + "-"):
            continue
        args = alias_args(value)
        for i, a in enumerate(args[:-1]):
            if a in ("-p", "--package") and args[i + 1] == package:
                return name, args
    return None


def alias_features(args: list) -> list:
    out = []
    for i, a in enumerate(args[:-1]):
        if a in ("--features", "-F"):
            out += [f for f in args[i + 1].split(",") if f]
    return out


def package_features(aliases: dict, package: str) -> list:
    found = alias_for(aliases, package, "t")
    return alias_features(found[1]) if found else []


def codecov_flag(package: str) -> str:
    """`querymt-agent-core` -> `agent-core`, `querymt-agent` -> `agent`,
    `querymt-recipes` -> `recipes`."""
    return package[len("querymt-") :] if package.startswith("querymt-") else package


# ----------------------------------------------------------------------------
# agent-plan
# ----------------------------------------------------------------------------


def agent_plan(cfg: dict, packages=None, root: Path = ROOT) -> dict:
    """Resolve the agent packages and what test-agent.yml runs for them.

    `packages` is a list of package names, or None/empty for all of them."""
    pk = cfg["areas"]["agent"]["packages"]
    unknown = [p for p in (packages or []) if p not in pk]
    if unknown:
        raise SystemExit(f"agent-plan: not agent packages: {', '.join(unknown)}")
    resolved = [p for p in pk if not packages or p in packages]
    aliases = read_aliases(root)
    features = []
    for p in resolved:
        features += [f"{p}/{f}" for f in package_features(aliases, p)]
    groups: dict = {}
    for p in resolved:
        g = pk[p]["group"]
        groups.setdefault(g, []).extend(pk[p]["checks"])
    standalone = [
        {"name": g, "checks": "|".join(groups[g])} for g in ("lower", "upper") if g in groups
    ]
    standalone += [
        {"name": g, "checks": "|".join(c)} for g, c in groups.items() if g not in ("lower", "upper")
    ]
    return {
        "packages": resolved,
        "test_args": " ".join(f"-p {p}" for p in resolved),
        "features": ",".join(features),
        "feature_flag": f"--features {','.join(features)}" if features else "",
        "standalone": standalone,
    }


def agent_codecov_specs(graph: Graph, resolved: list) -> list:
    return [f"{p}={graph.dir_of(p)}/" for p in resolved]


# ----------------------------------------------------------------------------
# plan
# ----------------------------------------------------------------------------

EVENTS = ("pull_request", "push", "workflow_dispatch")
# Areas decided by a rule of their own rather than by packages and paths.
SPECIAL_AREAS = ("knowledge", "extended")


def knowledge_inputs(root: Path = ROOT) -> dict:
    """The globs of `.qmt/knowledge.toml` and the dependency paths that the
    evidence files name."""
    cfg_path = root / ".qmt/knowledge.toml"
    include, exclude = [], []
    if cfg_path.is_file():
        data = tomllib.loads(cfg_path.read_text(encoding="utf-8"))
        for table in ("documents", "code"):
            include += data.get(table, {}).get("include", [])
            exclude += data.get(table, {}).get("exclude", [])
    deps = set()
    evidence = root / ".qmt/knowledge/evidence"
    if evidence.is_dir():
        for f in sorted(evidence.rglob("*.json")):
            try:
                doc = json.loads(f.read_text(encoding="utf-8"))
            except ValueError:
                continue
            entries = doc.get("entries", {})
            values = entries.values() if isinstance(entries, dict) else entries
            for entry in values:
                deps.update((entry.get("dependencies") or {}).keys())
    return {"include": include, "exclude": exclude, "dependencies": deps}


def knowledge_reason(cfg: dict, kin: dict, changed) -> "str | None":
    tool = cfg["areas"]["knowledge"]["paths"]
    for f in changed:
        if any_glob(kin["include"], f) and not any_glob(kin["exclude"], f):
            return f"corpus file: {f}"
        if f in kin["dependencies"]:
            return f"evidence dependency: {f}"
        if any_glob(tool, f):
            return f"knowledge tool or data: {f}"
    return None


def plan(
    changed,
    event: str,
    graph: Graph,
    cfg: dict,
    root: Path = ROOT,
    kin: "dict | None" = None,
) -> dict:
    """The selection.  `changed` is a list of repository-relative paths, or None
    when the base is unknown (everything is selected).

    Returns {"areas": {name: {"selected": bool, "reason": str}},
             "agent_packages": [...], "providers": [...], "events": event}."""
    if event not in EVENTS:
        raise SystemExit(f"plan: unknown event {event!r}")
    everything = event == "workflow_dispatch" or changed is None
    changed = list(changed or [])
    shared_file = next((f for f in changed if any_glob(cfg["shared"], f)), None)
    all_pkgs = set(graph.packages)

    changed_pkgs = set()
    for f in changed:
        owner = graph.package_of(f)
        if owner:
            changed_pkgs.add(owner)
        for glob, readers in cfg["reads"].items():
            if glob_match(glob, f):
                changed_pkgs |= {r for r in readers if r in all_pkgs}
    if everything or shared_file:
        affected = set(all_pkgs)
    else:
        affected = graph.affected(changed_pkgs)

    why_all = "manual run or unknown base" if everything else f"shared input: {shared_file}"
    areas: dict = {}
    selected_packages: dict = {}
    for name, area in cfg["areas"].items():
        if name in SPECIAL_AREAS:
            continue
        pkgs = area_packages(cfg, name)
        paths = list(area["paths"]) + list(area.get("dashboard_embed_paths", []))
        path_hit = next((f for f in changed if any_glob(paths, f)), None)
        takes_shared = area.get("shared", True)
        if everything or (shared_file and takes_shared):
            areas[name] = {"selected": True, "reason": why_all}
            selected_packages[name] = list(pkgs)
        elif path_hit:
            areas[name] = {"selected": True, "reason": f"path: {path_hit}"}
            selected_packages[name] = list(pkgs)
        else:
            hit = [p for p in pkgs if p in affected]
            if hit:
                shown = ", ".join(hit[:4]) + (f" and {len(hit) - 4} more" if len(hit) > 4 else "")
                areas[name] = {"selected": True, "reason": f"affected: {shown}"}
                selected_packages[name] = hit
            else:
                areas[name] = {"selected": False, "reason": "no affected package and no path"}
                selected_packages[name] = []

    if event == "push" and areas["agent"]["selected"]:
        selected_packages["agent"] = list(area_packages(cfg, "agent"))
        areas["agent"]["reason"] += "; all packages on a push"

    # knowledge
    if everything or event == "push":
        areas["knowledge"] = {"selected": True, "reason": "always on push and manual runs"}
    else:
        reason = knowledge_reason(cfg, kin if kin is not None else knowledge_inputs(root), changed)
        areas["knowledge"] = {
            "selected": reason is not None,
            "reason": reason or "no corpus input changed",
        }

    # extended
    ext = cfg["areas"]["extended"]
    if event == "pull_request":
        areas["extended"] = {"selected": False, "reason": "not run on pull requests"}
    elif everything:
        areas["extended"] = {"selected": True, "reason": "manual run"}
    else:
        hit = [p for p in ext["packages"] if p in affected]
        path_hit = next((f for f in changed if any_glob(ext["paths"], f)), None)
        if shared_file:
            areas["extended"] = {"selected": True, "reason": why_all}
        elif hit or path_hit:
            areas["extended"] = {
                "selected": True,
                "reason": f"path: {path_hit}" if path_hit else f"affected: {', '.join(hit)}",
            }
        else:
            areas["extended"] = {"selected": False, "reason": "no affected package and no path"}

    areas["lint"] = {"selected": True, "reason": "every run"}
    return {
        "event": event,
        "areas": areas,
        "agent_packages": selected_packages["agent"],
        "providers": selected_packages["providers"],
    }


def plan_outputs(result: dict) -> dict:
    out = {}
    for name, a in result["areas"].items():
        out[name.replace("-", "_")] = "true" if a["selected"] else "false"
    out["agent_packages"] = json.dumps(result["agent_packages"])
    out["providers_selected"] = json.dumps(result["providers"])
    return out


def plan_table(result: dict) -> str:
    lines = [
        f"### CI plan ({result['event']})",
        "",
        "| Area | Runs | Why |",
        "|---|---|---|",
    ]
    for name, a in sorted(result["areas"].items()):
        lines.append(f"| {name} | {'yes' if a['selected'] else 'no'} | {a['reason']} |")
    if result["agent_packages"]:
        lines += ["", "Agent packages: " + ", ".join(result["agent_packages"])]
    return "\n".join(lines) + "\n"


# ----------------------------------------------------------------------------
# gate
# ----------------------------------------------------------------------------

_GATE_OK = {"success", "skipped"}


def gate(needs: dict):
    """Design D1: `failure`, `cancelled` or an unknown result fail the gate;
    `success` and `skipped` pass (a skipped `changes` job is Renovate's)."""
    failed = []
    for job, info in sorted(needs.items()):
        result = info.get("result") if isinstance(info, dict) else info
        if result not in _GATE_OK:
            failed.append((job, result))
    return failed


# ----------------------------------------------------------------------------
# knowledge-key (design D4)
# ----------------------------------------------------------------------------

KNOWLEDGE_KEY_VERSION = "v1"
KNOWLEDGE_KEY_FILES = [
    "Cargo.toml",
    "Cargo.lock",
    ".cargo/config.toml",
    "rust-toolchain.toml",
    ".github/workflows/knowledge.yml",
]


def knowledge_packages(graph: Graph) -> set:
    """`querymt-agent` and what its example is built from: normal and build
    dependencies, and the package's own dev-dependencies."""
    root = "querymt-agent"
    return graph.closure({root} | graph.packages[root]["dev"])


def knowledge_key_paths(graph: Graph, cfg: dict) -> list:
    """Repository paths (directories or files) whose content the executable
    depends on."""
    pkgs = knowledge_packages(graph)
    paths = {graph.dir_of(p) for p in pkgs}
    for glob, readers in cfg["reads"].items():
        if any(r in pkgs for r in readers):
            paths.add(glob[:-3] if glob.endswith("/**") else glob)
    paths.update(KNOWLEDGE_KEY_FILES)
    return sorted(paths)


def knowledge_key(graph: Graph, cfg: dict, root: Path = ROOT, image: str = "local", arch: str = "local") -> str:
    """`knowledge-bin-v1-<image>-<arch>-<hash>`: the hash is over `git ls-tree -r
    HEAD` (mode, blob id, path; no file is read) of the paths above, without the
    notes (`<package>/knowledge/`), which the tool reads at run time."""
    pkgs = knowledge_packages(graph)
    notes = tuple(graph.dir_of(p) + "/knowledge/" for p in pkgs)
    out = subprocess.run(
        ["git", "ls-tree", "-r", "HEAD", "--", *knowledge_key_paths(graph, cfg)],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    lines = [l for l in out.split("\n") if l and not l.split("\t", 1)[-1].startswith(notes)]
    digest = hashlib.sha256("\n".join(lines).encode("utf-8")).hexdigest()[:16]
    return f"knowledge-bin-{KNOWLEDGE_KEY_VERSION}-{image}-{arch}-{digest}"


def cmd_knowledge_key(args) -> int:
    root = Path(args.root).resolve()
    graph = Graph.load(root)
    cfg = load_areas(root)
    image = os.environ.get("ImageOS", "local")
    arch = os.environ.get("RUNNER_ARCH", "local")
    print(knowledge_key(graph, cfg, root, image, arch))
    return 0


# ----------------------------------------------------------------------------
# check (design D9)
# ----------------------------------------------------------------------------


def check_agent_area(graph: Graph, cfg: dict) -> list:
    problems = []
    area = set(area_packages(cfg, "agent"))
    for name in sorted(graph.packages):
        if (name == "querymt-agent" or name.startswith("querymt-agent-")) and name != "querymt-agent-py":
            if name not in area:
                problems.append(f"agent package {name} is not in the agent area of {AREAS_FILE}")
    for name in sorted(all_area_packages(cfg)):
        if name not in graph.packages:
            problems.append(f"{AREAS_FILE} names {name}, which is not a workspace package")
    return problems


def check_aliases(cfg: dict, aliases: dict) -> list:
    problems = []
    for p in area_packages(cfg, "agent"):
        t, cl = alias_for(aliases, p, "t"), alias_for(aliases, p, "cl")
        if not t:
            problems.append(f"{p} has no `t-` alias in .cargo/config.toml whose -p names it")
        if not cl:
            problems.append(f"{p} has no `cl-` alias in .cargo/config.toml whose -p names it")
        if t and cl and alias_features(t[1]) != alias_features(cl[1]):
            problems.append(
                f"{p}: aliases {t[0]} and {cl[0]} disagree on features "
                f"({alias_features(t[1])} against {alias_features(cl[1])})"
            )
    return problems


def check_codecov(graph: Graph, cfg: dict, codecov: dict) -> list:
    problems = []
    flags = {
        f["name"]: f.get("paths", [])
        for f in (codecov.get("flag_management") or {}).get("individual_flags", [])
    }
    for p in area_packages(cfg, "agent"):
        flag = codecov_flag(p)
        if flag not in flags:
            problems.append(f"{p} has no flag `{flag}` in codecov.yml")
            continue
        want = [graph.dir_of(p) + "/"]
        if flags[flag] != want:
            problems.append(f"codecov.yml flag `{flag}` has paths {flags[flag]}, expected {want}")
    return problems


def check_paths(cfg: dict, files: list) -> list:
    """`reads`, `shared` and every area path must match at least one file."""
    problems = []

    def has_match(pattern):
        rx = glob_to_regex(pattern)
        return any(rx.match(f) for f in files)

    for pattern in cfg["shared"]:
        if not has_match(pattern):
            problems.append(f"shared path {pattern} matches no file")
    for pattern in cfg["reads"]:
        if not has_match(pattern):
            problems.append(f"reads path {pattern} matches no file")
    for name, area in cfg["areas"].items():
        for key in ("paths", "dashboard_embed_paths"):
            for pattern in area.get(key, []):
                if not has_match(pattern):
                    problems.append(f"area {name}: path {pattern} matches no file")
    return problems


def check_timeouts(workflows: dict) -> list:
    """`workflows` maps a file name to its parsed YAML.  A job needs
    `timeout-minutes` unless it calls a reusable workflow (`uses`)."""
    problems = []
    for fname, doc in sorted(workflows.items()):
        for job, body in sorted((doc.get("jobs") or {}).items()):
            if not isinstance(body, dict) or "uses" in body:
                continue
            if "timeout-minutes" not in body:
                problems.append(f"{fname}: job `{job}` has no timeout-minutes")
    return problems


def tracked_files(root: Path = ROOT) -> list:
    try:
        out = subprocess.run(
            ["git", "ls-files", "--cached", "--others", "--exclude-standard"],
            cwd=root,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        return [f for f in out.split("\n") if f]
    except (OSError, subprocess.CalledProcessError):
        found = []
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in _SKIP_DIRS]
            found += [(Path(dirpath) / f).relative_to(root).as_posix() for f in filenames]
        return found


def run_checks(root: Path = ROOT) -> list:
    import yaml  # only `check` needs it

    graph = Graph.load(root)
    cfg = load_areas(root)
    problems = []
    problems += check_agent_area(graph, cfg)
    problems += check_aliases(cfg, read_aliases(root))
    codecov = yaml.safe_load((root / "codecov.yml").read_text(encoding="utf-8")) or {}
    problems += check_codecov(graph, cfg, codecov)
    problems += check_paths(cfg, tracked_files(root))
    problems += [f"{m['file']}:{m['line']} reads {m['target']}, which has no entry for {m['reader']} in `reads`"
                 for m in uncovered_reads(graph, cfg, root)]
    workflows = {}
    for f in sorted((root / ".github/workflows").glob("*.yml")):
        workflows[f.name] = yaml.safe_load(f.read_text(encoding="utf-8")) or {}
    problems += check_timeouts(workflows)
    return problems


def cmd_check(args) -> int:
    problems = run_checks(Path(args.root).resolve())
    for p in problems:
        print(f"error: {p}")
    if problems:
        print(f"{len(problems)} problem(s)", file=sys.stderr)
        return 1
    print("consistency check passed")
    return 0


# ----------------------------------------------------------------------------
# Command line
# ----------------------------------------------------------------------------


def emit_outputs(outputs: dict) -> None:
    """`key=value` lines to $GITHUB_OUTPUT, or to stdout when it is unset."""
    target = os.environ.get("GITHUB_OUTPUT")
    lines = "".join(f"{k}={v}\n" for k, v in outputs.items())
    if target:
        with open(target, "a", encoding="utf-8") as fh:
            fh.write(lines)
    else:
        sys.stdout.write(lines)


def emit_summary(text: str) -> None:
    """To the step summary, and always to the log."""
    target = os.environ.get("GITHUB_STEP_SUMMARY")
    if target:
        with open(target, "a", encoding="utf-8") as fh:
            fh.write(text)
    sys.stdout.write(text)


def cmd_plan(args) -> int:
    root = Path(args.root).resolve()
    graph = Graph.load(root)
    cfg = load_areas(root)
    changed = None if args.unknown_base else [l.strip() for l in sys.stdin if l.strip()]
    result = plan(changed, args.event, graph, cfg, root)
    emit_outputs(plan_outputs(result))
    emit_summary(plan_table(result))
    return 0


def cmd_agent_plan(args) -> int:
    root = Path(args.root).resolve()
    graph = Graph.load(root)
    cfg = load_areas(root)
    requested = json.loads(args.packages) if args.packages else None
    res = agent_plan(cfg, requested, root)
    specs = agent_codecov_specs(graph, res["packages"])
    uploads = [
        {"file": f"coverage/codecov-{p}.json", "flag": codecov_flag(p)} for p in res["packages"]
    ]
    emit_outputs(
        {
            "packages": json.dumps(res["packages"]),
            "test_args": res["test_args"],
            "features": res["feature_flag"],
            "codecov_specs": " ".join(specs),
            "codecov_uploads": json.dumps(uploads),
            "standalone": json.dumps(res["standalone"]),
        }
    )
    emit_summary(
        f"### Agent packages ({len(res['packages'])})\n\n"
        + "\n".join(f"- `{p}`" for p in res["packages"])
        + "\n"
    )
    return 0


def cmd_gate(args) -> int:
    needs = json.loads(args.needs if args.needs else sys.stdin.read())
    failed = gate(needs)
    for job, result in sorted(needs.items()):
        r = result.get("result") if isinstance(result, dict) else result
        print(f"{job}: {r}")
    if failed:
        names = ", ".join(f"{j} ({r})" for j, r in failed)
        print(f"CI failed: {names}", file=sys.stderr)
        return 1
    print("CI passed")
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--root", default=str(ROOT))
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("plan")
    p.add_argument("--event", required=True, choices=EVENTS)
    p.add_argument("--unknown-base", action="store_true", help="select everything")
    p.set_defaults(func=cmd_plan)

    p = sub.add_parser("agent-plan")
    p.add_argument("--packages", default="", help="JSON array of agent packages; empty means all")
    p.set_defaults(func=cmd_agent_plan)

    p = sub.add_parser("knowledge-key")
    p.set_defaults(func=cmd_knowledge_key)

    p = sub.add_parser("check")
    p.set_defaults(func=cmd_check)

    p = sub.add_parser("gate")
    p.add_argument("--needs", default="", help="JSON of `needs` (default: stdin)")
    p.set_defaults(func=cmd_gate)

    args = ap.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
