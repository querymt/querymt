"""Worktree isolation through the Python bindings, against a real temp Git repository.

No model is called: creation, listing, status and removal are pure Git/registry
operations. Run with ``pytest crates/py/querymt-agent-py/tests``.
"""

import asyncio
import os
import subprocess
from pathlib import Path

import pytest

import querymt_agent
from querymt_agent import Agent, WorktreeError


def run(coro):
    return asyncio.run(coro)


def git(repo: Path, *args: str) -> None:
    env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "t",
        "GIT_AUTHOR_EMAIL": "t@example.com",
        "GIT_COMMITTER_NAME": "t",
        "GIT_COMMITTER_EMAIL": "t@example.com",
    }
    subprocess.run(["git", *args], cwd=repo, check=True, env=env, capture_output=True)


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    path = tmp_path / "repo"
    path.mkdir()
    git(path, "init", "-q", "-b", "main")
    # Native integration (worktree merge) reads the identity from the repository
    # config, not from this helper's environment, and CI has no global config.
    git(path, "config", "user.name", "t")
    git(path, "config", "user.email", "t@example.com")
    (path / "README.md").write_text("hello\n")
    git(path, "add", "README.md")
    git(path, "commit", "-q", "-m", "initial")
    return path


async def make_agent(repo: Path, tmp_path: Path, **kwargs) -> Agent:
    return await Agent.create(
        provider="openai",
        model="gpt-4o-mini",
        api_key="unused",
        cwd=str(repo),
        db=str(tmp_path / "sessions.db"),
        **kwargs,
    )


def test_module_exports_the_worktree_surface():
    assert {"Agent", "AgentSession", "Worktrees", "WorktreeError"} <= set(
        querymt_agent.__all__
    )
    assert issubclass(WorktreeError, RuntimeError)


def test_worktrees_are_disabled_by_default(repo, tmp_path):
    async def scenario():
        agent = await make_agent(repo, tmp_path)
        assert agent.worktrees is None
        with pytest.raises(WorktreeError) as raised:
            await agent.chat_session(workspace="worktree")
        assert raised.value.code == "workspace_service_unavailable"

    run(scenario())


def test_option_less_sessions_stay_local_when_enabled(repo, tmp_path):
    async def scenario():
        root = tmp_path / "wt"
        agent = await make_agent(repo, tmp_path, worktrees={"storage_root": str(root)})
        assert agent.worktrees is not None

        for session in (
            await agent.chat_session(),
            await agent.chat_session(workspace="local"),
        ):
            assert session.workspace is None
        assert (await agent.worktrees.list())["workspaces"] == []
        assert not any(root.iterdir()), "no checkout is created for local sessions"

    run(scenario())


def test_explicit_worktree_session_and_lifecycle(repo, tmp_path):
    async def scenario():
        root = tmp_path / "wt"
        agent = await make_agent(repo, tmp_path, worktrees={"storage_root": str(root)})

        session = await agent.chat_session(workspace="worktree", name="iso")
        binding = session.workspace
        assert binding is not None
        cwd = Path(binding["sessionCwd"])
        assert cwd != repo and root in cwd.parents
        assert binding["baseline"] == "commit"
        assert (cwd / "README.md").read_text() == "hello\n"
        # The source checkout is untouched.
        assert (repo / "README.md").read_text() == "hello\n"

        listed = await agent.worktrees.list()
        assert [w["owner_session_id"] for w in listed["workspaces"]] == [session.id]

        workspace_id = binding["workspaceId"]
        status = await agent.worktrees.status(workspace_id)
        assert status["workspace_id"] == workspace_id and status["checkout_exists"]

        # An actively owned workspace is never removed; nothing is lost.
        with pytest.raises(WorktreeError) as refused:
            await agent.worktrees.remove(workspace_id)
        assert refused.value.code == "workspace_not_archived"
        assert cwd.exists()

        with pytest.raises(WorktreeError) as unknown:
            await agent.worktrees.status("ws-unknown")
        assert unknown.value.code == "workspace_not_found"

    run(scenario())


def test_include_local_changes_captures_uncommitted_edits(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo, tmp_path, worktrees={"storage_root": str(tmp_path / "wt")}
        )
        (repo / "README.md").write_text("dirty\n")
        clean = await agent.chat_session(workspace="worktree")
        dirty = await agent.chat_session(workspace="worktree", include_local_changes=True)
        assert (Path(clean.workspace["sessionCwd"]) / "README.md").read_text() == "hello\n"
        assert (Path(dirty.workspace["sessionCwd"]) / "README.md").read_text() == "dirty\n"
        assert dirty.workspace["baseline"] == "current_working_tree"

    run(scenario())


def test_configured_default_baseline_fills_only_unmade_choices(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo,
            tmp_path,
            worktrees={
                "storage_root": str(tmp_path / "wt"),
                "baseline": "current_working_tree",
            },
        )
        (repo / "README.md").write_text("dirty\n")
        unpinned = await agent.chat_session(workspace="worktree")
        pinned = await agent.chat_session(workspace="worktree", include_local_changes=False)
        by_ref = await agent.chat_session(workspace="worktree", base_ref="HEAD")
        assert unpinned.workspace["baseline"] == "current_working_tree"
        assert pinned.workspace["baseline"] == "commit"
        assert by_ref.workspace["baseline"] == "commit"

    run(scenario())


