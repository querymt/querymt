#!/usr/bin/env python3
"""Tests for scripts/ci-changes.py (design D9 of openspec/changes/restructure-agent-ci).

Run: python3 -m unittest scripts/test_ci_changes.py   (Python 3.11+: tomllib)
"""

from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent

_spec = importlib.util.spec_from_file_location("ci_changes", HERE / "ci-changes.py")
cc = importlib.util.module_from_spec(_spec)
sys.modules["ci_changes"] = cc
_spec.loader.exec_module(cc)


def pkg(dir_, normal=(), build=(), dev=()):
    return {"dir": dir_, "normal": set(normal), "build": set(build), "dev": set(dev)}


def fixed_graph():
    """a <- b (normal) <- c (build); d dev-depends on a; f depends on d; e
    dev-depends on d; g is alone."""
    return cc.Graph(
        {
            "a": pkg("crates/a"),
            "b": pkg("crates/b", normal=["a"]),
            "c": pkg("crates/c", build=["b"]),
            "d": pkg("crates/d", dev=["a"]),
            "e": pkg("crates/e", dev=["d"]),
            "f": pkg("crates/f", normal=["d"]),
            "g": pkg("crates/g"),
        }
    )


class GlobTests(unittest.TestCase):
    def test_star_stops_at_slash(self):
        self.assertTrue(cc.glob_match("crates/*/knowledge/*.md", "crates/x/knowledge/a.md"))
        self.assertFalse(cc.glob_match("crates/*/knowledge/*.md", "crates/x/y/knowledge/a.md"))
        self.assertFalse(cc.glob_match("crates/*/knowledge/*.md", "crates/x/knowledge/sub/a.md"))

    def test_double_star_crosses_slash(self):
        self.assertTrue(cc.glob_match("crates/agent/**", "crates/agent/src/a/b.rs"))
        self.assertFalse(cc.glob_match("crates/agent/**", "crates/agent-core/src/a.rs"))
        self.assertTrue(cc.glob_match("**/x.rs", "x.rs"))
        self.assertTrue(cc.glob_match("**/x.rs", "a/b/x.rs"))

    def test_literal_and_braces(self):
        self.assertTrue(cc.glob_match("Cargo.lock", "Cargo.lock"))
        self.assertFalse(cc.glob_match("Cargo.lock", "xCargo.lock"))
        self.assertTrue(cc.glob_match("scripts/agent-kernel-*.{json,txt}", "scripts/agent-kernel-a.json"))
        self.assertFalse(cc.glob_match("scripts/agent-kernel-*.{json,txt}", "scripts/agent-kernel-a.md"))
        self.assertFalse(cc.glob_match("a.b", "axb"))

    def test_directory_itself_is_not_matched_by_trailing_double_star(self):
        self.assertFalse(cc.glob_match("recipes/**", "recipes"))


class AffectedTests(unittest.TestCase):
    def setUp(self):
        self.g = fixed_graph()

    def test_package_of_takes_the_longest_prefix(self):
        g = cc.Graph({"outer": pkg("crates/o"), "inner": pkg("crates/o/inner")})
        self.assertEqual(g.package_of("crates/o/inner/src/x.rs"), "inner")
        self.assertEqual(g.package_of("crates/o/src/x.rs"), "outer")
        self.assertIsNone(g.package_of("crates/other/x.rs"))
        self.assertIsNone(g.package_of("docs/x.md"))

    def test_normal_and_build_edges_are_followed(self):
        self.assertEqual(self.g.affected({"b"}) & {"a", "b", "c"}, {"b", "c"})

    def test_a_dev_dependent_of_a_member_is_added(self):
        # a changes: b and c reach it; d has a dev edge to a.
        self.assertEqual(self.g.affected({"a"}), {"a", "b", "c", "d"})

    def test_dev_edges_are_not_followed_further(self):
        got = self.g.affected({"a"})
        self.assertNotIn("f", got)  # f depends on d normally, d only on a through dev
        self.assertNotIn("e", got)

    def test_a_changed_dev_dependent_selects_its_normal_dependents(self):
        self.assertEqual(self.g.affected({"d"}), {"d", "f", "e"})

    def test_unrelated_package_is_not_selected(self):
        self.assertNotIn("g", self.g.affected({"a"}))
        self.assertEqual(self.g.affected({"g"}), {"g"})

    def test_depends_on_counts_normal_build_and_own_dev_edges(self):
        self.assertTrue(self.g.depends_on("c", "a"))
        self.assertTrue(self.g.depends_on("d", "a"))
        self.assertFalse(self.g.depends_on("f", "a"))
        self.assertFalse(self.g.depends_on("a", "b"))


