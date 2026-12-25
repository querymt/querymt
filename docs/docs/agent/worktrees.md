# Git Worktree Workspaces

QueryMT can run sessions inside **managed Git worktree workspaces**: durable,
isolated checkouts of a repository that live under QueryMT's storage root
instead of your project directory. Multiple sessions — and parallel delegated
sub-agents — can then work on the same project without sharing writable
files.

!!! warning "Isolation is not sandboxing"
    A managed workspace is a separate *checkout*, not a security boundary.
    Tools still execute with your user's permissions and can still touch
    absolute paths outside the workspace. Isolation prevents *accidental*
    file collisions between sessions; it does not confine a misbehaving
    tool.

## Enabling the workspace service

Workspace isolation is opt-in, and **enabling the service never isolates a
session by itself**. The service only makes isolation *available*; a session
is isolated only when it asks for it (see
[Creating an isolated session](#creating-an-isolated-session)). An option-less
`session/new`, `chat_session()` or Python `chat_session()` stays local, creates
no worktree, and is unchanged whether or not the service is enabled.

=== "TOML"

    ```toml
    [agent.workspace]
    enabled = true               # default false: no service, behavior unchanged
    # storage_root = "~/.qmt/worktrees"   # default; relative paths resolve
    #                                       # against the config file
    # baseline = "commit"        # "commit" (default) | "current_working_tree"
    # after_accept = "keep"      # "keep" (default) | "archive" | "remove":
    #                             # what happens to a delegate's worktree once
    #                             # accept_delegation_result integrated it
    # [agent.workspace.gc]
    # after_integration = false  # default false: collect after every integration
    # retain_refs_days = 30      # default 30, 0..=3650: keep refs of removed worktrees this long
    ```

    The `gc` settings are described under
    [Cleaning up worktrees](#cleaning-up-worktrees).

=== "Rust"

    ```rust
    use querymt_agent::api::Agent;
    use querymt_agent::config::WorkspaceSettings;

    let agent = Agent::builder()
        .provider("anthropic", "claude-sonnet-4-5-20250929")
        .cwd("/path/to/repo")
        .workspace(WorkspaceSettings::enabled())
        .build()
        .await?;
    ```

    A prebuilt service can be injected instead with `.workspace_service(arc)`;
    it takes precedence over the settings. Lower
    level embedders can still attach one with
    `AgentConfigBuilder::with_workspace_service`.

=== "Python"

    ```python
    agent = await Agent.single(
        provider="anthropic", model="claude-sonnet-4-5-20250929",
        cwd="/path/to/repo",
        worktrees=True,   # or {"storage_root": "...", "baseline": "commit"}
    )
    ```

    `Agent.from_config(path)` picks the section up from TOML. Unknown keys in
    the dict raise `ValueError`.

Settings are validated **when the agent is built**, not at the first isolated
session: the storage backend must expose a workspace repository, `storage_root`
must be creatable and be on the local filesystem, and a quorum delegate
configured `isolation = "isolated"` requires the service. A quorum builds
exactly **one** service shared by the planner and every delegate.

Managed checkouts live under `<storage-root>/<repo-slug>/<workspace-id>/`,
survive session completion, process restarts, and machine reboots. They
accumulate until you archive and remove them, so programmatic callers creating
sessions in a loop should do so deliberately (see
[Management from code](#management-from-code)).

## Creating an isolated session

Isolation is requested per session through the ACP `_meta.querymt.sessionWorkspace`
extension (additive; upstream protocol types are unchanged):

```json
{
  "cwd": "/home/me/project",
  "_meta": {
    "querymt": {
      "sessionWorkspace": { "execution": "worktree" }
    }
  }
}
```

| Option | Values | Default | Meaning |
|--------|--------|---------|---------|
| `execution` | `local`, `worktree` | `local` | `worktree` allocates a fresh checkout before the session starts |
| `baseline` | `commit`, `current_working_tree` | `commit` | `commit` starts from HEAD (or `baseRef`); `current_working_tree` also captures uncommitted edits and non-ignored untracked files |
| `includeLocalChanges` | boolean | `false` | shorthand for `"baseline": "current_working_tree"` |
| `baseRef` / `base_ref` | Git ref | — | branch the new workspace from an explicit ref |

Semantics that matter:

- **Omitted options keep local behavior.** No managed worktree is created.
- **The actual working directory is disclosed.** The session materializes
  with `cwd` set to the bound checkout — e.g.
  `~/.local/share/qmt/worktrees/<repo-slug>/ws_01ABCdef…` — and that path, not
  the source directory, is what file tools, the shell, indexes, prompts, and
  hooks use. Ignored (gitignored) untracked files are never copied; the
  response discloses that exclusion for current-working-tree baselines.
- **The source checkout is untouched.** HEAD, branch, index, stash, and
  working files of the original directory are never modified by creation.
- **Requested isolation never falls back.** If Git, the repository, durable
  storage, or local filesystem placement is unavailable, creation fails with
  an actionable error instead of silently running shared.

### Default baseline

`baseline` in the settings is a *default for explicitly requested top-level
isolation* that did not choose a baseline itself. It never decides **whether**
to isolate. Precedence, per request:

1. an explicit `baseline` / `includeLocalChanges` value (including an explicit
   `false`) always wins;
2. an explicit `baseRef` means a commit baseline from that ref, so a
   `current_working_tree` default yields to it instead of failing validation;
3. otherwise the configured default applies.

The resolved mode is disclosed in the `session/new` response and in `create`
results (`baseline`, `localChangesExcluded`). Delegates always start from the
parent's working contents and forks keep their own rules; neither is affected.

`current_working_tree` capture details:

- **Tracked membership comes from HEAD plus the real index.** A file
  force-added to the index is captured with its working contents — even when
  ignore rules would exclude it — and later working edits to it are captured
  too. Genuinely untracked ignored files stay excluded and disclosed. The
  parent's staging partition is not imported: a partially staged file uses
  its working content, and the real index stays byte-for-byte unchanged.
- **Capture is repository-wide.** A session started in a subdirectory still
  captures from the resolved checkout root; the relative cwd only applies to
  child execution. Root-level `core.sparseCheckout` therefore cannot be
  bypassed from a subdirectory.
- **Unsupported content is rejected with path diagnostics before any child
  launches.** Active submodules are detected from gitlink entries in HEAD or
  the index (no `.gitmodules` required); sparse checkouts and unborn HEAD or
  unresolved conflicts fail as before.
- **Sparse repositories are rejected in commit mode too.** `gix` 0.90 copies
  the sparse-checkout patterns of the main worktree into every new linked
  worktree, so a sparse main checkout would silently produce sparse children
  whose absent paths look like deletions. Creation fails before anything is
  made when `core.sparseCheckout` is enabled or `info/sparse-checkout` exists,
  and a child that nevertheless turns out sparse is rolled back. Supporting
  sparse checkouts is a possible follow-up.
- **`worktree.useRelativePaths` is refused until the repository already uses
  `extensions.relativeWorktrees`.** Otherwise `gix` would permanently upgrade
  the shared repository format (Git 2.48+ only), even if creation then fails.
- **External filter processes are unsupported and rejected via effective
  attributes.** Attribute resolution follows Git semantics — nested
  `.gitattributes` files, `$GIT_DIR/info/attributes`, global attribute
  files, and `[attr]` macros — and any path resolving to `filter=lfs` (or
  any other external clean/smudge filter) fails capture with a diagnostic
  naming the path. A filter configuration with no matching paths is not a
  blocker: rejection is path-based, never a root-file text scan. Working
  contents are captured as raw bytes; text/eol normalization and external
  filters are not applied.
- **Externally changing sources are retried, then rejected.** The source
  HEAD, index (including newly staged files), and captured tree are
  validated before and after capture; a mismatch retriggers a bounded retry
  and fails explicitly rather than launching from a known-inconsistent
  baseline. This is not a transactional snapshot against arbitrary hostile
  writers — a write landing after the post-validation is undetectable.

## Native Git operations

All built-in workspace operations — baseline capture, branch and ref
administration, linked-worktree creation/inventory/removal, status, and
ancestry checks — are implemented natively in Rust on top of `gix` (0.90).
No Git executable is required, installed, or invoked for these built-in
operations; QueryMT needs a supported toolchain (Rust ≥ 1.88) but nothing
else. Building the `WorkspaceService` takes a `GixRepoOps` value (see the
example above); there is no Git-CLI configuration knob.

Replacement refs (`refs/replace/*`, grafts) are ignored by every handle
(`core.useReplaceRefs=false`): `gix` enables them by default and `isolated()`
cannot switch them off through the environment, and a replacement could make
unpreserved commits look reachable from a kept ref during removal checks.

Repository-opening policy: administration operations (branches, refs,
worktree registration/inventory/removal, ancestry) open the canonical Git
**common directory** resolved from the source at creation time and stored on
every workspace record — never a working directory guessed from a checkout.
Per-checkout operations (status, HEAD, capture, index reads) open the explicit
checkout path. Both use an isolated open that ignores inherited `GIT_DIR`,
`GIT_WORK_TREE`, and `GIT_INDEX_FILE` overrides, so an ambient environment
cannot redirect operations to a different repository, worktree, or index.
Repository-local configuration is still honored.

### Supported repository layouts

Workspace creation, status, capture, result review, recovery, and removal
work for all of these source layouts:

- **Ordinary checkout** — `.git` directory directly below the working tree.
- **Separate Git directory** — the checkout carries a `.git` *file* pointing
  at a Git directory stored elsewhere (the `git init --separate-git-dir`
  layout, with `core.worktree` pointing back). Administration targets the
  external Git directory; the checkout is never assumed to contain one.
- **Existing linked source** — the session starts in a linked worktree of an
  ordinary repository. Its managed checkout becomes a sibling linked worktree
  of the same shared repository.
- **Linked checkout backed by a bare common repository** — the source is a
  linked worktree whose common repository is bare (e.g. `project.git`). The
  bare registration itself has no working tree and is never misread as a
  usable checkout; the linked checkout is the only one listed and managed.

A bare source without a working checkout is rejected explicitly with
`BareRepositoryUnsupported` before any workspace resources are allocated.
Other layout diagnostics: `NotGitRepository` (no repository at or above the
path), `RelativeCwdOutsideCheckout`, and `RelativeCwdAbsent` (a subdirectory
session whose directory the selected baseline lacks).

All paths are canonicalized at resolution time, so path aliases (symlinks)
resolve to identical repository and checkout identities: a durable workspace
has exactly one owner and one administration lock no matter which alias a
caller uses, and project grouping keys on the canonical common directory.
Grouped sessions share the project identity but keep distinct execution
paths and per-checkout indexes — grouping never merges execution state.

This native layer is distinct from the Git activity a session may perform
through its own tools: arbitrary shell commands the model runs, and any
configured external filters or hooks, execute Git however they choose and
are neither intercepted nor restricted by this service. Built-in typed
operations never shell out and never parse Git command output.

## Discovering support

An agent with a workspace service advertises it in `initialize`
(`agentCapabilities._meta.querymt.workspace`), so clients can offer an explicit
Local / Worktree choice at creation. Agents without the service omit it.

```json
{ "supported": true, "defaultBaseline": "commit",
  "executionModes": ["local", "worktree"],
  "baselines": ["commit", "current_working_tree"],
  "sourceSession": true, "handoff": true, "handoffSummary": true,
  "merge": true }
```

`merge: true` tells a client it can offer "Merge into source" for a worktree
session (see [Merging a worktree](#merging-a-worktree)).

A host serving profiles also advertises support when only some profiles enable
worktrees (`[agent.workspace]` or `[quorum.workspace]`), and adds `profiles`:
the ids of those profiles. Offer the worktree choice only for them; elsewhere
isolation fails with `workspace_service_unavailable`.

Worktree administration runs in the runtime hosting the session. A session's
`/worktree` commands, and `querymt/worktree/create` with a
`source_session_id`, use that runtime's service, and the new session is bound
to the source session's profile.

For an isolated `session/new`, the response's
`_meta.querymt.sessionWorkspace` discloses the resolved binding: `sessionCwd`
(the directory the session actually executes in), `workspaceId`, `branch`,
`baseline`, `baselineCommit`, `localChangesExcluded` and
`ignoredUntrackedFilesExcluded`. Local sessions carry no such metadata.

Clients that cannot send creation metadata use the documented flow: submit
`/worktree create` from any session, then load the returned session id; the
loaded session runs in its bound checkout. No live switching is involved.

## Native commands and typed operations

Submit these as ordinary ACP `session/prompt` text, not queued or steering
input. They are intercepted before prompt expansion and never ask the model
to run Git commands:

```text
/worktree create
/worktree create HEAD review
/worktree create --include-local-changes review
/worktree handoff [name] [--summary]
/worktree list
/worktree status <workspace-id>
/worktree result <workspace-id>
/worktree publish [workspace-id]
/worktree merge [workspace-id] [--commit <rev>] [--keep-commits] [--archive|--remove]
/worktree archive [workspace-id]
/worktree remove [workspace-id] [--archive]
/worktree recover <workspace-id>
/worktree gc [--dry-run]
```

`create` returns a **new session ID**, workspace ID, checkout path, branch,
and baseline. Attach to that new session to work there: the conversation
issuing the command does not switch roots. The optional name labels the new
session, not its managed branch. Names and refs are single whitespace-separated
tokens. With `--include-local-changes`, an optional name is accepted but a base
ref is not. Without that flag local edits are excluded. Ignored untracked
files are always excluded. `status`, `result`, and `publish` default to the
current session's workspace when no ID is supplied; local sessions must supply
an ID. Results are also returned in prompt response `_meta["querymt.worktree"]`.

The command's output is also delivered as an `agent_message_chunk` session
update on the issuing session before the prompt response, on stdio and
WebSocket alike, so every client attached to the session sees it. The replies
to `list`, `status`, `result` and `create`, and usage errors, are ephemeral
events, never journaled or replayed. The replies to the mutating commands
`publish`, `merge`, `archive`, `remove`, `recover`, `gc` and `handoff`, successful or refused,
are **durable**: they are recorded as a `worktree_command_completed` event,
sent with the stable `message_id` `worktree-cmd-<id>` and
`_meta.querymt.worktreeCommand = {command, code?, archived?}` (`code` is the
stable error code and is absent on success; `archived: true` marks a refused
removal that followed a successful archive), and replayed on load with the same
identity. When the outcome is already recorded as a durable announcement on the
issuing session's own stream (a handoff, or an archive, `remove --archive` or
`merge --archive|--remove` of its own workspace), that announcement is the reply and no second update is
recorded. If a durable reply cannot be recorded, it is sent as ephemeral output
and the failure is logged. No client bridge route is involved. The legacy
`AcpServer::run_stdio` forwarder does not track per-connection delivery, so
there the update is sent but its ordering against the response is not
guaranteed.

The same service backs additive ACP extension methods:

| Method | Parameters |
|--------|------------|
| `querymt/worktree/create` | `{"cwd":"/path/to/repo", "include_local_changes":true, "name":"review"}` |
| `querymt/worktree/handoff` | `{"session_id":"<owner>"}` or `{"workspace_id":"<id>"}`, optional `"name"`, `"summary":true` |
| `querymt/worktree/list` | `{}` |
| `querymt/worktree/status` | `{"workspace_id":"<id>"}` |
| `querymt/worktree/result` | `{"workspace_id":"<id>"}` |
| `querymt/worktree/publish` | `{"workspace_id":"<id>"}` or `{"session_id":"<id>"}` |
| `querymt/worktree/merge` | `{"workspace_id":"<id>"}` or `{"session_id":"<owner>"}`, optional `"commit":"<rev>"`, `"archive":true` or `"remove":true` (not both: `invalid_options`) |
| `querymt/worktree/archive` | `{"workspace_id":"<id>"}` or `{"session_id":"<owner>"}` |
| `querymt/worktree/remove` | `{"workspace_id":"<id>"}` or `{"session_id":"<owner>"}`, optional `"archive":true` |
| `querymt/worktree/recover` | `{"workspace_id":"<id>"}` or `{"session_id":"<id>"}` (pending isolated forks) |
| `querymt/worktree/gc` | `{"session_id":"<id>"}` (the repository of its working directory), optional `"dry_run":true`; see [Cleaning up worktrees](#cleaning-up-worktrees) |

Commit-based creation also accepts `base_ref` (or `baseRef`). Result responses
carry the immutable baseline/result OIDs and retained result refs, the
baseline-relative changed paths with change kinds, the verification state, and
the **captured HEAD**; live HEAD and dirty status are reported separately. An
empty result list does not imply integration. Session views include workspace
provenance and distinct execution cwd values. Managed sessions group under
their workspace's **source cwd** (the project they were isolated from, which
survives archive and removal); local sessions group under their own cwd. A
durable `session_workspace_bound` event exposes the same binding without
changing existing ACP session updates.

`publish` is the explicit top-level publication entry point. It captures the
workspace's current uncommitted working state as an immutable result through
the same private-index capture used for delegates, so the real index, working
files, and every other checkout remain unchanged. Publication performs no
verification, which is reported as `skipped`. A failed capture reports an
explicit error and keeps the checkout untouched; it never records a partial
result. Inspection (`result`) is read-only and never republishes live state.

### Management from code

Every operation above is implemented once, as typed requests and responses
plus a typed error enum (`querymt_agent::worktree::WorktreeOps`). The ACP
extensions, the native `/worktree` command, the Rust API (`querymt_agent::api`) and the Python
bindings are thin adapters over it, so ownership, lease and removal rules
cannot drift between surfaces. Existing ACP JSON shapes are unchanged.

=== "Rust"

    ```rust
    use querymt_agent::api::SessionOptions;

    // Explicit isolation; default options are a plain local session.
    let session = agent
        .chat_session_with(SessionOptions::worktree().name("refactor"))
        .await?;
    println!("{}", session.workspace().unwrap()["sessionCwd"]);

    // None when the agent has no workspace service.
    let worktrees = agent.worktrees().expect("enabled");
    let listed = worktrees.list().await?;

    // Merge a worktree back into its source checkout.
    use querymt_agent::worktree::{FollowUp, MergeOptions, WorkspaceTarget};
    let merged = worktrees
        .merge(
            WorkspaceTarget::Session(owner),
            MergeOptions { follow_up: Some(FollowUp::Archive), ..Default::default() },
        )
        .await?;
    ```

=== "Python"

    ```python
    session = await agent.chat_session(workspace="worktree", name="refactor",
                                       include_local_changes=True)
    print(session.workspace["sessionCwd"])      # None for a local session

    wt = agent.worktrees                         # None when not enabled
    await wt.list(); await wt.status(wid); await wt.result(wid)
    await wt.publish(workspace_id=wid)
    await wt.merge(workspace_id=wid)              # or merge(session_id=owner, commit=rev, archive=True)
    await wt.archive(workspace_id=wid)            # or archive(session_id=owner)
    await wt.remove(workspace_id=wid)             # or remove(session_id=owner, archive=True)
    report = await wt.gc(dry_run=True)            # collect leftovers; see "Cleaning up worktrees"
    ```

    Failures raise `querymt_agent.WorktreeError` (a `RuntimeError`) carrying a
    `.code` and, for merge refusals that name files, `.paths`.

#### Error codes

Every surface reports the same stable, machine-readable `code` (ACP error
`data.code`, `WorktreeOpError::code()`, Python `WorktreeError.code`). Human
readable messages may be reworded; codes do not change.

| Code | Meaning |
|------|---------|
| `workspace_service_unavailable` | isolation or an operation was requested but no service is configured (never downgraded to shared execution) |
| `invalid_options` | malformed or contradictory request (for example a ref with `current_working_tree`) |
| `isolation_unsupported_layout` | not a supported repository (non-Git, bare, sparse, submodule, ...) |
| `workspace_not_found` | unknown workspace id |
| `workspace_missing` | the bound checkout is gone; there is no fallback to the source |
| `conflicting_cwd` | load/resume with a cwd that contradicts the persisted binding |
| `owner_conflict` | another session already owns the writable workspace |
| `owner_active` | handoff, archive or removal refused: the owner has a running turn, queued input or steering, or shared delegates / another process are using the checkout |
| `storage_root_mismatch` | archive or removal refused: nobody owns the workspace and no loaded profile has the storage root that created its checkout, so nothing can tell whether the checkout is in use; load that profile or restore its `storage_root` |
| `workspace_not_archived` | removal of an owned workspace before it was archived; run `archive` (or `remove --archive`) |
| `unpreserved_content` | removal would discard uncommitted, untracked or ignored files that no published result preserves; the (bounded) path lists are in the message, which names committing, publishing (`/worktree publish`) or deleting them as the way forward, and, when a published result exists but the files changed since, names that result as stale |
| `unpreserved_commits` | removal would discard commits beyond the baseline that no retained ref contains; publish or integrate them |
| `workspace_archived` | the session's workspace is archived: the session is read-only and only inspection and cleanup commands are accepted |
| `owner_transferred` | the session handed its workspace off and is read-only; the current owner is in `ownerSessionId` |
| `not_owner`, `workspace_not_ready`, `owner_not_local` | handoff refused: the target does not own a ready, locally hosted workspace (nothing is created) |
| `merge_conflict`, `touches_local_changes`, `baseline_local_edits`, `commit_rejected` and the other [acceptance refusal codes](#refusal-codes) | merge refused; the offending files are in `paths` (ACP `data.paths`, Python `.paths`) |
| `source_missing` | merge: the source checkout no longer exists or is not a checkout of the same repository |
| `source_active` | merge: the session the worktree was created from is mid-turn |
| `commit_not_on_workspace_branch` | merge `--commit`: the revision is neither a retained result nor a commit on the worktree branch after its baseline |
| `summary_failed` | handoff with `summary` failed before the transfer; ownership is unchanged |
| `summary_blocked` | a `pre_compaction` hook blocked the handoff summary (`trigger = "handoff"`); the message is the hook's reason, nothing is created and ownership is unchanged |
| `summary_cancelled` | the summary was cancelled (`session/cancel` for the owner session) before the transfer; ownership is unchanged and the workspace is released |
| `handoff_incomplete` | ownership moved but the successor is not runnable yet; run `recover` with its `session_id` |
| `removal_refused` | removal refused for a reason without a more specific code (for example externally owned content) |
| `operation_refused` | another lifecycle operation was refused in the current state |
| `repository_error`, `storage_error`, `session_start_failed`, `internal_error` | infrastructure failures |

### Opt-in workflow

1. Configure the durable workspace service and create a session with
   `/worktree create --include-local-changes` if existing edits must be included.
2. Attach to its returned session ID. Its delegates inherit isolation; a local
   parent can explicitly request `"isolation":"isolated"` on the delegate tool.
3. Inspect the retained child ID/path and `/worktree result <id>`. Review only
   baseline-to-result changes using the exact OIDs/refs in the response. A
   top-level workspace publishes its own delta with `/worktree publish`.
4. Integrate that delta after review. Completion, cancellation, disconnection
   and commands never merge it for you; for delegates the parent session accepts
   it explicitly (see [Accepting a delegate result](#accepting-a-delegate-result)).
   A top-level workspace's delta is integrated manually.
5. From the owning session or any other local conversation, run
   `/worktree archive [id]`, then `/worktree remove [id]` (or
   `/worktree remove [id] --archive` for both). Without an id the command
   targets the issuing session's own workspace. See
   [Archiving from any session](#archiving-from-any-session).
    Ignored, externally owned, or unpreserved-result checkouts, and dirty or
    untracked files that no published result preserves, remain protected.
    There is no `--force`; successful removal reports retained refs.

Removal safety does not depend on Git status configuration: untracked and
ignored files are detected even when `status.showUntrackedFiles=no` is set,
and any such content that is not preserved refuses removal with nothing
deleted.

### Removing after publishing

`/worktree publish` captures the full working state (tracked changes,
deletions and non-ignored untracked files) into a retained result ref. A
checkout with uncommitted work can then be removed without committing or
deleting that work first, as long as its working state is **exactly** the tree
of one of the workspace's retained published results. The comparison is by
content (Git tree ids), re-checked under the removal's exclusive lease just
before the removal is claimed, never by timestamps or by the fact that a
publish happened. A result only counts while its ref still exists and points
at the recorded commit; a deleted or moved result ref preserves nothing.
Content that is staged and then changed or deleted on disk is in no published
result, so such a checkout is refused until the staged content is committed or
discarded. Plain editors and Git commands do not honor QueryMT's locks, so an
edit made in the instant between that final check and the deletion can still
be lost.
The checkout is then deleted and the response names the result ref that
preserves the discarded files in `preserved_by` (it is also listed in
`retained_refs`); `/worktree result` still presents those edits.

```mermaid
flowchart TD
    A[remove requested] --> B{ignored files present?}
    B -- yes --> R[refuse: unpreserved_content]
    B -- no --> C{working state tree equals a published result tree?}
    C -- yes --> D[delete checkout, report preserved_by]
    C -- no --> R
```

If files changed after the last publication, removal is refused with
`unpreserved_content`; the message states that the working state differs from
the last published result, names it, and suggests publishing again. An
archived owner session can still run `/worktree publish` (it only pins a
result ref and never changes the checkout), so after a refused
`remove --archive` publish again from that conversation (or run
`/worktree publish <workspace_id>` from any other local session) and retry the
removal. Ignored
files are never captured by a publication, so they always block removal. An
interrupted removal of published work re-runs the same check on recovery and
completes only if the working state still matches.

### Removal, external writers, and retained refs

The repository-administration lock coordinates QueryMT processes only; plain
Git commands and editors never honor it. Removal therefore assumes external
writers and is race-safe by construction:

- The managed branch is observed during the preservation checks and deleted
  with an **expected-target transaction** (delete only while it still points
  at the observed commit). If an external writer moves the branch between
  check and deletion, the branch — together with its new history — is
  **retained, never deleted**, and the removal response discloses the race in
  `branch_moved_during_removal` plus the branch in `retained_refs`.
- Removal responses always report exactly what remains:
  `checkout_removed`, `removed_branch`, `branch_moved_during_removal`,
  `retained_refs`, and, when uncommitted work was discarded because a
  published result preserves it, `preserved_by`. A response never claims complete deletion when anything
  was retained or refused; baseline refs of removed workspaces are always
  retained and listed.
- Interrupted `removing` state recovers through the same safety checks, run
  freshly: a branch moved while removal was interrupted is refused as
  unpreserved until its commits are contained in a retained result ref, and
  an already-deleted branch or vanished checkout is completed idempotently
  without unconditional deletion.

For an interrupted `provisioning` or `removing` operation, use
`/worktree recover <id>` (or its typed extension). Recovery completes the
persisted intent conservatively and never starts an actor or changes its owner.
Pending isolated forks recover by session id through the typed extension:
`querymt/worktree/recover` with `{"session_id":"<id>"}`.

### Provisioning phases and recovery

Provisioning records its progress durably after every step, so a crash at any
boundary can be replayed from the recorded state instead of guessing:

1. **Intent persisted** — the workspace row exists with its source identity
   (source checkout and repository), requested baseline policy and ref,
   relative cwd, intended branch and checkout path, and a unique operation id.
   Nothing has been captured or allocated yet.
2. **Baseline bound** — the immutable baseline identity is durably bound.
3. **Baseline ref published** — `refs/qmt/baselines/<workspace-id>` exists at
   the bound baseline.
4. **Branch created** — the managed branch exists at the baseline commit.
5. **Checkout created** — the linked worktree exists; only the final
   `ready` transition remains.

Recovery behavior depends on how far the interrupted allocation got:

- **Intent-only (no baseline bound).** The recorded source and policy are
  sufficient to finish: recovery re-resolves the recorded ref (or source
  HEAD) or re-runs the validated current-working-tree capture against the
  recorded source checkout. The source must still exist and be a usable
  repository — recovery never fabricates a baseline. If the source is
  unavailable or the recorded ref no longer resolves, the workspace stays
  non-runnable (`provisioning`) with an actionable diagnostic in
  `last_error`, and a later explicit retry succeeds once the source is back.
- **Recovery-time captures are disclosed.** A baseline captured during
  recovery reflects the source contents at recovery time — not the state
  before the interruption — and is reported as
  `baselineSource: "captured-during-recovery"`; a baseline that was already
  bound before the crash is reported as `"bound-before-interruption"` and is
  preserved exactly. Recovery never recaptures or replaces a bound baseline.
- **Retained baseline refs are repaired, never rewritten.** If the process
  crashed after binding the baseline but before publishing its ref, recovery
  recreates `refs/qmt/baselines/<workspace-id>` at that exact baseline. If a
  ref with that name already exists at a different commit, recovery refuses
  with an explicit conflict instead of overwriting it; resolve the conflict
  manually, then retry.
- **No duplicates, no silent startup.** Recovery reuses the recorded branch,
  checkout path, and operation id — including branches or checkouts that
  were already created before the crash — and never registers a second
  workspace row or a second writable owner for the same checkout.
  Pre-existing directories at the checkout path that QueryMT does not own
  are preserved untouched. Recovery never launches an actor; only a fully
  provisioned and durably bound workspace becomes runnable, and a pending
  isolated fork still cannot load or resume as local execution.

## Delegation startup spans

Starting an isolated delegate has no hidden time: every phase between the
`delegate` tool call and the delegate's first prompt is a named `tracing` span,
exported with the rest of your OpenTelemetry traces. Each span records the
counts that explain its duration, so a slow start can be read off the trace.
There are no per-file spans.

```mermaid
flowchart TD
  H[delegation.orchestrator.handle_event]
  H --> CL[delegation.claim]
  H --> QW[delegation.queue_wait]
  H --> EX[delegation.execute]
  EX --> AD[delegation.admission]
  EX --> RP[delegation.resolve_parent]
  EX --> AW[delegation.allocate_workspace]
  EX --> SH[delegation.start_hook]
  EX --> CS[delegation.create_session]
  EX --> SU[delegation.summarize]
  EX --> IP[delegation.inject_planning_context]
  AW --> LW[worktree.lock.wait]
  AW --> CA[worktree.capture]
  CA --> CM[worktree.capture.manifest]
  AW --> PR[worktree.provision]
  PR --> LW2[worktree.lock.wait]
  PR --> CO[worktree.checkout]
```

`delegation.queue_wait` is a sibling of `delegation.execute`, not a child: the
parallel slot is acquired before execution starts. `worktree.*` spans nest under
whichever span is active when the worktree service runs, normally
`delegation.allocate_workspace`. The tree above shows one run; a lock wait
appears wherever a lock is taken (batch lock and mutation gate during baseline
capture, admin lock during provisioning).

| Span | Parent | Fields |
|---|---|---|
| `delegation.claim` | `delegation.orchestrator.handle_event` | `attempts`: claim attempts |
| `delegation.queue_wait` | `delegation.orchestrator.handle_event` | — (the duration is the wait for one of the parent session's `max_parallel` slots) |
| `delegation.admission` | `delegation.execute` | `authority`: `local`, or `peer` for a delegation admitted for a remote peer (the `remote` feature) |
| `delegation.resolve_parent` | `delegation.execute` | `bound`; only present for a fresh isolated delegation |
| `delegation.allocate_workspace` | `delegation.execute` | `workspace_id`, `handoff` (`true` when the delegate takes over an existing workspace) |
| `delegation.start_hook` | `delegation.execute` | `contexts`: contexts returned by the `delegation_start` hook |
| `delegation.create_session` | `delegation.execute` | — |
| `delegation.summarize` | `delegation.execute` | `history_messages`, `summary_bytes`, `strategy`, `outcome` (`injected`, `rejected`, `timeout` or `skipped`) |
| `delegation.inject_planning_context` | `delegation.execute` | — |
| `worktree.lock.wait` | the caller | `lock` (`batch`, `admin` or `gate`), `checkout` (gate only: the checkout the gate guards), `polls`; the duration is the time spent waiting |
| `worktree.capture` | the caller | `attempts`, `files_read`, `bytes_read`, `objects_written`, `reused_index_entries`, `racy_rehashed` |
| `worktree.capture.manifest` | `worktree.capture` | `paths`: paths fingerprinted |
| `worktree.provision` | the caller | `workspace_id` |
| `worktree.checkout` | `worktree.provision` | `files`: files checked out |

`delegation.summarize` records an `outcome` so a summary that was discarded (for
example cut off by its token limit) is visible in the trace. Spans of a
long-running parent can reach the trace backend after their children, so a
running session may show children whose parent span has not been exported yet.

### What baseline capture reads

A `current_working_tree` baseline (always used for delegates) reads only what
changed. A tracked file whose stat data matches its real-index entry, and which
is not racily clean, reuses the entry's object id and is not opened. Modified
and untracked files, entries with special index flags, files whose
attributes or configuration convert content, and anything else that cannot be
proven unchanged are read. An index entry is reused only when its blob's size
equals the file's size, so blobs normalised under earlier settings (for example
a `core.autocrlf` that has since been turned off) are read again. An object the
repository already holds is not written again. The baseline still contains the raw working bytes and on-disk
modes.

Validation compares fingerprints (HEAD, index entries and the stat data of
captured and untracked paths) before and after the capture instead of capturing
again, so an attempt makes one capture. `worktree.capture` reports how much was
read (`files_read`, `bytes_read`), how much was written (`objects_written`),
how many files were not opened (`reused_index_entries`) and how many recently
modified files were re-hashed (`racy_rehashed`). A repository that applies line-ending
conversion to most files reads most files and sees little speed-up.

## Resuming and loading

A session's workspace binding is persisted independently of conversation
contents. Resume/load always resolve that binding first:

- The session runs in its **persisted checkout** — the same path across
  restarts — regardless of where the client reattaches from. The binding,
  not any caller-supplied path, is the single authority for the effective
  working directory; tool context, indexes, hooks, and delegation all
  resolve it the same way.
- A **conflicting `cwd` request fails** with a workspace-specific diagnostic;
  it is never silently re-bound to a different directory.
- A **missing checkout fails closed**. Deleted worktrees are recorded
  (lifecycle `missing`) and the session refuses to attach, rather than
  falling back to the original checkout.

One workspace has exactly **one writable owner session**. A second session
cannot attach to an owned checkout; it creates its own through an explicit
creation request.

## Workspace-scoped slash commands

Slash commands follow the effective workspace. A managed session discovers
its commands from its **bound checkout**, not from the directory the agent
process was started in:

- **Project commands** (`.qmt/commands/*.md`) are re-resolved from the
  checkout for both the advertised catalog and the actual `/command`
  expansion, so the two always agree. Two checkouts of the same project can
  define the same command differently, and each session expands its own
  version.
- A command that exists **only in an isolated checkout** can be invoked in
  that session; the original checkout does not consult the isolated one.
- **Global and configured sources** (for example `~/.qmt/commands` and
  explicitly configured paths) follow the same discovery configuration as
  agent startup, and the scripts policy (enabled/disabled) is unchanged.

```console
# In the original checkout, /deploy may read:
#   "Deploy to staging"  (project command committed on main)
/worktree create feature-x
# In the isolated session, the same .qmt/commands/deploy.md now reads:
#   "Deploy the service"  (as defined in that checkout)
/deploy api
```

Absolute paths inside command prompts are **not rewritten** — a prompt that
hard-codes `/Users/me/project/src` keeps referring there, so prefer
repository-relative paths in shared command files. The native `/worktree`
command family keeps its built-in interception and is never expanded as a
prompt command, and legacy local sessions continue to use the registry
built at agent startup.

## Forking

Forking a session copies its conversation up to a message fork point, as
before. An isolated source automatically gives the fork its own fresh
workspace, even without metadata. A local source can request isolation explicitly:

- The fork's checkout reflects the source's **current working contents** by
  default — not the historical filesystem state at the fork point. The
  response discloses this via
  `_meta.querymt.sessionWorkspace.disclosure = "fresh-working-state"` and
  includes the fork's `workspaceId` and `sessionCwd`.
- The fork's persisted session cwd **is** its bound checkout: the row, the
  workspace binding, listing, load, and resume all agree with no external
  rewrite. Historical absolute paths in copied messages are context only —
  they are not rewritten, and there is **no live workspace switching**.
- The message fork point and the workspace association are recorded
  **separately**: selecting an older message does not rewind files.
- Forks never share a checkout with the source, a sibling, or the parent.
- Forks of local sources without workspace options remain pure message copies.
- An explicit local fork of an isolated source is rejected rather than sharing its checkout.

### Pending and failed fork creation

Creation is fail-closed at every boundary. An invalid request creates no
fork row and copies no history. Once the conversation copy commits, a
durable **startup barrier** (a pending isolation intent) travels with the
fork until its workspace is allocated, bound as the single writable owner,
and the execution cwd is published atomically in SQLite:

- A pending or failed fork is **not runnable**: load and resume reject it
  with `fork isolation is pending; refusing local fallback` instead of
  running it in the source checkout — including after a restart or when no
  workspace service is configured.
- Failures compensate only newly allocated, unused resources: a workspace
  whose owner binding failed is marked `failed` (diagnostic retained, Git
  resources preserved for explicit recovery/removal); the copied history is
  always preserved.
- Session **listing flags these forks** (`pending_isolation`), and the
  workspace view carries the failed lifecycle when one exists, so a pending
  fork is never mistaken for a legacy local session.
- **Recovery is explicit** and creates no duplicate owners:
  `querymt/worktree/recover` with `{"session_id": ...}` completes a pending
  fork — reusing its bound workspace when a previous attempt already
  attached it, otherwise allocating one (with a baseline captured at
  recovery time, disclosed in the response) — persists the execution cwd,
  and releases the barrier in one validated SQLite transaction. Workspace
  records with interrupted provisioning/removal intents recover by id via
  `/worktree recover <workspace-id>` as before. A recovered fork runs in its
  own checkout; retries are refused once nothing is pending.

## Ownership handoff

A managed checkout has one writer, but a long conversation may want a fresh
context without moving any files. **Handoff** starts a new session in the
*same* checkout and moves ownership to it. No running session changes root:
ownership moves to a new session. Files, branch, index and baseline are
untouched.

```text
/worktree handoff            # clean successor, no history
/worktree handoff next       # name the successor
/worktree handoff --summary  # seed it with a summary of this conversation
```

=== "ACP"

    ```json
    {"method": "querymt/worktree/handoff",
     "params": {"session_id": "<owner>", "name": "next", "summary": true}}
    ```

=== "Rust"

    ```rust
    use querymt_agent::worktree::{HandoffOptions, WorkspaceTarget};

    let handed = agent.worktrees().expect("enabled")
        .handoff(WorkspaceTarget::Session(owner), HandoffOptions::default())
        .await?;
    println!("{} now owns {}", handed.session_id, handed.checkout_path);
    ```

=== "Python"

    ```python
    handed = await agent.worktrees.handoff(session_id=owner, summary=True)
    print(handed["session_id"], handed["summary_seeded"])
    ```

The response carries `session_id`, `previous_session_id`, `workspace_id`,
`checkout_path`, `session_cwd`, `branch` and `summary_seeded`. The successor is
listed nested under the previous owner (fork origin `worktree`).

**Preconditions.** The workspace is `ready`, owned, and the owner is hosted
locally. A loaded, idle owner is unloaded so it releases its shared activity
lease, then the exclusive lease must be obtainable; a running turn, queued or
steered input, shared delegates, or another process using the checkout refuse
the handoff with `owner_active` and create nothing.

**Atomicity.** The successor is persisted behind the same durable startup
barrier as isolated forks, ownership moves with one conditional update
(`owner = previous AND lifecycle = ready`, so racing handoffs have exactly one
winner), and only then is the barrier released. A crash before the transfer
leaves the previous owner in place; a crash after it leaves a successor that
owns the workspace but stays non-runnable. In both cases
`querymt/worktree/recover` with the successor's `session_id` completes the
transfer (or confirms it) and releases the barrier; retries create no second
owner and the successor never runs unowned.

**Summary.** Clean by default. With `summary`, the compaction pipeline runs
over the previous conversation *before anything is created* and the result
seeds the successor as its initial context (`summary_seeded: true`). The
`pre_compaction` and `post_compaction` [hooks](hooks.md) run with
`trigger = "handoff"`: `pre_compaction` can supply the summary or block it (the
handoff is then refused with `summary_blocked`), `post_compaction` can append
to it, and the owner's active task is added as for any compaction. When the
owner's latest compaction summary is current (only notices and tool records
follow it), it is seeded as it is: no request is sent and no hook runs. A
summarizer failure returns `summary_failed` with ownership unchanged. The
summary is sent where `[agent.execution.compaction]` says (the owner's own
provider and model when it says nothing). The owner's actor is already
unloaded, so a `session/cancel` for the owner session is routed to the summary
instead: it stops a request in flight, ends the handoff with `summary_cancelled`
and releases the workspace. While the summary runs, the workspace is held
exclusively, so a prompt to the owner or to a session sharing the checkout is
refused until it ends.

### Read-only previous owners

After a handoff the previous owner stays listable and loadable, but it never
materializes again, so it cannot reload as a local or shared session inside
the checkout it gave away:

- `session/load` replays its history and discloses
  `_meta.querymt.sessionAccess = {"mode": "read_only", "reason":
  "owner_transferred", "ownerSessionId": "<current owner>"}`.
- Prompts (including native commands), queued or steered input, undo/redo and
  forks are refused with `owner_transferred` before any tool can run; worktree
  operations addressed by that session id report the same code.
- Its snapshots are context-only: undo and redo are refused, so they can never
  touch the successor's files.
- Loading it needs no actor: history and the event journal are read directly,
  and no configuration update is sent because there is no live configuration.

**Handoff announcement.** Committing a handoff records a durable
`worktree_ownership_transferred` event on the previous owner's stream and sends
it as an `agent_message_chunk` with the stable `message_id`
`worktree-handoff-<workspace_id>-<successor>` and
`_meta.querymt.worktreeHandoff = {workspaceId, successorSessionId,
summarySeeded}`. Every client attached to the previous owner receives it before
a native `/worktree handoff` response, and it is replayed after the history
whenever the session is loaded. If the event cannot be recorded the failure is
logged and the handoff still succeeds.

**Compatibility.** The new durable event kind makes the journal of a session
that has been handed off unreadable by binaries that predate it (the same
precedent as `session_workspace_bound`); upgrade every node sharing a database
before using handoff. Profile runtimes built from one `AgentInfra` share its
event fanout and storage journal, so announcements reach connections served by
the root agent; runtimes given separate fanouts are only forwarded if they are
registered as event sources.

### Delegating to a successor (`handoff_from`)

An orchestrating session can also hand a worktree to a **delegate**: the
`delegate` tool's `handoff_from` argument names an earlier isolated delegation
of the same session, and the new delegate session becomes the owner of *that*
delegation's worktree (see [Delegation](delegation.md)). It uses the same
ordering as `/worktree handoff` (stop the idle owner, take the exclusive
activity lease, create the successor behind its startup barrier, transfer with
one compare-and-swap, release), with these differences:

- the successor is a delegate session: parent is the delegating session, fork
  origin `delegation`, no copied history (except a seeded compaction summary,
  below), hidden from listings;
- ownership moves **before** the delegate's actor starts, and the previous
  owner's stream records `worktree_ownership_transferred`
  (`summary_seeded` is `true` when a summary was seeded);
- when the work is being **continued**, the delegate starts with the previous
  owner's latest compaction summary as its first exchange, before its
  delegation prompt, with no model request. That is the case when the previous
  owner is a delegate of the same session and its delegation failed or was
  cancelled, or it ran the same agent as the new delegate. A handoff to a
  different agent after a completed delegation (a reviewer after a coder)
  seeds nothing, because the summary's objective and next steps are the
  previous agent's. When the previous owner worked past its summary the seeded
  text says so, and that its later edits are in the workspace. If the summary
  cannot be stored the delegation fails before the delegate runs and ownership
  stays with the previous owner;
- a failed start (also one after the delegate's actor started) never fails the
  workspace: ownership goes back to the previous owner, which is writable again
  and can be handed off later, and the successor is discarded; if that is
  refused too, the successor keeps the workspace and `recover` resolves it;
- a delegation holds its delegate's worktree until it reports its terminal
  state, not only while the delegate's turn runs: verification, the summary
  read and the result capture happen after the turn. Until then a handoff (by
  `handoff_from` or `/worktree handoff`), archive, removal or snapshot merge of
  that worktree is refused with `owner_active` and changes nothing;
- the worktree stays recorded under the delegation that created it, so results
  of every owner are accepted with that one id.

```mermaid
sequenceDiagram
  participant P as Orchestrator session
  participant O as Delegation orchestrator
  participant W as Worktree ops
  participant C as Coder session (owner)
  participant R as Reviewer session
  P->>O: delegate(reviewer, handoff_from=D1)
  O->>W: find D1's worktree, check it was made by P
  O->>W: begin_handoff: stop idle owner, hold exclusive lease
  W->>C: unload (refused with owner_active while it runs)
  O->>R: create session behind startup barrier
  W->>W: transfer owner C to R, release lease
  O->>C: record worktree_ownership_transferred
  R->>R: start actor, run, edit files in place
  O->>W: publish result R2 on the worktree
  O-->>P: completed, accept_delegation_result(D1, R2)
  P->>W: accept_delegation_result(D1, R2): one commit, coder + reviewer changes
```

Delegates read `.agents` (skills, commands, `AGENTS.md`) from **their own
checkout**, so a worktree delegate sees the files committed or present in its
baseline. A gitignored `.agents/` directory is not in a delegate's baseline and
is therefore not visible to delegates.

## Archiving from any session

`archive` permanently retires execution in a managed checkout while preserving
the conversation history and the durable binding. It works from the owning
session itself or from any other local session; there is no need to close or
detach anything first.

```text
/worktree archive              # this session's workspace
/worktree archive <id>         # any workspace
/worktree remove               # this session's workspace (must be archived)
/worktree remove --archive     # archive, then remove, in one request
```

**Order.** Resolve the target (a workspace id or its owner session), treat an
already-archived workspace as success without a new event, require a locally
hosted owner (`owner_not_local`), unload an idle owner actor (a running turn,
queued input or steering refuses with `owner_active`), then take the exclusive
activity lease (shared delegates or another process refuse with
`owner_active`). The record is re-read under the lease before the lifecycle
compare-and-swap, and archive and removal both run under that same lease. A
refused archive changes nothing. A prompt that arrives first makes the owner
busy; one that arrives after the lease is taken finds the workspace not `ready`.

**`remove --archive`.** An owned workspace is archived first. If removal is then
refused (`unpreserved_content`, `unpreserved_commits`), the workspace stays
archived, the refusal says so, and the error data carries `archived: true`; the
archive is never rolled back. Without `--archive`, removing an owned workspace
returns `workspace_not_archived`.

**Read-only archived owners.** Like a previous owner after a handoff, an archived
owner stays listable and loadable but never materializes an actor:

- `session/load` replays history and discloses `_meta.querymt.sessionAccess =
  {"mode": "read_only", "reason": "workspace_archived", "workspaceId": "<id>"}`,
  with no configuration update.
- Prompts, queued or steered input, undo/redo, forks and model/mode/config changes
  are refused with `workspace_archived`.
- Native `create`, `publish`, `handoff` and `archive` are refused; `list`,
  `status`, `result`, `remove` and `recover` stay available so cleanup can be
  finished from the archived conversation. Removal keeps the read-only state.

**Archive announcement.** Archiving an owned workspace records a durable
`worktree_archived` event on the owner's stream, sent as an `agent_message_chunk`
with the stable `message_id` `worktree-archived-<workspace_id>` and
`_meta.querymt.worktreeArchived = {workspaceId, bySessionId?}`. For
`remove --archive` the update is recorded **after** the removal attempt and
states its outcome (`removal` is `removed`, or `refused` with the code and
reason); its text then says the workspace was archived and removed, or archived
but not removed, instead of asking the user to run `/worktree remove`. Every attached
client receives it before the response of a native command issued from the owner
(except over the legacy `AcpServer::run_stdio` forwarder, where the update may
arrive after the response; clients must not rely on that ordering there), and it
is replayed after the history on load. If it cannot be recorded the
failure is logged and the archive still succeeds. Like the handoff event it makes
the journal unreadable by older binaries; upgrade every node sharing a database
first.

**Session archive/resolve.** Patching a session's lifecycle with `archived` or
`resolved` set to `true` unloads its idle actor when it owns a ready managed
workspace, so a later worktree archive from elsewhere succeeds. It does not
archive the workspace and never blocks on a busy actor; archiving the workspace
is an explicit worktree action.

**Visible native failures.** Every refused or failed native `/worktree` command,
usage errors included, returns a successful prompt response whose
`_meta["querymt.worktree"].error = {code, message}` and shows the message as a
session update before the response (except over the legacy
`AcpServer::run_stdio` forwarder, where the update may arrive after the response;
clients must not rely on that ordering there). Refusals of mutating commands
are durable replies (see above) and survive a reload. ACP extension methods keep
returning JSON-RPC errors with `data.{code, message}`.

**Cancel on read-only sessions.** `session/cancel` for an archived owner or a
previous owner succeeds without effect (these sessions have no actor).

A client should render `_meta.querymt.worktreeCommand` replies (with error
styling by `code`) and switch the session to read-only live when
`worktreeArchived` or `worktreeHandoff` metadata arrives.

## Undo, snapshots, and workspace references

Undo and redo reuse the **existing snapshot backend**, unchanged. The
backend is bound to the session's effective cwd, so each workspace keeps
its own undo history, and undo/redo never moves project branch refs or
restores files in sibling or original checkouts.

Snapshot coverage stays exactly as before isolation: snapshots capture
the working files inside the session's cwd scope (hidden files and
gitignored paths are not captured), and undo history is not a complete
export of Git working state.

Two kinds of Git references exist side by side and do not interfere:

- **Snapshot commits** live in a shadow repository under QueryMT's data
  directory and power undo/redo only. They are not project branches and
  are not used as baselines or results.
- **Workspace refs** (`refs/qmt/baselines/<workspace-id>`, plus retained
  result references) are real refs of your project repository. They keep
  workspace baselines and delegate results reachable for review and
  recovery across restarts.

Snapshot garbage collection prunes only the shadow snapshot history. It
never removes workspace baseline or result references, so collected undo
history does not affect result review or recovery.

Snapshots can also be **disabled entirely**: workspace creation, isolated
delegation, and the worktree command surface keep working without a
snapshot backend, and undo reports its usual unavailable-backend behavior
rather than substituting workspace Git refs as undo history. Enabling
isolation never silently enables snapshots when they were disabled.

### Linked snapshot store of a managed workspace

The snapshot store of a managed workspace is *linked* to its source
repository, so the first snapshot of a fresh workspace does not copy the
baseline again. The source already holds every baseline object, and
`refs/qmt/baselines/<workspace-id>` keeps them reachable. Two files in the
workspace's snapshot store record the link:

- `objects/info/alternates` lists the source repository's object directory
  (`<common dir>/objects`), once. Git reads objects through it, so the store
  stays a plain Git object store that `git` can open.
- `qmt-baseline` names the workspace's baseline commit. Both files are
  replaced atomically.

A linked store skips writing an object only when it is already in the store
itself or is reachable from the `qmt-baseline` commit's tree. Everything else
is written into the store's own `objects/`, even when the source repository
happens to hold it: content the delegate staged or committed in its linked
worktree is not pinned by anything and could disappear when the workspace
branch is deleted and the source pruned, which would make undo and snapshot
garbage collection fail. Only the baseline is trusted.

**Large files are always stored.** A file at or above the large-file
threshold (16 MiB) is copied into the store even when the baseline holds it,
so restoring it streams from a loose object instead of loading a packed
source object into memory.

The runtime links the store before any snapshot is taken, when a managed
session is created, handed off, forked, **loaded or resumed**. Existing
stores of managed workspaces are therefore linked the next time their session
is loaded or resumed; objects they already wrote stay valid. Linking is best
effort and never blocks the session:

- the store stays **unlinked** (self-contained) when the source repository
  uses a different object format, for example SHA-256 against a SHA-1 store
  (the mismatch is logged at debug level), or when the source object
  directory is missing;
- a store that is busy with an in-flight snapshot or restore is skipped and
  linked on a later load or resume;
- sessions that are not bound to a managed workspace never link, and keep a
  self-contained store.

Removing the source repository already breaks a managed workspace, and it
also removes the objects a linked store reads. Reading such a snapshot then
fails with the usual "object not found" error naming the snapshot. An
`alternates` file left behind by an older or rolled-back build is harmless:
it only adds a read source, and the store's own objects are unaffected.

## Accepting a delegate result

A session that has reviewed an isolated delegate's retained result accepts it
with the `accept_delegation_result` tool (`delegation_id` and the reviewed
`result_commit`; no paths, commands or messages). Integration is deterministic
runtime code, not a prompt:

- The delegate's change is exactly `baseline → result`. It is applied with a
  three-way merge against the checkout's **current** `HEAD`, so when parallel
  siblings share one baseline, the one accepted second is layered on top of the
  one accepted first. Overlapping edits report a **conflict** and change nothing.
- The change becomes **one commit on the checkout's current branch** (the branch
  is advanced directly). The message names the objective and carries
  `QueryMT-Delegation`, `QueryMT-Workspace`, `QueryMT-Result` and
  `QueryMT-Baseline` trailers. The author and committer come from the
  repository's Git configuration (system, global and user config are read; a
  missing identity is refused, none is invented).
- Local work is never swept in: only the paths in the delta are written and
  committed. If any of them has staged, unstaged, untracked or ignored local
  state, or the delegate's baseline already contained uncommitted edits to it,
  the request is **refused** and nothing changes. Detached `HEAD`, an
  in-progress merge/rebase/cherry-pick, sparse checkout, submodule changes and
  unresolved conflicts are also refused.
- Accepting the same result again returns the original commit
  (`refs/qmt/integrations/<workspace-id>/<result-commit>`); only the delegation's
  parent session may accept, and never into the delegate's own workspace.
- A refusal or conflict is final for that result. Delegate the underlying change
  again from the current state rather than patching by hand.
- After a successful acceptance (or one that finds the result already
  integrated, or the branch already holding all of it), `[agent.workspace]
  after_accept` retires the worktree: `keep`
  (default) leaves it, `archive` archives it, `remove` archives it and removes
  the checkout. It is the same step as `/worktree merge --archive` /
  `--remove`: the idle delegate session that owns the worktree is unloaded
  first, the archive is announced on its stream with the merge commit, and
  removal keeps anything no result preserves (result refs are retained, so a
  repeated acceptance still reports the original commit). Retirement never
  fails the acceptance: a worktree whose owner is still running, or with
  content no result preserves, stays, and the tool result says why.

### Keeping the delegate's commits (`history`)

`accept_delegation_result` takes an optional `history`: `"squash"` (the default,
the behaviour described above) or `"commits"`. With `history = "commits"` each
commit the delegate made after its baseline is replayed onto the checkout's
current branch, oldest first (a commit that changes nothing there is skipped), with its own message and **author** (name, email and
date). The committer is the repository's configured identity. A final commit
holds whatever the delegate left uncommitted (the objective's message, as a squash
would use); it is omitted when the worktree was clean. Every kept commit message
gets the four `QueryMT-*` trailers, appended to its own trailer block (such as
`Signed-off-by:`) when it ends with one. The message is otherwise kept as it is:
blank lines, trailing spaces and line endings are not cleaned up (only blank
lines at its end go), and one that is not UTF-8 keeps its bytes and its commit's
`encoding` header. A result that has no recorded captured head,
or no commits after the baseline, makes just that single commit.

Use it when the delegate's commits must stay separate, for example a rename-only
commit followed by an edit, instead of merging them by hand. Any other `history`
value is rejected as invalid input before anything runs.

**Integrating the same worktree again.** Every integration that keeps commits
replays them from the worktree's baseline, not from what an earlier integration
already landed. If you continue a worktree after an acceptance (or merge) and
keep its commits again, the first commits are replayed onto a branch that
already holds them and their changes usually conflict, so the integration is
refused with a conflict. Use `history = "squash"` (the default) for a later
integration of the same worktree: it replays no earlier commit, though it still
conflicts where the continued work changes lines the earlier integration already
changed. The refusal changes nothing.

- **Linear history only.** The commits are walked along first parents from the
  captured head to the baseline. A merge commit in that range, or a range that
  does not reach the baseline, is refused with `history_not_linear`; accept with
  the default squash instead.
- **Each commit is a three-way merge** of its own change onto the previous
  step, starting from the checkout's current `HEAD`. The first conflicting
  commit is reported as a conflict with its paths, and nothing is written.
- **One transaction.** The branch moves to the last commit and the integration
  record is created in the same compare-and-swap reference transaction, and the
  intent file lists the commits, so an interrupted acceptance is recovered as
  one unit. Accepting the same result again returns the last commit.
- **Fast-forward.** If the checkout is still on the delegate's baseline commit,
  the delegate left nothing uncommitted, every one of its commits still changes
  the branch, no message hook ran and `pre-commit` changed nothing, the branch is
  moved onto the delegate's own commits and no new commit object is written. Those commits carry **no
  `QueryMT-*` trailers**. The reply says the branch was moved forward and that
  no commit was created. If a hook edits the tree, or a `prepare-commit-msg` or
  `commit-msg` hook runs at all, the chain is written with trailers instead: those
  hooks were given the messages with trailers, so those are the ones that land.
- **Hooks.** `pre-commit` runs **once**, on the final contents the branch will
  hold, not per commit. `prepare-commit-msg` and `commit-msg` run **once per
  commit**, in order, each seeing that commit's message; a rejection of any one
  (`commit_rejected`) rolls back the whole acceptance. A hook that checks every
  commit separately (for example, that each commit builds) cannot do that here.
  Content that is only in an earlier commit, such as a file a later commit
  deletes, is **not** seen by `pre-commit` but does enter the branch's history,
  and is pushed with it. Where `pre-commit` keeps secrets or other content out of
  the history, use the default squash.

A delegate that ran by [handoff](#delegating-to-a-successor-handoff_from) in
an earlier delegate's worktree publishes its own result on that worktree.
Accept it with the **worktree's original delegation id** (the one that created
it) and the new result commit: the delta is still `baseline → result`, so it
contains the earlier owners' edits as well as the new owner's. Each retained
result records the delegation whose completion published it, and acceptance
requires *that* run to be complete: a result published by a completed reviewer
is accepted even when the coder that created the worktree failed or was
cancelled. A result published without a delegation (`/worktree publish`, a
merge snapshot) is judged on the worktree's own delegation, as before.

### How an acceptance runs

No Git executable is involved. The whole transaction runs under the requesting
session's checkout mutation gate (a checkout-keyed gate under the storage root
when the session has none) and holds the checkout's real `index.lock` from the
local-work check until the index is updated:

1. Recover an unfinished earlier acceptance on the same checkout (see
   [Recovery](#recovery-of-an-interrupted-acceptance)), then check the replay
   record.
2. Preflight, compute the delta `baseline → result`, three-way merge it with
   `HEAD`, and check local work.
3. Persist an intent file in the checkout's per-worktree Git directory
   (`qmt-integration-intent.json`) and write exactly the touched files, with
   attribute filters, executable bits and symlinks.
4. Run the hooks, then re-read what they staged, commit, and move the branch and
   create the integration record in **one compare-and-swap reference
   transaction**.
5. Update the real index for the touched paths, release the lock, remove the
   intent, then run `post-commit`.

### Hooks

`pre-commit`, `prepare-commit-msg <file> message` and `commit-msg <file>` run from
`core.hooksPath` (default `<common dir>/hooks`) after the files are on disk, so
they see the result. They run with the checkout root as working directory, a
private index holding the merged tree as `GIT_INDEX_FILE`, `GIT_EDITOR=:`, and
every other inherited `GIT_*` variable removed. A hook that is not an executable
file is skipped, as Git does. Each hook is limited to 600 seconds and its whole
process tree is killed on timeout. On Windows hooks run through `sh`; a present
hook without `sh` is refused (`hook_requires_sh`).

Differences from `git commit`:

- There is **no `--no-verify`**: hooks cannot be skipped, by the model or anyone
  else.
- `post-commit` runs after the commit is final; its failure is logged and the
  acceptance still succeeds.
- A hook may re-stage files this acceptance **writes** (a formatter, for
  example) and the staged content is committed. Staging anything else is
  refused (`hook_changed_paths_outside_delta`), including delta paths an earlier
  sibling already integrated, because those were never checked for your local
  work. That staging is left in the private index only, and nothing is
  committed.
- A hook that edits a written file **without** re-staging it commits the
  applied content; the edit stays in your working tree and shows up in
  `git status` (the index entry is not given the edited file's stat data).
- Hooks see the whole working tree, including your unrelated uncommitted
  work, which looks "unstaged" relative to the private index. Hook managers
  that stash or restore unstaged changes around the hook (pre-commit,
  lint-staged) will touch those files; if such a hook is killed by the
  timeout mid-stash, recover your work from `git stash list`. Commit or stash
  unrelated work first when such hooks are installed.
- The commit message is cleaned like `git commit -m` (trailing whitespace
  stripped, blank runs collapsed); an empty message is refused
  (`empty_commit_message`).
- Hook managers that rely on variables Git sets for `git commit` itself may
  behave differently.
- **Commit signing is not supported.** With `commit.gpgSign=true` the request is
  refused (`signing_unsupported`) before anything is written; QueryMT never
  creates an unsigned commit instead.

### Refusal codes

Every refusal leaves the branch, the index contents and your files as they were
(the one exception, `hook_changed_paths_outside_delta`, leaves the hook's own
edits in place).

| Code | Meaning |
| --- | --- |
| `invalid_result_commit`, `ambiguous_result_commit`, `result_not_found`, `delegation_not_complete`, `no_isolated_workspace`, `no_baseline`, `not_parent_session`, `wrong_repository`, `wrong_target` | The request does not match durable state |
| `integration_record_unreachable` | A record exists for this result, but its commit is not on the current branch (for example after a reset); delete the ref named in the message to accept again |
| `unborn_head`, `detached_head`, `operation_in_progress`, `sparse_checkout`, `unknown_object`, `missing_identity`, `signing_unsupported`, `unsupported_gitlink`, `unsupported_filter` | The checkout or result cannot be integrated natively |
| `index_locked` | An `index.lock` exists that QueryMT did not create |
| `unmerged_entries`, `touches_local_changes`, `baseline_local_edits` | Local work is in the way |
| `integration_pending` | An intent file appeared between recovery and apply (another writer outside the gate) |
| `branch_moved`, `head_changed` | The branch moved (or `HEAD` left it) while the acceptance ran, or an earlier interrupted acceptance cannot be resolved because of it |
| `touched_paths_edited` | An interrupted acceptance would be rolled back, but files it wrote were changed since |
| `commit_rejected` | A hook exited non-zero, timed out or could not start; the message names the hook and its output |
| `history_not_linear` | `history = "commits"` (or `--keep-commits`) found a merge commit in the delegate's range, or a range that does not reach the baseline; use the default squash |
| `hook_changed_paths_outside_delta`, `empty_commit_message`, `hook_requires_sh` | The hook phase did not produce a committable result |

A conflict is reported separately and lists the overlapping paths.

### Recovery of an interrupted acceptance

If the process dies mid-acceptance, the intent file names what was in flight and
the next acceptance on the same checkout resolves it first, under the gate:

- **The branch is still at the recorded `HEAD`** (the usual case): the touched
  paths are restored to `HEAD`, a record left by a torn reference transaction is
  deleted if it still names the abandoned commit, and the scratch files and
  intent are removed. Your other files are never touched. If any touched file
  now holds content that is neither what the acceptance wrote nor what `HEAD`
  has (you kept working after the crash), nothing is rolled back: recovery
  refuses with `touched_paths_edited`, naming the files. Move or restore them,
  then retry.
- **The branch is at the recorded commit** (the process died after the reference
  transaction): the record is recreated if missing and the real index is brought
  in line with the commit. The acceptance then reports `Integrated` with that
  commit. `post-commit` does not run in this case.
- **Anything else** (the branch moved to some other commit): recovery refuses
  with `branch_moved` and keeps the intent and your files for inspection.

A reference transaction that fails part-way (one of branch and record updated,
the other not) is not rolled back on the spot; the intent is kept and the same
recovery finishes or undoes it consistently.

To give up on an intent that cannot be recovered (after inspecting it), delete
`qmt-integration-intent.json` and any `qmt-integration-*` scratch files from the
checkout's Git directory (`git rev-parse --git-dir`), and restore the touched
paths it lists yourself.

A surviving `index.lock` is removed only when its identity (device, inode and
creation time) matches the one recorded in the intent, which proves the
interrupted acceptance created it. Any other lock, including a stale one from a
Git process, is never removed; the acceptance is refused with `index_locked`
until you remove it yourself. A hook rejection or a failure before the reference
transaction is rolled back in the same call while the acceptance still holds the
index lock, so a failed acceptance does not leave applied files behind; if that
rollback cannot run, the error says so and the next acceptance retries it.

Delegation completion does not mean the objective succeeded: a delegate that
stopped without changing anything reports a result with no baseline-relative
changes, and the summary says so instead of offering it for acceptance.

## Merging a worktree

`/worktree merge` brings a top-level worktree's work back to the checkout it was
created from, using the same native pipeline as
[accepting a delegate result](#accepting-a-delegate-result): a three-way merge of
exactly the baseline-relative delta, refusal on local edits, the repository's
commit hooks, a compare-and-swap branch update and crash recovery.

```text
/worktree merge                       # snapshot this session's worktree and merge it
/worktree merge <workspace-id>        # from the source session or any other
/worktree merge --commit 3f9a2c1      # merge a chosen version, no snapshot
/worktree merge --keep-commits        # keep the branch's commits instead of squashing
/worktree merge --archive             # then archive the worktree
/worktree merge --remove              # then archive and remove it
```

```mermaid
flowchart TD
  A[/worktree merge/] --> B{--commit?}
  B -- no --> C[owner idle?<br/>else owner_active]
  C --> D[snapshot working state<br/>as a retained result]
  B -- yes --> E{retained result or<br/>commit on the worktree branch?}
  E -- no --> X[commit_not_on_workspace_branch]
  E -- yes --> F[retain it as a result]
  D --> G[source session idle?<br/>else source_active]
  F --> G
  G --> H[three-way merge of baseline to result<br/>into the source branch]
  H --> I{outcome}
  I -- merged / already merged / no changes --> J[optional archive or remove]
  I -- conflict or refusal --> K[nothing changed, code and paths]
```

**What is merged.** By default merge first publishes the worktree's current
working state as a retained result, exactly like `/worktree publish` (commits,
staged, unstaged and non-ignored untracked files; ignored files are reported, not
captured), and merges that result. It refuses with `owner_active` while the
worktree's owner session is mid-turn, so a half-finished tool write is never
captured. `--commit <rev>` takes no snapshot: it merges a retained result (a full
id or at least 7 hex digits) or a commit on the worktree branch after its
baseline, which is then retained like a published result. An archived worktree can
only merge an explicit `--commit`, because its live state is retired.

**Squash semantics.** The result lands as **one commit** on the source
checkout's current branch, containing only the worktree's own changes. The
worktree branch's individual commits are not kept as history and the commit has
one parent. Its message is `Merge worktree <name>` with `QueryMT-Workspace`,
`QueryMT-Result` and `QueryMT-Baseline` trailers. Because only the
baseline-relative delta is applied, uncommitted files the worktree inherited from
a dirty source are not committed, unlike `git merge <managed-branch>`.

**`--keep-commits`.** Instead of squashing, the commits the worktree branch made
after its baseline are replayed onto the source branch with their own messages and
authors, followed by one commit for the uncommitted remainder (`Merge worktree
<name>`) when there is one. It is the same chain as `history = "commits"` in
[accepting a delegate result](#keeping-the-delegates-commits-history): linear
history only (`history_not_linear` otherwise), `pre-commit` once and
`prepare-commit-msg` / `commit-msg` per commit, one reference transaction, and a
fast-forward without trailers when the source is still on the baseline commit
and the conditions listed there hold.
The baseline commit itself is never replayed. A later `--keep-commits` merge of
a worktree that was already integrated replays from the baseline again and
usually conflicts; use the default squash for it (the refusal changes nothing).
The reply lists the kept commits
(`commits`, oldest first, the last is `commit`) for an integrated merge; squash,
`already_merged` and `no_changes` replies are unchanged. `--keep-commits` combines
with `--archive` and `--remove`.

**Target.** The source checkout is the effective checkout of the session the
worktree was created from, otherwise the worktree's recorded source cwd. If that
checkout is gone, merge refuses with `source_missing`. The source session must
not be mid-turn (`source_active`). This is checked once, before the merge starts;
it does not block a turn started afterwards, so do not start work in the source
session while a merge is running.

**Hooks and local work.** `pre-commit`, `prepare-commit-msg` and `commit-msg` run
with no way to skip them, and a rejection is `commit_rejected`. Paths the merge
writes that have staged, unstaged, untracked or ignored local state in the source
are refused (`touches_local_changes`); overlapping edits are reported as
`merge_conflict` with the paths. Either way nothing changes. See the
[hooks](#hooks) and [refusal codes](#refusal-codes) above; they apply unchanged.

**Repeating a merge.** Merging a version that is already contained in the source
reports `already_merged` with the original commit, and a version with no changes
reports `no_changes`. The reply states `merged`, `already_merged` or `no_changes`,
the commit and branch, the changed paths, the merged result and whether this
merge published it.

**`--archive` / `--remove`.** Once the source contains the result (merged,
already merged or no changes) the worktree is archived, or archived and removed
under the usual safety rules. They are mutually exclusive. A follow-up refusal is
reported next to the merge outcome (`follow_up.error`) and never undoes or hides
the merge. After a refused merge the follow-up is skipped. When a session merges
and archives its own worktree, the archive announcement on its stream carries the
merge outcome.

!!! warning "`--include-local-changes` worktrees"
    A worktree created with `--include-local-changes` starts from a baseline that
    already holds the source's uncommitted edits. If the worktree then changes a
    file that was uncommitted in the source, merge refuses it
    (`baseline_local_edits`), because it cannot tell your edit from the
    worktree's. Commit or stash the source edits and create the worktree again, or
    apply the published delta yourself. Stash or commit anything already staged
    first (so `git commit` records only the worktree's changes), and apply the
    whole baseline-to-result delta rather than cherry-picking the result commit,
    which would omit earlier commits on the worktree branch:

    ```sh
    git diff "refs/qmt/baselines/<workspace-id>" \
             "refs/qmt/results/<workspace-id>/<result-id>" | git apply --index
    git commit
    ```

    `git apply` refuses a path whose source content differs from the baseline, so
    for the file with your uncommitted edit, merge that file by hand.

## Cleaning up worktrees

Worktrees pile up when their work reaches the source branch by a path that does
not retire them: a merge done by hand, a fast-forward, an acceptance with
`after_accept = "keep"`, a checkout deleted from the file manager. `gc`
collects them in one pass over a repository:

```text
/worktree gc --dry-run      # list what would happen, change nothing
/worktree gc                # do it
```

The same operation is `querymt/worktree/gc` (`{"session_id":"<id>"}`, optional
`"dry_run":true`; the repository is the one of the session's working
directory), and `agent.worktrees().gc(dry_run)` in Rust and `await
agent.worktrees.gc(dry_run=False)` in Python (the repository of the agent's
configured working directory). The reply is a `WorktreeGcReport`
(typeshare type): the repository, `dry_run`, a list of entries and an optional
`note`. Each entry names the workspace and its branch, the lifecycle before and
after, an `action` (`removed`, `reconciled`, `refs_pruned` or `kept`), and
`retained_refs` or `pruned_refs`. A `kept` entry carries a `reason` and often a
`detail`. A native `/worktree gc` reply is durable (it survives a reload), and
the command is accepted from an archived session.

`gc` never decides on its own that work may be thrown away. It decides whether a
workspace is *finished*, then calls the same archive and removal steps as
`/worktree remove --archive`, under the same [removal rules](#removing-after-publishing)
and with the same activity lease. Whatever the removal refuses stays, with the
refusal as the reason. Collection holds no repository-wide lock: two collections
that run at once each skip what the other holds (`owner_active`).

```mermaid
flowchart TD
    A[record not removed] --> P{provisioning or removing?}
    P -- yes --> K1[kept: recovery_needed]
    P -- no --> M{checkout directory exists?}
    M -- no --> X[prune registration, mark removed: reconciled]
    M -- yes --> O{owner idle?}
    O -- no --> K2[kept: owner_active]
    O -- yes --> I{integrated, or no changes beyond baseline?}
    I -- no --> K3[kept: not_integrated]
    I -- yes --> R[archive + remove]
    R -- refused --> K4[kept: refusal code]
    R -- ok --> D[removed]
```

- **Integrated** means the latest retained result is on the source branch: its
  integration record (`refs/qmt/integrations/...`) is reachable from the branch,
  or merging the result into the branch would change nothing. The second test
  covers a merge or fast-forward you did by hand or with another tool. A result
  merged by hand whose changes were reverted on the branch afterwards is not
  integrated; one merged by QueryMT stays integrated after a revert, because its
  integration record is still reachable from the branch. The
  source checkout is found as for [merge](#merging-a-worktree): the checkout of
  the session the worktree was created from, otherwise its recorded source
  directory.
- **No changes beyond baseline** covers a workspace without a result whose
  checkout and branch still equal the baseline. An isolated session or fork that
  was never loaded or used counts as idle and untouched, so `gc` can remove it.
- **Owner idle** means the owning session is hosted on this node and has no
  running turn or queued input in the process that runs `gc`. A session open in
  another process counts as idle here; its checkout's activity lease protects
  it instead, and the removal keeps it (`owner_active`). An archived workspace,
  or one with no owner, needs no idle owner; a session or delegate that is
  starting in a workspace holds its activity lease, so the removal keeps it
  (`owner_active`).
- **Edits after the integrated result** (a later commit or uncommitted work)
  fail the removal rules and the workspace is kept
  (`unpreserved_content` or `unpreserved_commits`). An owned workspace was
  archived before the removal was asked, so it stays `archived`; the next
  collection retries the removal once the cause is gone.
- **Missing checkout.** When the directory was deleted by hand, `gc` prunes the
  Git registration and marks the record `removed` (`reconciled`). The branch and
  the retained refs stay, and the entry lists them in `retained_refs`.
  Interrupted provisioning or removal is not touched: `/worktree recover <id>`
  completes it.

Each workspace is collected through the profile whose storage root created its
checkout (the directory two levels above it, `<storage root>/<repository>/<id>`),
because only that root has the activity lease that protects a delegate working
in it. `/worktree gc` and `querymt/worktree/gc` route across the loaded
profiles that way. A workspace whose creating root no loaded profile has, such
as one nested under another profile's root or one left behind when a profile's
`storage_root` moved, cannot have its lease checked; it is kept as
`check_failed`, unchanged, until a profile on that root collects it. Only
the steps that need no lease still apply to it: `recovery_needed`, a missing
checkout (`reconciled`) and the expiry of refs of a `removed` workspace.

### Dry run

`--dry-run` takes the same path and stops before every change. It does not take
the activity lease, so it cannot see a session that holds a checkout from
another process: it can list such a workspace as `removed` while a real run
keeps it as `owner_active`. A real run can also differ when an owner starts
working in between. The reply's `note` says so. Run it first when a repository
holds many worktrees.

### Reason codes

A `kept` entry's `reason` is one of these. Most are the codes of the same name
in the [error codes](#error-codes) table, which carries the full explanation of
the removal refusals.

| Reason | Meaning |
| --- | --- |
| `recovery_needed` | Interrupted provisioning or removal; run `/worktree recover <id>` |
| `owner_not_local` | The owner session is not hosted on this node, or no longer exists |
| `owner_active` | The owner has a running turn or queued input, or a delegate or another process holds the checkout |
| `not_owner` | Ownership changed while the workspace was being collected |
| `not_integrated` | The latest retained result is not on the source branch, or there is no result and the workspace holds changes beyond its baseline |
| `workspace_not_archived` | An owned workspace is not archived |
| `unpreserved_content` | The checkout holds content no retained result preserves |
| `unpreserved_commits` | The branch holds commits no retained result preserves |
| `check_failed` | A check could not be completed (no source checkout found, an unreadable ref or object, a storage root with no usable service, a ref that moved); `detail` has the error and nothing was changed |
| `refused` | Any other refusal of the archive or removal, where `detail` starts with its code; or a missing checkout that could not be reconciled (its Git registration is locked with `git worktree lock` or could not be pruned, or the record changed meanwhile), where `detail` says which |

A refusal code outside the set above shows as `refused`, with the code in
`detail` (`<code>: <message>`).

### Expiry of retained refs

Removal keeps the branch `qmt/workspace/<id>` and the refs under `refs/qmt/`
(`baselines`, `results`, `integrations`) so a result can still be presented. A
later `gc` expires them for a `removed` workspace, once it was removed at least
`retain_refs_days` ago (default 30; `0` expires them at the next collection).
The setting is that of the profile that collects the workspace, not of the one
that created it: the collecting profile's own when it shares the creating
profile's storage root (the default root is shared), or when `/worktree gc` finds
no loaded profile with that root. A collection after an integration never expires
the refs of a workspace another root created. Give profiles that work on the same repository the same `retain_refs_days`;
otherwise refs can expire after the shortest of them.
A removed workspace is listed only when its refs expire (`refs_pruned`) or a
check fails (`kept` with `check_failed`). It is not listed when it has nothing
left to expire, when it was removed less than `retain_refs_days` ago, or when
its refs must stay. The refs stay while:

- any result of the workspace is not integrated;
- the branch holds commits that no result captured and the source branch does
  not contain (a workspace with no result and commits on its branch included);
- a checkout still has the branch checked out.

Only refs that were checked are deleted, by exact name and in one transaction
that fails if any of them moved since; a moved branch or source `HEAD` keeps the
refs and the entry is `check_failed`, not a failure of the collection. An
orphan ref under `refs/qmt/results/<id>/` that no result row names stays and is
not reported. The workspace record stays: it is history, and the session that
owned it still names it.

### Collection after an integration

With `[agent.workspace.gc] after_integration = true`, a successful integration
(`accept_delegation_result` or `/worktree merge`, including an `already_merged`
or `no_changes` outcome) runs a real collection of the repository afterwards.
The tool result gains one line, and the merge reply an optional `collection`
string:

```text
Collection: 2 removed, 0 reconciled, 1 refs pruned, 1 kept: 01a2b3 (owner_active).
```

- It skips the worktree of the current integration: that one is neither listed
  nor counted, and only `after_accept` or the merge follow-up decide what happens
  to it. A later `/worktree gc` collects it.
- Every *earlier* integrated worktree whose owner is idle is collected,
  including ones kept with `after_accept = "keep"`. A worktree you mean to
  continue with [`handoff_from`](#delegating-to-a-successor-handoff_from) must be
  continued before another result is accepted or merged.
- A workspace under another storage root than the profile's is counted as `kept`
  (`check_failed`) on the line and left for `/worktree gc`, which routes across
  profiles. When it is already `removed`, its refs are left for `/worktree gc`
  too, and it is not counted.
- A failed collection is reported on that line (`Collection failed: ...`) and
  never changes the integration outcome. With the setting off (the default) the
  line is absent.

## Reviewing and integrating results

Nothing is ever merged back automatically; `/worktree merge` is an explicit
request. Delegates publish their uncommitted
output automatically on completion; top-level workspaces publish explicitly
with `/worktree publish` or `querymt/worktree/publish`. Either way the
workspace — checkout path, managed branch, baseline, and a captured immutable
result — is retained exactly as it was, and the completion, failure,
cancellation, and summary output identify what was retained.

A retained result is **baseline-relative**. The workspace started from a
private baseline commit (which included the parent's working state at dispatch
for delegates); the captured result contains that baseline plus the
workspace's own work. Review reports the baseline-to-result changes without
consulting the live checkout:

- `baseline_commit` / `result_commit` and the retained `result_ref`
  (`refs/qmt/results/<workspace-id>/<result-id>`),
- `changed_paths` with change kinds (`added`, `modified`, `deleted`),
- `captured_head` — the checkout HEAD when the result was captured — and the
  `verification` state (`passed`, `failed`, `pending`, or `skipped`),
- live `live_head`/`dirty` state separately; later edits or commits never
  rewrite an existing result, and each new publication gets its own
  create-only ref.

You can also reproduce the delta with Git directly:

```sh
git diff --name-status "refs/qmt/baselines/<workspace-id>" \
                        "refs/qmt/results/<workspace-id>/<result-id>"
```

Example: a parent with uncommitted edits to `config.rs` dispatches an
isolated delegate that changes `auth.rs` and leaves `notes.md` untracked.
The baseline already contains the `config.rs` edit, so the baseline→result
review lists exactly `auth.rs` and `notes.md` — the delegate's delta — and
never reports the inherited `config.rs` change as delegate work. The same
applies to an explicit top-level publication, which reports only that
workspace's changes since its baseline.

!!! warning "Do not raw-merge a private branch from a dirty parent"
    When the baseline captured uncommitted parent edits, result responses set
    `baseline_includes_uncommitted_edits` and include an
    `integration_warning`. The managed branch points at (or beyond) that
    baseline, so `git merge <managed-branch>` (or cherry-picking its tip
    wholesale) can bring the parent's baseline edits along with the
    workspace's work. Integrate the delta deliberately instead:

    ```sh
    # Apply only the published delta onto your current branch:
    git diff "refs/qmt/baselines/<workspace-id>" \
             "refs/qmt/results/<workspace-id>/<result-id>" | git apply
    ```

    or, if the workspace produced real commits and the parent was clean,
    cherry-pick the commit range. If the parent was dirty, either commit the
    parent's state coherently first, or apply the baseline-relative patch as
    above. For a top-level worktree, [`/worktree merge`](#merging-a-worktree)
    does this for you. A clean worktree or a completed status never implies the
    result has been applied or accepted — review the delta and integrate it
    yourself.

## What isolation does not do

- **No sandbox confinement.** See the warning above — tools are not
  restricted to the workspace by the isolation feature.
- **No live switching.** An existing session's workspace is never switched
  in place. Creating a worktree through the command surface, forking, or
  delegating always yields a *new* session identity bound to a new checkout;
  the current conversation keeps its existing workspace.
- **No automatic integration of results.** Completed or failed delegates
  keep their edits in their own checkout for review; nothing is merged back
  automatically.

## Editor and external integrations

- **MCP roots must be verified before startup.** Implement
  `SessionMcpAttachmentSource::validate_workspace_roots` to validate all
  configured/request/attached servers and connected peers against the supplied
  effective cwd. The default rejects nonempty MCP configurations for managed
  sessions because arbitrary absolute arguments, HTTP servers, and connected
  peers may retain another root. Validated stdio servers launch in the checkout.
  Local sessions retain their existing MCP behavior.
- **Editor workspace-query bridges** (e.g. a language-query integration
  bound to the folder your editor has open) are disabled for workspace-bound
  sessions with an explicit diagnostic, instead of silently answering
  language queries from the original checkout.
- **Remote filesystems** are unsupported for isolated execution in this
  version: placement is validated before any Git administration runs, and
  requested isolation on a remote filesystem path fails before dispatch.
  Remote *model inference* with local filesystem execution is unaffected.

## See also

- [Slash Commands](slash-commands.md) — command discovery and format
- [Delegation](delegation.md) — multi-agent delegation
- [API Reference](api_reference.md) — session creation and fork requests