def test_worktrees_facade_create_archive_remove(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo, tmp_path, worktrees={"storage_root": str(tmp_path / "wt")}
        )
        created = await agent.worktrees.create(name="child")
        workspace_id = created["workspace_id"]
        assert Path(created["session_cwd"]).is_dir()
        assert created["baseline_mode"] == "commit"

        # Removal of an owned workspace needs it archived first; nothing is lost.
        with pytest.raises(WorktreeError) as refused:
            await agent.worktrees.remove(workspace_id)
        assert refused.value.code == "workspace_not_archived"
        assert Path(created["checkout_path"]).is_dir()

        # Exactly one of workspace_id / session_id is required.
        with pytest.raises(WorktreeError) as ambiguous:
            await agent.worktrees.archive(workspace_id=workspace_id, session_id="s")
        assert ambiguous.value.code == "invalid_options"

        # Archive works from outside the owner session: an idle owner is
        # unloaded, and removal still never force-deletes.
        archived = await agent.worktrees.archive(workspace_id=workspace_id)
        assert archived["lifecycle"] == "archived"
        removed = await agent.worktrees.remove(workspace_id=workspace_id)
        assert removed["checkout_removed"] is True
        assert not Path(created["checkout_path"]).exists()

        # `archive=True` archives an owned workspace and removes it in one call.
        second = await agent.worktrees.create(name="second")
        removed = await agent.worktrees.remove(
            session_id=second["session_id"], archive=True
        )
        assert removed["checkout_removed"] is True

        # A dirty checkout stays archived, with the paths in the refusal.
        third = await agent.worktrees.create(name="third")
        (Path(third["checkout_path"]) / "scratch.txt").write_text("work\n")
        with pytest.raises(WorktreeError) as dirty:
            await agent.worktrees.remove(workspace_id=third["workspace_id"], archive=True)
        assert dirty.value.code == "unpreserved_content"
        assert "scratch.txt" in str(dirty.value)
        status = await agent.worktrees.status(third["workspace_id"])
        assert status["lifecycle"] == "archived"

    run(scenario())


def test_handoff_moves_ownership_to_a_new_session(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo, tmp_path, worktrees={"storage_root": str(tmp_path / "wt")}
        )
        created = await agent.worktrees.create(name="owner")
        checkout = Path(created["checkout_path"])
        (Path(created["session_cwd"]) / "README.md").write_text("owner edits\n")

        handed = await agent.worktrees.handoff(session_id=created["session_id"])
        assert handed["previous_session_id"] == created["session_id"]
        assert handed["session_id"] != created["session_id"]
        assert handed["workspace_id"] == created["workspace_id"]
        assert handed["checkout_path"] == str(checkout)
        assert handed["summary_seeded"] is False
        # Files are untouched and the successor is the single owner.
        assert (Path(handed["session_cwd"]) / "README.md").read_text() == "owner edits\n"
        listed = await agent.worktrees.list()
        assert [w["owner_session_id"] for w in listed["workspaces"]] == [handed["session_id"]]

        # The previous owner is no longer an owner: stable code, nothing created.
        with pytest.raises(WorktreeError) as refused:
            await agent.worktrees.handoff(session_id=created["session_id"])
        assert refused.value.code == "owner_transferred"

        with pytest.raises(WorktreeError) as bad:
            await agent.worktrees.handoff()
        assert bad.value.code == "invalid_options"

    run(scenario())