def mini_cfg():
    agent = {
        "a": {"group": "lower", "checks": ["-p a"]},
        "b": {"group": "upper", "checks": ["-p b"]},
        "c": {"group": "upper", "checks": ["-p c"]},
    }
    return {
        "shared": ["Cargo.lock", ".cargo/**"],
        "reads": {"docs/agent/**": ["b"], "recipes/**": ["a"]},
        "areas": {
            "agent": {"packages": agent, "paths": ["scripts/split.py"]},
            "providers": {"packages": ["f", "g"], "paths": []},
            "gpui": {"packages": ["e"], "paths": [".github/workflows/test-gpui.yml"],
                     "dashboard_embed_paths": ["crates/a/embed.rs"]},
            "native-abi": {"packages": [], "shared": False, "paths": ["crates/a/abi/**"]},
            "nix": {"packages": [], "paths": ["flake.nix"]},
            "knowledge": {"packages": [], "paths": [".qmt/**", "crates/a/tool/**"]},
        },
    }


KIN = {
    "include": ["notes/*.md", "crates/g/src/*.rs"],
    "exclude": ["crates/g/src/big.rs"],
    "dependencies": {"crates/f/src/only_evidence.rs"},
}


def run_plan(changed, event="pull_request"):
    return cc.plan(changed, event, fixed_graph(), mini_cfg(), ROOT, kin=KIN)


def selected(result):
    return {k for k, v in result["areas"].items() if v["selected"]}


class EventsTests(unittest.TestCase):
    def test_pull_request_selects_the_affected_packages_only(self):
        r = run_plan(["crates/b/src/lib.rs"])
        self.assertEqual(r["agent_packages"], ["b", "c"])
        self.assertEqual(selected(r), {"agent", "lint"})

    def test_there_is_no_extended_area(self):
        # The extended set is not part of ci.yml (extended-trigger.yml, design D5).
        for event in cc.EVENTS:
            self.assertNotIn("extended", run_plan(["crates/c/src/lib.rs"], event)["areas"])

    def test_push_selects_like_a_pull_request(self):
        # A push does not widen the agent area; coverage of the rest is carried forward.
        for files in (["crates/c/src/lib.rs"], ["crates/b/src/lib.rs"], ["crates/g/README.md"]):
            pr = run_plan(files, "pull_request")
            push = run_plan(files, "push")
            self.assertEqual(push["agent_packages"], pr["agent_packages"], files)
            self.assertEqual(selected(push) - {"knowledge"}, selected(pr) - {"knowledge"}, files)
        self.assertEqual(run_plan(["crates/c/src/lib.rs"], "push")["agent_packages"], ["c"])

    def test_a_knowledge_note_is_not_code(self):
        # `crates/b/knowledge/` is the note of package b: no package is changed by it.
        r = run_plan(["crates/b/knowledge/x.md"])
        self.assertEqual(r["agent_packages"], [])
        self.assertNotIn("agent", selected(r))
        # A source file next to it still counts.
        r = run_plan(["crates/b/knowledge/x.md", "crates/b/src/lib.rs"])
        self.assertEqual(r["agent_packages"], ["b", "c"])

    def test_workflow_dispatch_selects_everything(self):
        r = run_plan([], "workflow_dispatch")
        self.assertEqual(
            selected(r),
            {"agent", "providers", "gpui", "native-abi", "nix", "knowledge", "lint"},
        )
        self.assertEqual(r["agent_packages"], ["a", "b", "c"])
        self.assertEqual(r["providers"], ["f", "g"])

    def test_unknown_base_selects_everything(self):
        r = cc.plan(None, "pull_request", fixed_graph(), mini_cfg(), ROOT, kin=KIN)
        self.assertTrue(r["areas"]["agent"]["selected"])
        self.assertTrue(r["areas"]["knowledge"]["selected"])

    def test_a_shared_path_selects_everything_but_areas_that_opt_out(self):
        r = run_plan(["Cargo.lock"])
        self.assertEqual(r["agent_packages"], ["a", "b", "c"])
        self.assertTrue(r["areas"]["nix"]["selected"])
        self.assertTrue(r["areas"]["gpui"]["selected"])
        self.assertFalse(r["areas"]["native-abi"]["selected"])

    def test_an_area_path_selects_its_whole_area(self):
        r = run_plan(["scripts/split.py"])
        self.assertEqual(r["agent_packages"], ["a", "b", "c"])
        r = run_plan(["crates/a/embed.rs"])  # a dashboard path of gpui
        self.assertTrue(r["areas"]["gpui"]["selected"])
        r = run_plan(["crates/a/abi/x.rs"])
        self.assertTrue(r["areas"]["native-abi"]["selected"])

    def test_a_read_counts_as_a_change_of_its_readers(self):
        r = run_plan(["docs/agent/x.md"])
        self.assertEqual(r["agent_packages"], ["b", "c"])
        r = run_plan(["recipes/catalog.json"])
        self.assertEqual(r["agent_packages"], ["a", "b", "c"])

    def test_providers_come_out_as_a_list(self):
        r = run_plan(["crates/f/src/x.rs"])
        self.assertEqual(r["providers"], ["f"])

    def test_every_event_reports_lint(self):
        for event in cc.EVENTS:
            self.assertTrue(run_plan([], event)["areas"]["lint"]["selected"])

    def test_unknown_event_is_rejected(self):
        with self.assertRaises(SystemExit):
            run_plan([], "schedule")

    def test_outputs_are_strings(self):
        out = cc.plan_outputs(run_plan(["crates/b/src/lib.rs"]))
        self.assertEqual(out["agent"], "true")
        self.assertEqual(out["native_abi"], "false")
        self.assertEqual(json.loads(out["agent_packages"]), ["b", "c"])

    def test_table_names_every_area_with_a_reason(self):
        table = cc.plan_table(run_plan(["crates/b/src/lib.rs"]))
        for area in mini_cfg()["areas"]:
            self.assertIn(f"| {area} |", table)