def head_subject(repo: Path) -> str:
    return subprocess.run(
        ["git", "log", "-1", "--format=%s"],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


def test_merge_lands_the_worktree_as_one_commit_in_the_source(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo, tmp_path, worktrees={"storage_root": str(tmp_path / "wt")}
        )
        created = await agent.worktrees.create(name="feature")
        cwd = Path(created["session_cwd"])
        (cwd / "feature.txt").write_text("new\n")
        (cwd / "README.md").write_text("changed\n")

        merged = await agent.worktrees.merge(workspace_id=created["workspace_id"])
        assert merged["outcome"] == "merged"
        assert merged["published"] is True
        assert merged["commit"]
        assert sorted(p["path"] for p in merged["changed_paths"]) == [
            "README.md",
            "feature.txt",
        ]
        assert (repo / "feature.txt").read_text() == "new\n"
        assert (repo / "README.md").read_text() == "changed\n"
        assert head_subject(repo).startswith("Merge worktree")

        # The same version again is recognised, not committed twice.
        again = await agent.worktrees.merge(
            session_id=created["session_id"], commit=merged["result"]["result_commit"]
        )
        assert again["outcome"] == "already_merged"
        assert again["commit"] == merged["commit"]

        # Follow-up: archive once the source contains the result.
        archived = await agent.worktrees.merge(
            workspace_id=created["workspace_id"],
            commit=merged["result"]["result_commit"],
            archive=True,
        )
        assert archived["follow_up"]["archived"] is True
        status = await agent.worktrees.status(created["workspace_id"])
        assert status["lifecycle"] == "archived"

    run(scenario())


def log_subjects(repo: Path) -> list[str]:
    return subprocess.run(
        ["git", "log", "--format=%s"],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.splitlines()


def test_merge_keep_commits_lands_the_worktree_commits_one_by_one(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo, tmp_path, worktrees={"storage_root": str(tmp_path / "wt")}
        )
        created = await agent.worktrees.create(name="history")
        cwd = Path(created["session_cwd"])
        (cwd / "one.txt").write_text("1\n")
        git(cwd, "add", "one.txt")
        git(cwd, "commit", "-q", "-m", "add one")
        (cwd / "two.txt").write_text("2\n")
        git(cwd, "add", "two.txt")
        git(cwd, "commit", "-q", "-m", "add two")
        (cwd / "loose.txt").write_text("uncommitted\n")

        merged = await agent.worktrees.merge(
            workspace_id=created["workspace_id"], keep_commits=True
        )
        assert merged["outcome"] == "merged"
        subjects = log_subjects(repo)
        assert subjects[1:4] == ["add two", "add one", "initial"]
        assert subjects[0].startswith("Merge worktree")
        for name, content in [("one.txt", "1\n"), ("two.txt", "2\n"), ("loose.txt", "uncommitted\n")]:
            assert (repo / name).read_text() == content

    run(scenario())


def test_gc_removes_integrated_worktrees_and_keeps_unmerged_work(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo, tmp_path, worktrees={"storage_root": str(tmp_path / "wt")}
        )
        untouched = await agent.worktrees.create(name="untouched")
        busy = await agent.worktrees.create(name="busy")
        busy_cwd = Path(busy["session_cwd"])
        (busy_cwd / "work.txt").write_text("unmerged\n")
        git(busy_cwd, "add", "work.txt")
        git(busy_cwd, "commit", "-q", "-m", "unmerged work")

        dry = await agent.worktrees.gc(dry_run=True)
        assert dry["dry_run"] is True
        assert dry["note"]
        actions = {e["workspace_id"]: e for e in dry["entries"]}
        assert actions[untouched["workspace_id"]]["action"] == "removed"
        assert Path(untouched["session_cwd"]).is_dir()

        done = await agent.worktrees.gc()
        assert done["dry_run"] is False
        actions = {e["workspace_id"]: e for e in done["entries"]}
        assert actions[untouched["workspace_id"]]["action"] == "removed"
        assert not Path(untouched["session_cwd"]).exists()
        kept = actions[busy["workspace_id"]]
        assert kept["action"] == "kept" and kept["reason"] == "not_integrated"
        assert busy_cwd.is_dir()

    run(scenario())


def test_merge_refusals_carry_code_and_paths(repo, tmp_path):
    async def scenario():
        agent = await make_agent(
            repo, tmp_path, worktrees={"storage_root": str(tmp_path / "wt")}
        )
        created = await agent.worktrees.create(name="clash")
        (Path(created["session_cwd"]) / "README.md").write_text("from worktree\n")
        # A local edit in the source to a file the worktree changed.
        (repo / "README.md").write_text("local edit\n")

        with pytest.raises(WorktreeError) as refused:
            await agent.worktrees.merge(workspace_id=created["workspace_id"])
        assert refused.value.code == "touches_local_changes"
        assert refused.value.paths == ["README.md"]
        assert (repo / "README.md").read_text() == "local edit\n"

        with pytest.raises(WorktreeError) as both:
            await agent.worktrees.merge(
                workspace_id=created["workspace_id"], archive=True, remove=True
            )
        assert both.value.code == "invalid_options"
        assert both.value.paths == []

        with pytest.raises(WorktreeError) as none:
            await agent.worktrees.merge()
        assert none.value.code == "invalid_options"

    run(scenario())


def test_invalid_arguments_raise_clear_errors(repo, tmp_path):
    async def scenario():
        with pytest.raises(ValueError, match="unknown worktrees option"):
            await make_agent(repo, tmp_path, worktrees={"mode": "always"})
        with pytest.raises(ValueError, match="baseline"):
            await make_agent(repo, tmp_path, worktrees={"baseline": "nope"})
        agent = await make_agent(repo, tmp_path, worktrees=True)
        with pytest.raises(ValueError, match="invalid workspace"):
            await agent.chat_session(workspace="sandbox")
        with pytest.raises(WorktreeError) as bad:
            await agent.chat_session(workspace="local", base_ref="main")
        assert bad.value.code == "invalid_options"

    run(scenario())


@pytest.mark.parametrize(
    "kwargs, needle",
    [
        ({"mode": "plna"}, "mode"),
        ({"ask": ["a.*.b"]}, "selector"),
        ({"approval_timeout_sec": 0}, "positive"),
        ({"approval_timeout_sec": -5}, "positive"),
    ],
)
def test_invalid_approval_arguments_raise_value_error(kwargs, needle):
    with pytest.raises(ValueError, match=needle):
        run(Agent.create("mock", "m", **kwargs))