class ReadsCompletenessTests(unittest.TestCase):
    def fixture(self, tmp: Path, text: str):
        (tmp / "crates/a/src").mkdir(parents=True)
        (tmp / "docs").mkdir()
        (tmp / "docs/x.md").write_text("x")
        (tmp / "crates/a/src/lib.rs").write_text(text)
        graph = cc.Graph({"a": pkg("crates/a")})
        cfg = {"reads": {}, "areas": {"agent": {"packages": {"a": {"group": "lower", "checks": []}}, "paths": []}}}
        return graph, cfg

    def test_an_unlisted_include_str_fails(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            graph, cfg = self.fixture(tmp, 'const X: &str = include_str!("../../../docs/x.md");\n')
            missing = cc.uncovered_reads(graph, cfg, tmp)
            self.assertEqual([m["target"] for m in missing], ["docs/x.md"])
            cfg["reads"] = {"docs/**": ["a"]}
            self.assertEqual(cc.uncovered_reads(graph, cfg, tmp), [])

    def test_a_listing_for_another_reader_does_not_cover(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            graph, cfg = self.fixture(tmp, 'const X: &str = include_str!("../../../docs/x.md");\n')
            cfg["reads"] = {"docs/**": ["b"]}
            self.assertEqual(len(cc.uncovered_reads(graph, cfg, tmp)), 1)

    def test_manifest_dir_joins_and_format_strings_are_found(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            text = (
                'fn a() { let _ = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs"); }\n'
                'fn b() { let _ = format!("{}/../../docs/{name}.md", env!("CARGO_MANIFEST_DIR")); }\n'
                'const C: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/x.md"));\n'
                '#[path = "../../../docs/m.rs"]\nmod m;\n'
            )
            graph, cfg = self.fixture(tmp, text)
            found = cc.scan_reads(graph, tmp)
            self.assertEqual(sorted({f["target"] for f in found}), ["docs", "docs/m.rs", "docs/x.md"])

    def test_reads_inside_the_package_and_comments_are_ignored(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            text = (
                'const A: &str = include_str!("lib.rs");\n'
                'fn b() { let _ = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/x"); }\n'
                '// include_str!("../../../docs/x.md")\n'
            )
            graph, cfg = self.fixture(tmp, text)
            self.assertEqual(cc.scan_reads(graph, tmp), [])

    def test_a_target_in_a_dependency_needs_no_entry(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            (tmp / "crates/a/src").mkdir(parents=True)
            (tmp / "crates/b/src").mkdir(parents=True)
            (tmp / "crates/a/src/x.txt").write_text("x")
            (tmp / "crates/b/src/lib.rs").write_text('const X: &str = include_str!("../../a/src/x.txt");\n')
            graph = cc.Graph({"a": pkg("crates/a"), "b": pkg("crates/b", normal=["a"])})
            cfg = {"reads": {}, "areas": {"agent": {"packages": ["b"], "paths": []}}}
            self.assertEqual(cc.uncovered_reads(graph, cfg, tmp), [])
            graph = cc.Graph({"a": pkg("crates/a"), "b": pkg("crates/b")})
            self.assertEqual(len(cc.uncovered_reads(graph, cfg, tmp)), 1)

    def test_a_reader_in_no_area_needs_no_entry(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            graph, cfg = self.fixture(tmp, 'const X: &str = include_str!("../../../docs/x.md");\n')
            cfg["areas"] = {"agent": {"packages": [], "paths": []}}
            self.assertEqual(cc.uncovered_reads(graph, cfg, tmp), [])


class AgentPlanTests(unittest.TestCase):
    def test_a_selection_is_resolved_in_order_with_groups(self):
        res = cc.agent_plan(mini_cfg(), ["c", "a"], ROOT)
        self.assertEqual(res["packages"], ["a", "c"])
        self.assertEqual(res["test_args"], "-p a -p c")
        self.assertEqual(
            res["standalone"],
            [{"name": "lower", "checks": "-p a"}, {"name": "upper", "checks": "-p c"}],
        )

    def test_unknown_package_is_an_error(self):
        with self.assertRaises(SystemExit):
            cc.agent_plan(mini_cfg(), ["nope"], ROOT)

    def test_codecov_flag(self):
        self.assertEqual(cc.codecov_flag("querymt-agent"), "agent")
        self.assertEqual(cc.codecov_flag("querymt-agent-core"), "agent-core")
        self.assertEqual(cc.codecov_flag("querymt-recipes"), "recipes")


class GateTests(unittest.TestCase):
    def test_success_and_skipped_pass(self):
        self.assertEqual(cc.gate({"a": {"result": "success"}, "b": {"result": "skipped"}}), [])

    def test_failure_and_cancelled_fail(self):
        self.assertEqual(cc.gate({"a": {"result": "failure"}}), [("a", "failure")])
        self.assertEqual(cc.gate({"a": {"result": "cancelled"}}), [("a", "cancelled")])

    def test_a_skipped_changes_job_passes(self):
        # Renovate's commits skip `changes`, and with it every area.
        needs = {"changes": {"result": "skipped"}, "agent": {"result": "skipped"}}
        self.assertEqual(cc.gate(needs), [])

    def test_a_failed_changes_job_fails(self):
        needs = {"changes": {"result": "failure"}, "agent": {"result": "skipped"}}
        self.assertEqual(cc.gate(needs), [("changes", "failure")])

    def test_an_unknown_result_fails(self):
        self.assertEqual(cc.gate({"a": {"result": "weird"}}), [("a", "weird")])

    def test_cli_exit_codes(self):
        self.assertEqual(cc.main(["gate", "--needs", json.dumps({"a": {"result": "success"}})]), 0)
        self.assertEqual(cc.main(["gate", "--needs", json.dumps({"a": {"result": "failure"}})]), 1)


class CheckTests(unittest.TestCase):
    def cfg(self, agent=("querymt-agent", "querymt-agent-core")):
        return {
            "shared": ["Cargo.toml"],
            "reads": {"docs/**": ["querymt-agent"]},
            "areas": {"agent": {"packages": {p: {"group": "lower", "checks": []} for p in agent}, "paths": ["scripts/x.py"]}},
        }

    def graph(self):
        return cc.Graph(
            {
                "querymt-agent": pkg("crates/agent"),
                "querymt-agent-core": pkg("crates/agent-core"),
                "querymt-agent-extra": pkg("crates/agent-extra"),
                "querymt-agent-py": pkg("crates/py"),
            }
        )

    def test_a_package_missing_from_the_agent_area_is_reported(self):
        problems = cc.check_agent_area(self.graph(), self.cfg())
        self.assertEqual(len(problems), 1)
        self.assertIn("querymt-agent-extra", problems[0])  # the Python binding is excepted

    def test_an_area_package_outside_the_workspace_is_reported(self):
        problems = cc.check_agent_area(self.graph(), self.cfg(("querymt-agent", "querymt-agent-core", "querymt-agent-extra", "ghost")))
        self.assertEqual(len(problems), 1)
        self.assertIn("ghost", problems[0])

    def test_aliases_must_exist_and_agree(self):
        cfg = self.cfg(("querymt-agent-core",))
        ok = {"t-core": "nextest run -p querymt-agent-core --lib", "cl-core": "clippy -p querymt-agent-core"}
        self.assertEqual(cc.check_aliases(cfg, ok), [])
        self.assertEqual(len(cc.check_aliases(cfg, {"t-core": ok["t-core"]})), 1)
        self.assertEqual(len(cc.check_aliases(cfg, {})), 2)
        bad = {"t-core": "nextest run -p querymt-agent-core --features a", "cl-core": "clippy -p querymt-agent-core"}
        self.assertIn("disagree", cc.check_aliases(cfg, bad)[0])

    def test_codecov_flags_must_exist_with_the_package_directory(self):
        cfg = self.cfg(("querymt-agent", "querymt-agent-core"))
        flags = {"flag_management": {"individual_flags": [
            {"name": "agent", "paths": ["crates/agent/"]},
            {"name": "agent-core", "paths": ["crates/agent-core/"]},
        ]}}
        self.assertEqual(cc.check_codecov(self.graph(), cfg, flags), [])
        del flags["flag_management"]["individual_flags"][1]
        self.assertIn("agent-core", cc.check_codecov(self.graph(), cfg, flags)[0])
        flags["flag_management"]["individual_flags"].append({"name": "agent-core", "paths": ["crates/other/"]})
        self.assertIn("expected", cc.check_codecov(self.graph(), cfg, flags)[0])

    def test_paths_that_match_no_file_are_reported(self):
        files = ["Cargo.toml", "docs/a.md", "scripts/x.py"]
        self.assertEqual(cc.check_paths(self.cfg(), files), [])
        problems = cc.check_paths(self.cfg(), ["Cargo.toml", "scripts/x.py"])
        self.assertEqual(len(problems), 1)
        self.assertIn("docs/**", problems[0])
        self.assertEqual(len(cc.check_paths(self.cfg(), [])), 3)

    def test_a_job_needs_a_timeout_unless_it_calls_a_workflow(self):
        wf = {
            "a.yml": {"jobs": {"x": {"steps": []}, "y": {"timeout-minutes": 5, "steps": []}, "z": {"uses": "./.github/workflows/b.yml"}}},
            "b.yml": {"jobs": {}},
        }
        problems = cc.check_timeouts(wf)
        self.assertEqual(problems, ["a.yml: job `x` has no timeout-minutes"])


class KnowledgeSelectionTests(unittest.TestCase):
    def fixture(self, tmp: Path):
        (tmp / ".qmt/knowledge/evidence/crates/x/knowledge").mkdir(parents=True)
        (tmp / ".qmt/knowledge.toml").write_text(
            'version = 1\n[documents]\ninclude = ["notes/*.md"]\nexclude = []\n'
            '[code]\ninclude = ["crates/x/src/*.rs"]\nexclude = ["crates/x/src/big.rs"]\n'
        )
        (tmp / ".qmt/knowledge/evidence/crates/x/knowledge/a.md.json").write_text(
            json.dumps(
                {
                    "document": "crates/x/knowledge/a.md",
                    "entries": {
                        'section:["A"]': {
                            "dependencies": {"crates/y/src/only_evidence.rs": "sha256-v1:00"},
                            "text": "sha256-v1:11",
                        }
                    },
                    "version": 1,
                }
            )
        )

    def test_inputs_are_read_from_the_toml_and_the_evidence(self):
        with tempfile.TemporaryDirectory() as t:
            self.fixture(Path(t))
            kin = cc.knowledge_inputs(Path(t))
            self.assertEqual(kin["include"], ["notes/*.md", "crates/x/src/*.rs"])
            self.assertEqual(kin["exclude"], ["crates/x/src/big.rs"])
            self.assertEqual(kin["dependencies"], {"crates/y/src/only_evidence.rs"})

    def test_a_selected_source_file_selects_the_area(self):
        with tempfile.TemporaryDirectory() as t:
            self.fixture(Path(t))
            kin = cc.knowledge_inputs(Path(t))
            r = cc.plan(["crates/x/src/lib.rs"], "pull_request", fixed_graph(), mini_cfg(), Path(t), kin=kin)
            self.assertTrue(r["areas"]["knowledge"]["selected"])
            self.assertIn("corpus file", r["areas"]["knowledge"]["reason"])

    def test_a_file_only_an_evidence_file_names_selects_the_area(self):
        with tempfile.TemporaryDirectory() as t:
            self.fixture(Path(t))
            kin = cc.knowledge_inputs(Path(t))
            r = cc.plan(["crates/y/src/only_evidence.rs"], "pull_request", fixed_graph(), mini_cfg(), Path(t), kin=kin)
            self.assertTrue(r["areas"]["knowledge"]["selected"])
            self.assertIn("evidence dependency", r["areas"]["knowledge"]["reason"])

    def test_a_file_neither_names_does_not(self):
        with tempfile.TemporaryDirectory() as t:
            self.fixture(Path(t))
            kin = cc.knowledge_inputs(Path(t))
            for f in ("crates/x/src/big.rs", "crates/z/src/lib.rs", "docs/a.md"):
                r = cc.plan([f], "pull_request", fixed_graph(), mini_cfg(), Path(t), kin=kin)
                self.assertFalse(r["areas"]["knowledge"]["selected"], f)

    def test_under_qmt_and_the_tool_select_the_area(self):
        with tempfile.TemporaryDirectory() as t:
            self.fixture(Path(t))
            kin = cc.knowledge_inputs(Path(t))
            for f in (".qmt/knowledge.toml", ".qmt/knowledge/evidence/crates/x/a.json", "crates/a/tool/main.rs"):
                r = cc.plan([f], "pull_request", fixed_graph(), mini_cfg(), Path(t), kin=kin)
                self.assertTrue(r["areas"]["knowledge"]["selected"], f)

    def test_push_and_manual_runs_always_select_it(self):
        with tempfile.TemporaryDirectory() as t:
            self.fixture(Path(t))
            kin = cc.knowledge_inputs(Path(t))
            for event in ("push", "workflow_dispatch"):
                r = cc.plan(["docs/a.md"], event, fixed_graph(), mini_cfg(), Path(t), kin=kin)
                self.assertTrue(r["areas"]["knowledge"]["selected"], event)

    def test_a_missing_corpus_means_no_inputs(self):
        with tempfile.TemporaryDirectory() as t:
            kin = cc.knowledge_inputs(Path(t))
            self.assertEqual(kin, {"include": [], "exclude": [], "dependencies": set()})


class KnowledgeKeyTests(unittest.TestCase):
    """A fixture repository: `app` (the tool) depends on `lib`; `other` is outside the set."""

    def setUp(self):
        import subprocess

        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.sh = lambda *a: subprocess.run(a, cwd=self.root, check=True, capture_output=True)
        self.sh("git", "init", "-q")
        self.sh("git", "config", "user.email", "t@example.com")
        self.sh("git", "config", "user.name", "t")
        for f, text in {
            "crates/app/src/main.rs": "fn main() {}",
            "crates/app/knowledge/note.md": "note",
            "crates/lib/src/lib.rs": "pub fn f() {}",
            "crates/other/src/lib.rs": "",
            "docs/read.md": "r",
            "Cargo.toml": "",
            "Cargo.lock": "",
            ".cargo/config.toml": "",
            "rust-toolchain.toml": "",
            ".github/workflows/knowledge.yml": "",
            ".qmt/knowledge/evidence/a.json": "{}",
        }.items():
            path = self.root / f
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.graph = cc.Graph(
            {
                "querymt-agent": pkg("crates/app", normal=["lib"]),
                "lib": pkg("crates/lib"),
                "other": pkg("crates/other"),
            }
        )
        self.cfg = {"reads": {"docs/read.md": ["lib"], "docs/unread/**": ["other"]}, "areas": {}}
        self.commit()

    def tearDown(self):
        self.tmp.cleanup()

    def commit(self):
        self.sh("git", "add", "-A")
        self.sh("git", "commit", "-q", "--allow-empty", "-m", "x")

    def key(self):
        return cc.knowledge_key(self.graph, self.cfg, self.root, "ubuntu24", "X64")

    def changing(self, file, text):
        before = self.key()
        path = self.root / file
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        self.commit()
        return before != self.key()

    def test_the_key_has_the_documented_form_and_is_stable(self):
        k = self.key()
        self.assertRegex(k, r"^knowledge-bin-v1-ubuntu24-X64-[0-9a-f]{16}$")
        self.assertEqual(k, self.key())

    def test_it_changes_with_a_file_of_the_tool_or_a_dependency(self):
        self.assertTrue(self.changing("crates/app/src/main.rs", "fn main() { 1; }"))
        self.assertTrue(self.changing("crates/lib/src/lib.rs", "pub fn g() {}"))
        self.assertTrue(self.changing("crates/lib/src/new.rs", "x"))

    def test_it_changes_with_a_reads_path_of_a_package_in_the_set(self):
        self.assertTrue(self.changing("docs/read.md", "changed"))

    def test_it_changes_with_the_lock_the_cargo_config_the_toolchain_and_the_workflow(self):
        for f in ("Cargo.lock", "Cargo.toml", ".cargo/config.toml", "rust-toolchain.toml", ".github/workflows/knowledge.yml"):
            self.assertTrue(self.changing(f, f + " changed"), f)

    def test_it_does_not_change_with_other_packages_notes_or_evidence(self):
        self.assertFalse(self.changing("crates/other/src/lib.rs", "pub fn o() {}"))
        self.assertFalse(self.changing("crates/app/knowledge/note.md", "a new note"))
        self.assertFalse(self.changing(".qmt/knowledge/evidence/a.json", '{"x": 1}'))
        self.assertFalse(self.changing("docs/unread/x.md", "reads of a package outside the set"))

    def test_the_tool_packages_are_its_dependencies_and_dev_dependencies(self):
        g = cc.Graph(
            {
                "querymt-agent": pkg("crates/a", normal=["n"], build=["b"], dev=["d"]),
                "n": pkg("crates/n", normal=["nn"]),
                "b": pkg("crates/b"),
                "d": pkg("crates/d"),
                "nn": pkg("crates/nn"),
                "up": pkg("crates/up", normal=["querymt-agent"]),
            }
        )
        self.assertEqual(cc.knowledge_packages(g), {"querymt-agent", "n", "b", "d", "nn"})


@unittest.skipUnless((ROOT / "Cargo.lock").exists(), "needs the repository")
class RealGraphTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.graph = cc.Graph.load(ROOT)
        cls.cfg = cc.load_areas(ROOT)
        cls.agent = set(cc.area_packages(cls.cfg, "agent"))

    def plan(self, files, event="pull_request"):
        return cc.plan(files, event, self.graph, self.cfg, ROOT, kin={"include": [], "exclude": [], "dependencies": set()})

    def test_the_agent_area_has_21_packages_and_all_are_in_the_workspace(self):
        self.assertEqual(len(self.agent), 21)
        self.assertLessEqual(self.agent, set(self.graph.packages))

    def test_every_area_package_is_in_the_workspace(self):
        for p in cc.all_area_packages(self.cfg):
            self.assertIn(p, self.graph.packages)

    def test_reads_completeness_on_the_real_tree(self):
        missing = cc.uncovered_reads(self.graph, self.cfg, ROOT)
        self.assertEqual(
            missing,
            [],
            "reads that need an entry in scripts/ci-areas.json: "
            + ", ".join(f"{m['file']}:{m['line']} -> {m['target']}" for m in missing),
        )

    def test_every_reads_entry_names_workspace_packages_and_matches_a_file(self):
        for glob, readers in self.cfg["reads"].items():
            for r in readers:
                self.assertIn(r, self.graph.packages, glob)
            base = glob[:-3] if glob.endswith("/**") else glob
            self.assertTrue((ROOT / base).exists(), f"reads path matches no file: {glob}")

    def test_a_kernel_change_selects_every_feature_package_and_the_root(self):
        r = self.plan(["crates/agent-kernel/src/lib.rs"])
        got = set(r["agent_packages"])
        feature = {
            "querymt-agent-mesh", "querymt-agent-worktree", "querymt-agent-delegation",
            "querymt-agent-skills", "querymt-agent-dotagents", "querymt-agent-hooks",
            "querymt-agent-scheduler", "querymt-agent-providers", "querymt-agent-middleware",
            "querymt-agent-acp",
        }
        self.assertLessEqual(feature | {"querymt-agent-kernel", "querymt-agent"}, got)
        self.assertNotIn("querymt-agent-config", got)
        self.assertNotIn("querymt-agent-core", got)

    def test_a_root_only_change_selects_only_the_root_in_the_agent_area(self):
        r = self.plan(["crates/agent/src/lib.rs"])
        # The kernel's tests read crates/agent/src (design D2), so the kernel and
        # everything above it come with it; the lower packages do not.
        got = set(r["agent_packages"])
        self.assertIn("querymt-agent", got)
        self.assertNotIn("querymt-agent-core", got)
        self.assertNotIn("querymt-agent-services", got)
        r = self.plan(["crates/agent/tests/it/main.rs"])
        self.assertEqual(r["agent_packages"], ["querymt-agent"])

    def test_a_recipes_change_selects_its_dependents(self):
        got = set(self.plan(["crates/recipes/src/lib.rs"])["agent_packages"])
        self.assertLessEqual(
            {"querymt-recipes", "querymt-agent-providers", "querymt-agent-mesh", "querymt-agent"}, got
        )

    def test_the_catalog_selects_recipes(self):
        got = set(self.plan(["recipes/catalog.json"])["agent_packages"])
        self.assertIn("querymt-recipes", got)

    def test_session_core_change_selects_its_dependents_and_gpui(self):
        r = self.plan(["crates/agent-session-core/src/lib.rs"])
        self.assertIn("querymt-agent-session-core", r["agent_packages"])
        self.assertTrue(r["areas"]["gpui"]["selected"])

    def test_provider_common_no_longer_selects_the_kernel_querymt_or_remote(self):
        r = self.plan(["crates/provider-common/src/lib.rs"])
        self.assertNotIn("querymt-agent-kernel", r["agent_packages"])
        self.assertFalse(r["areas"]["querymt"]["selected"])
        self.assertFalse(r["areas"]["remote"]["selected"])

    def test_a_gpui_change_does_not_select_the_agent_area(self):
        r = self.plan(["crates/querymt-gpui/src/ui/agents.rs"])
        self.assertTrue(r["areas"]["gpui"]["selected"])
        self.assertFalse(r["areas"]["agent"]["selected"])

    def test_a_shared_change_selects_every_agent_package(self):
        self.assertEqual(set(self.plan(["Cargo.lock"])["agent_packages"]), self.agent)

    def test_agent_plan_without_a_list_resolves_all_21_with_alias_features(self):
        res = cc.agent_plan(self.cfg, None, ROOT)
        self.assertEqual(len(res["packages"]), 21)
        self.assertEqual(res["test_args"].count("-p "), 21)
        aliases = cc.read_aliases(ROOT)
        expected = []
        for p in res["packages"]:
            expected += [f"{p}/{f}" for f in cc.package_features(aliases, p)]
        self.assertEqual(res["features"].split(","), expected)
        features = set(res["features"].split(","))
        t_agent = cc.alias_features(cc.alias_args(aliases["t-agent"]))
        t_providers = cc.alias_features(cc.alias_args(aliases["t-providers"]))
        self.assertEqual({f for f in features if f.startswith("querymt-agent/")},
                         {f"querymt-agent/{f}" for f in t_agent})
        self.assertEqual({f for f in features if f.startswith("querymt-agent-providers/")},
                         {f"querymt-agent-providers/{f}" for f in t_providers})
        self.assertIn("querymt-agent-protocol-types/test-support", features)

    def test_knowledge_on_the_real_tree(self):
        kin = cc.knowledge_inputs(ROOT)
        # failure.rs is selected by `crates/querymt-gpui/src/session/*.rs` of knowledge.toml.
        r = cc.plan(["crates/querymt-gpui/src/session/failure.rs"], "pull_request", self.graph, self.cfg, ROOT, kin=kin)
        self.assertTrue(r["areas"]["knowledge"]["selected"])
        # ui/agents.rs is in no glob and no evidence file names it: not selected.
        self.assertNotIn("crates/querymt-gpui/src/ui/agents.rs", kin["dependencies"])
        r = cc.plan(["crates/querymt-gpui/src/ui/agents.rs"], "pull_request", self.graph, self.cfg, ROOT, kin=kin)
        self.assertFalse(r["areas"]["knowledge"]["selected"])
        # a corpus change does not select the root package.
        r = cc.plan([".qmt/knowledge.toml"], "pull_request", self.graph, self.cfg, ROOT, kin=kin)
        self.assertTrue(r["areas"]["knowledge"]["selected"])
        self.assertEqual(r["agent_packages"], [])

    def test_knowledge_packages_on_the_real_tree(self):
        pkgs = cc.knowledge_packages(self.graph)
        self.assertEqual(len(pkgs), 27)
        self.assertNotIn("querymt-gpui", pkgs)
        self.assertNotIn("querymt-agent-session-core", pkgs)
        self.assertIn("querymt-recipes", pkgs)
        paths = cc.knowledge_key_paths(self.graph, self.cfg)
        self.assertIn("recipes/catalog.json".rsplit("/", 1)[0], paths)
        self.assertIn("Cargo.lock", paths)

    def test_the_real_key_is_stable(self):
        a = cc.knowledge_key(self.graph, self.cfg, ROOT)
        self.assertEqual(a, cc.knowledge_key(self.graph, self.cfg, ROOT))

    def test_every_agent_package_has_both_aliases(self):
        aliases = cc.read_aliases(ROOT)
        for p in self.agent:
            t, cl = cc.alias_for(aliases, p, "t"), cc.alias_for(aliases, p, "cl")
            self.assertTrue(t and cl, p)
            self.assertEqual(cc.alias_features(t[1]), cc.alias_features(cl[1]), p)


if __name__ == "__main__":
    unittest.main()
