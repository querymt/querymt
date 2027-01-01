# Changelog

## Unreleased

### Added

- **Audio attachments in ACP chat.** Compatible models receive WAV recordings
  in prompt order, including earlier recordings still in context after a
  model switch. A new recording stays in chat even if the selected model cannot
  hear it. Recordings remain available for explicit replay or transcription.
- **Opt-in speech service.** `[services.speech]` in the application configuration
  selects native transcription and an independent one-shot synthesis target.
  ACP clients can submit WAV recordings and request synthesis without a chat
  session. Transcription was tested with Izwi; HTTP transcription is not supported yet.
- **BREAKING (configuration):** serving `qmtcode` now reads `config.toml` from
  its configuration directory at startup. Only `[services]` is defined; the
  file is optional and separate from profile input.
- **BREAKING (ACP discovery):** hosted ACP stdio and WebSocket connections now
  list `querymt/services/list` and `querymt/services/call` in capabilities, even
  when the process has no service registrations. Unhosted agents are unchanged.
- **Session titles from a model of your choice.** `[services.session_title]` in
  `config.toml` names one provider and model that titles the sessions of all
  profiles: once after the first completed turn of a new session, and again with
  **Regenerate title** in the **Edit title** row of QueryMT Desktop. Off by
  default. Turning it on sends the beginning of every eligible session to that
  model, also from profiles that use local models. Titles you set yourself always
  win. Accounting records of title requests have `purpose: "compaction"` and the new
  optional field `service: "session_title"`, so earlier versions can still read
  the session; they count the cost as compaction.
- **`/worktree gc` shows a report card in QueryMT Desktop.** The reply is a headline
  with the number of worktrees per outcome (and a `dry run` mark), one collapsible
  section per outcome (removed, checkout missing, refs expired) and one per reason
  for the worktrees that were kept, each with the full workspace ID, the detail the
  agent gave and whether the worktree was archived on the way, and the note of the
  reply. Reports of more than 8 entries start collapsed. A reply the card cannot
  count (no list of entries, or an unknown action) stays JSON.
- **BREAKING (tool schema): keep a delegate's commits on acceptance and merge.**
  `accept_delegation_result` gains the optional `history` property (`"squash"`,
  the default, or `"commits"`), so the tool's input schema has three properties
  (two still required); clients and tests that pin the schema must be updated.
  With `"commits"`, each commit the delegate made after its baseline lands on
  the checkout's branch in order with its own message and author, then one
  commit for the uncommitted remainder, in one compare-and-swap reference
  transaction. A merge commit in the range is refused with
  `history_not_linear`. `pre-commit` runs once, `prepare-commit-msg` and
  `commit-msg` once per commit. A commit that changes nothing on the branch is
  skipped. On an unmoved commit baseline, with nothing left uncommitted, no
  commit skipped, no message hook run and `pre-commit` changing nothing, the
  branch is fast-forwarded
  onto the delegate's commits (no trailers; the reply says no commit was
  created). `/worktree merge --keep-commits`, `querymt/worktree/merge`
  `keepCommits`, the simple API and Python `merge(keep_commits=...)` do the same
  for a worktree; the merge reply gains the optional `commits` field (oldest
  first, the last equals `commit`; sent only for an integrated keep-commits
  merge). The `qmacp` manifest's `worktree merge` gains `keep_commits`. Squash
  behaviour is unchanged. Keeping commits again for a worktree that was
  already integrated replays them from its baseline and usually conflicts (the
  refusal changes nothing); use squash for that later integration. Rollback: the older schema has no `history`, so
  remove it from prompts and tool calls before downgrading.
- **Worktree collection: `/worktree gc`.** One command cleans up the worktrees
  of a repository that were integrated by hand, left behind by
  `after_accept = "keep"`, or whose checkout was deleted. It removes integrated
  or untouched worktrees with an idle owner under the usual removal rules,
  marks a worktree whose directory is gone as removed (`reconciled`), expires
  the retained refs and branch of long-removed worktrees, and lists everything
  else as `kept` with a reason code. `--dry-run` changes nothing. The same
  operation is `querymt/worktree/gc` (`session_id`, `dry_run`), the simple API
  `worktrees().gc(dry_run)` and Python `worktrees.gc(dry_run=False)`; the
  `qmacp` manifest gains `worktree gc`. New settings: `[agent.workspace.gc]`
  (and `[quorum.workspace.gc]`) `after_integration` (default `false`: collect
  after every acceptance or merge, skipping the worktree just integrated) and
  `retain_refs_days` (default 30, 0 to 3650; a value outside fails the load).
  The `querymt/worktree/merge` reply gains the optional string `collection`
  (the summary line, only with `after_integration`), and the acceptance result
  gains the same line. New typeshare types, for querymt-desktop to regenerate:
  `WorktreeGcReport`, `WorktreeGcEntry`, `WorktreeGcAction` and
  `WorktreeGcReason`. See `docs/docs/agent/worktrees.md`.
- **BREAKING (Rust API): delegates run their own hooks.** A `[[delegates]]`
  entry accepts `hooks`, with the keys and validation of `[agent.hooks]`; an
  invalid entry fails loading with an error naming the delegate. Every session
  of the delegate (shared, isolated or by `handoff_from`) runs them in its
  working directory. A delegate does not inherit `[agent.hooks]`, and one
  without `hooks` runs none, so existing configurations load and behave as
  before. `querymt/agents/add` refuses `hooks` with "`hooks` is only supported
  for configured delegates" (`RosterError::HooksUnsupported`), because hooks run
  commands on the host. `DelegateConfig` gains the field `hooks`, so a struct
  literal must set it; `RosterError` gains the variant `HooksUnsupported`;
  `MemberBuildSpec::hooks` is now read, and `querymt_agent_hooks::extension::
  member_factory` installs it.
- **llama.cpp provider: DFlash speculative decoding.** `speculative.type`
  accepts `dflash` and `dflash2` (and llama.cpp's `draft-dflash` and
  `draft-dflash2`) beside `mtp`. Both need `speculative.model`. `dflash` takes
  any DFlash-family draft of the target (plain DFlash, DFlash2, DSpark or
  LiliCorr: the draft's own head selects the driver); `dflash2` needs a DFlash2
  draft. A draft of another kind, or one that does not match the target, is
  refused with an error naming the type and the draft type found. `n_max`
  defaults to the draft's block size minus one and is clamped to it. A DFlash
  draft is a sidecar, so the memory fit is skipped. Recipes may set the types.
  Rollback: a build without this change rejects `type = "dflash"` and
  `"dflash2"`, so before running one, change the type back to `mtp` (or remove
  `speculative`) in provider configs and saved recipes, or select a compatible
  recipe; reverting the code alone does not restore these configurations.
- **llama.cpp provider: `speculative.probabilistic`.** With
  `probabilistic = true` (default `false`), a sampled request (`temperature > 0`)
  without a grammar or schema verifies its draft tokens by rejection sampling
  against the target's distribution after the configured sampler chain, instead
  of sample-and-match. Greedy requests and requests with a tool grammar or JSON
  schema keep verifying by match. Rollback: a build without this change rejects
  the `probabilistic` key, even as `false`; remove it from provider configs and
  saved recipes before running one.
- **Recipes on mesh peers.** A node offers the model recipes it can run to its
  peers in the provider catalog (a summary: title, status, variants, whether it
  is ready and fits on that node, support, the model it resolves to, the
  context window; never the recipe document). A peer's recipe is listed in the
  model picker under the node's name and can be picked when it is ready there;
  the serving node resolves `recipe:<id>[@<variant>]` itself, under the
  peer's grant and quota for the model the recipe resolves to. Nothing is
  downloaded, trusted or changed on a peer: a recipe that is not ready there
  reads "Not downloaded on <node>". In QueryMT Desktop a recipe, your own or a
  peer's, is one row with its variants as buttons. Old and new nodes interoperate (the catalog
  key is optional). See `docs/docs/core/recipes.md` and
  `docs/docs/agent/mesh.md`.
- **llama.cpp provider: `moe_cache_fit`.** `moe_cache_fit = true` (llama.cpp
  `--moe-cache-fit`) picks the MoE cache arguments from free device memory
  when the model loads: for a Mixture-of-Experts model larger than the GPU it
  moves the experts to RAM and chooses `moe_cache_mib`, a larger `n_ubatch`,
  the load mode (CUDA) and the thread counts. Configured options are kept,
  also when they equal llama.cpp's defaults. It runs before `fit`, also with
  `fit = false`, `n_gpu_layers` or a device placement, and leaves
  `fit_margin_mib` free. Default off. `moe_cache_fit = true` with
  `moe_cache_mib = 0` is rejected. Recipes may set it.
- **llama.cpp provider: `check_tensors` and `repack`.** `check_tensors`
  (`--check-tensors`) validates the tensor data while loading; `repack = false`
  (`--no-repack`) keeps CPU weights out of the repacked buffer types, so the
  MoE cache can cache their layers. Both apply to an MTP sidecar too and reload
  the model when changed.
- **`querymt_agent::acp::extension` (and `querymt_agent_acp::extension`)
  is a public path** (the module was crate-private). Its `factory()` builds the
  ACP extension that a composition root lists in `RootParts::leading` of
  `querymt-agent-delegation` (`RootParts` is `#[doc(hidden)]`; `leading` lists
  extensions ahead of the delegation extension: they start before it and stop
  after it).

### Changed

- **Appending a journal event writes less.** Appending an event to a session
  that already has events no longer rewrites the row that maps the session to
  its journal key, so each append modifies one row fewer and one index page
  less. Stored rows, events and ACP behaviour are unchanged. The example
  `wal_watch` (`cargo run -p querymt-agent-sqlite --example wal_watch
  --features test-support -- <sessions.db> --secs 60`) reads the `-wal` file
  read-only and prints commits, pages and KiB written, to measure write volume
  (see "Measuring write volume" in `docs/docs/agent/session-storage.md`).
- **BREAKING (consumers of `progress_recorded`): the journal is smaller.** The
  agent no longer stores a `progress_recorded` event or a progress entry for
  the start of a tool call ("Calling tool: ...") or for the receipt of a model
  response ("Received response ..."); the tool-call start event and the
  request-end event are the records of those facts. The event kind, the
  `ProgressKind` values and entries of other kinds stay, and older journals
  load, replay and export as before. `snapshot_start` and `snapshot_end` are
  now live-only: attached connections still receive them in production order,
  but they are not stored (undo and redo read the snapshot message parts, not
  these events). A session load stores a `provider_changed` event only when the
  provider, model, configuration or provider node differs from the session's
  most recent one (or it has none), instead of one per load. A run whose
  provider reports a context window announces it with `provider_changed` only
  when it differs from the window recorded in the session's most recent
  `provider_changed` (a run with the same window stores and emits none; a
  changed fit size or a switch that recorded another limit is announced on the
  next run; a rewind keeps `provider_changed` rows, because undo does not
  revert the model selection). A load no longer refreshes the stored context limit from the
  catalog. Repeated events in older journals replay as before. A client that read `progress_recorded` or
  the snapshot events from the journal must stop doing so; the load snapshot
  already sent no progress entries. `EventJournal` gains the default methods
  `last_provider_changed` and `append_selection` (which refuses unless the
  journal implements it).
- **BREAKING (ACP): a refusal ends a prompt with `refusal`.** It was `end_turn`.
  The declined turn, from its prompt on, is left out of later requests, because
  providers keep declining a conversation that holds one; sessions refused before
  this change recover on their next prompt. The transcript and undo keep the
  turn, and a note tells the model which files it changed. Refusals of OpenAI and
  Codex and blocked Gemini prompts are recognised too.
- **BREAKING (Rust and Python API): `chat()` returns what its own run ended
  with.** `Agent::chat` and `AgentSession::chat` return the text of the run's
  final reply, for remote sessions too, and the answer of a built-in command such
  as `/compact`. A run that did not complete (cancelled, declined, cut off, or
  stopped by a step, cost or token limit) is an error that downcasts to
  `events::RunOutcome`. `RunOutcome::Stopped` carries the stop type and reason,
  and `agent::utils::latest_assistant_message` is removed.
- **BREAKING: delegations and schedules see why a run ended.** A delegate whose
  reply the provider broke off is a failed delegation, with the reason. A
  scheduled run that was declined or broken off counts as failed for its
  schedule's failure limit and backoff; one that reached a limit does not.
- **Replies that did not finish are not acted on outside the agent loop either.**
  A reply the provider broke off is no longer accepted as a compaction or
  delegation summary. The CLI and prompt chains run no tool calls of a reply that
  was cut off, declined, broken off or failed. `ChatOutput` has
  `finished_normally`, `is_final_answer` and `is_failed` for this.
- **BREAKING (`querymt-agent-protocol-types`): `stop_reason_for_outcome` is
  removed.** Use `RunOutcome::from_run_completed` and `StopReason::from`.
- **BREAKING (`qmt-openai`): `parse_openai_sse_chunk` takes an
  `OpenAIChatStreamState`** instead of the map of tool states, which is its field
  `tool_calls`.
- **BREAKING (profile behavior): the `coder-team` profile is tuned for long
  unattended runs.** A new read-only `arbiter` delegate (the orchestrator's
  model, run by `handoff_from` in the reviewed worktree) rules on the decisions
  a review leaves open: it chooses among the reviewer's options and may amend
  `tasks.md`, and it escalates anything that changes a spec requirement, a
  `design.md` decision, a public API, a wire shape, user-visible error text or a
  test's assertion or name.
  The reviewer's verdict vocabulary is now `VERDICT: PASS` or `VERDICT: FAIL`
  with `NEEDS-CODER:` and `NEEDS-DECISION:` lines; `NEEDS-USER:` is gone, and
  only the arbiter's `ESCALATE` entries reach the user, in one `question` call
  per batch. Ledger entries carry `Decision: reviewer | arbiter | user` instead
  of `Contradicts ...: yes | no`, are about 150 words at most, and closed ones
  move to `deviations-archive.md`. The orchestrator now starts in `build` mode
  (read-only tool list, no `agent_mode` reminder), keeps its run state in its
  todos, reuses the worktree for rulings, and ends every run with a `STATUS:`
  line. Context thresholds drop to 25/30 (orchestrator), 15/25 (coder and
  reviewer) and 30/40 (arbiter), assuming 1M-token models; the orchestrator's
  prompt cache lives for an hour. The prompts tell the coder and the reviewer to
  edit with the edit tools instead of in-place `shell` edits. The reviewer reuses
  the coder's check results only for the same code, compared by Git tree id. A run
  in progress keeps the prompts of its sessions, and a worktree that is not merged
  yet belongs to the orchestrator session that delegated it: another session can
  neither continue nor accept it. Finish, merge or recover such work from the
  original session before you upgrade, then start a new orchestrator session for
  the rest of the change. The profile also sets
  `[agent.workspace.gc] after_integration = true`: each acceptance or merge
  removes the earlier integrated worktrees whose owner is idle, so the
  orchestrator continues a merged worktree with `handoff_from` before accepting
  another result, and passes `history = "commits"` when the coder's commits must stay
  separate (squash for a worktree it already accepted once). Rollback: revert
  the profile files.
- **The `coder-team` reviewer no longer depends on CodeRabbit.** It always reads
  the whole diff itself, and runs CodeRabbit on top only when the `coderabbit`
  CLI is installed and logged in; a skipped or failed run does not fail the
  review. `QMT_CODERABBIT=off` turns it off. The coder's and the reviewer's
  prompts now list the installed shell tools and name `ast-grep` only when it is
  installed. A copy of the profile that points at the shipped
  `coder_team_reviewer.md` must declare the variable for its reviewer:
  `vars = { coderabbit = { env = "QMT_CODERABBIT", default = "auto" } }`.
- **BREAKING (tools): `search_text` and `glob` refuse the filesystem root.** A
  call whose `path` resolves to `/` (or a drive root) fails with an error that
  says to omit `path` or name a narrower directory, because it walks the whole
  disk. This holds for every profile. Any other directory, the home directory
  included, still works, and so does `/` when it is the working directory.
- **BREAKING (hooks): the `stop` hook input carries `last_assistant_message`.**
  The `stop.command.input` gains the required string field
  `last_assistant_message`: the text of the reply that ended the turn (its text
  parts in order, without reasoning or tool calls), or `""` when the reply has
  no text. It is present for `stop_reason` `EndTurn` and `ModelTokenLimit`. A
  hook that validates its input strictly against the old schema must accept the
  field. Only command hooks can read it: MCP handlers do not support `stop`. In Rust,
  `StopRequest` (`querymt-agent-kernel`) gains the field, so a struct literal
  must set it. The committed schema fixture is regenerated.
- **BREAKING (provider behavior): media requests use speculative decoding.**
  A llama.cpp request with images or audio used to skip `speculative` with a
  warning ("MTP is disabled for multimodal requests"); it now runs the
  configured speculative decoding in a context pair of its own, which is not
  kept, so the next request starts from an empty cache. The automatic fit
  measures a text request; a media request also allocates a draft context with
  `n_ubatch = n_batch`, which the fit does not reserve, so with little device
  headroom it can fail to create its pair even though text requests work. Leave
  headroom with `fit_margin_mib`.
- **BREAKING (Rust API of `qmt-llama-cpp`): `SpeculativeType` and
  `SpeculativeConfig`.** `SpeculativeType` gains `Dflash` and `Dflash2`, so an
  exhaustive `match` must handle them, and `SpeculativeConfig` gains the field
  `probabilistic`, so a struct literal must set it. The crate now builds against
  llama.cpp b13568 (`llama-cpp-2` branch `chore/b13568`).
- **BREAKING (ACP): `recipe_local_only` is removed.** Selecting a recipe model
  on another node no longer fails with `error = "recipe_local_only"`; it is
  checked on that node and fails with `recipe_unknown`, `recipe_variant_unknown`,
  `recipe_not_supported` or `recipe_not_downloaded`, with `node` (and
  `node_label`) in the data. A client that matched `recipe_local_only` to
  explain that recipes only work on this node must handle these codes instead.
- **BREAKING (mesh): profile options apply to the profile's own model only.** A
  node that serves a model to a peer used to put its profile's options (for
  example `max_tokens`, `n_ctx`, `system`, `base_url`) under every request, for
  any shared model. They now apply only when the peer asks for the profile's own
  provider and model, as for local sessions. To keep an option for other shared
  models, set it in the provider's own configuration.
- **BREAKING (provider behavior): MTP fit.** The llama.cpp provider's layer fit
  now measures a bundled-MTP draft linked to its target context, as generation
  creates it, and counts compute buffers the two can share once. A fitted
  context size with `speculative = { type = "mtp" }` can therefore be larger
  than before (about one draft compute buffer). To get the old estimate, raise
  `fit_margin_mib` by that amount.
- **BREAKING (catalog): 13 recipes need `moe_cache_fit`.** The Unsloth recipes
  for GLM-5.3-Flash (4), DeepSeek-V4-Flash-0731 (4) and Qwen3.8 Flash Next (5)
  set `moe_cache_fit = true`. QueryMT 1.0.0 and 1.1.0 do not know the option,
  report these recipes as invalid ("recipes cannot set this option") and stop
  listing them after their next catalog refresh; update QueryMT to use them.
  A recipe saved with `moe_cache_fit` (`<config_dir>/recipes/<id>.toml`) is
  skipped as invalid by those versions, and the catalog recipe with the same
  id is used in its place; remove the `moe_cache_fit` line from the saved file
  to keep using it there.
- **llama.cpp provider: a dropped stream stops the prompt batch.** When the
  consumer of a streaming request goes away, the batch being processed is now
  stopped too, instead of only the next one, on the backends that poll
  llama.cpp's abort callback (CPU and Metal). What the stopped batch had
  processed is removed from the kept context; a context that cannot remove it
  (recurrent or hybrid memory) drops its kept state, so the next request
  processes its whole prompt.
- **llama.cpp provider: MTP checks.** The draft and target are compared on the
  width of the hidden state the MTP head reads (`n_embd_nextn`), no longer on
  the output embedding width, which differs for hyper-connection models
  (Qwen4, DeepSeek-V4) since llama.cpp `b13465`. An MTP sidecar
  (`speculative.model`) is loaded with its MTP layers, as llama.cpp does;
  NemoChonk refuses an MTP-only file without them.
- **llama.cpp provider: Mistral reasoning and tool calls.** A model whose chat
  template writes `[THINK]…[/THINK]` (NemoChonk, Magistral, Ministral 3
  Reasoning) now has its reasoning reported apart from the answer; before, the
  markers were control tokens that decoded to nothing and the reasoning ran
  into the answer. `[TOOL_CALLS]` and `[ARGS]` are kept the same way, so tool
  calls of these models are parsed instead of being returned as text, and a
  tool call also ends an unclosed reasoning block, as in llama.cpp. NemoChonk
  takes the reasoning efforts `low`, `high` and `max` (`medium` is sent as
  `high`); it has no setting that turns reasoning off.
- **llama.cpp provider: chat templates keep JSON key order.** Templates render
  objects with their keys in the order given, as Python's Jinja does, instead
  of sorted. Tool definitions reach the model as the template writes them, and
  a replayed tool call has its arguments in the order the model generated
  them, so key order no longer makes the replayed call differ from the
  generated one and miss the prompt cache there. The rendered prompt of every
  model with tools changes once.
- **Dependencies.** `llama-cpp-2` moves to branch `chore/b13465` (vendored
  llama.cpp `b13465`, which adds Mistral NemoChonk Nano and Flash with built-in
  MTP).
- **BREAKING (log targets): the kernel logs under `querymt_agent_kernel`.** The
  package `querymt-agent-runtime` is `querymt-agent-kernel` (lib
  `querymt_agent_kernel`), so the log and tracing targets of the code that stays
  in it start with `querymt_agent_kernel::` and not `querymt_agent_runtime::`
  (for example `querymt_agent_kernel::agent::session_actor`). A bare
  `querymt_agent=debug` filter still matches them; a filter written against
  `querymt_agent_runtime` no longer does.
- **BREAKING (builds without `oauth`): every build uses stored OAuth
  credentials; `oauth` on `querymt-agent` selects the login flows of the
  providers package (task 9.7).** The kernel's `oauth` feature is removed. A
  build without `oauth` now uses and refreshes a stored OAuth token for a
  provider (a stored but broken login fails the session with
  `CredentialRefresh` instead of falling back to the API key), and uses stored
  credentials for an OAuth HTTP MCP server; a server without stored credentials
  is skipped and reported as needing login, where the whole MCP state of the
  session failed. Logging in is the providers package's: without its `oauth`
  feature it answers "OAuth support is not enabled in this build". The
  `anthropic-auth`, `openai-auth` and `kimi-auth` crates are now in every build,
  `querymt-agent-py` and `querymt-mobile-ffi` included.
- **A composition without the composition root reports `transport.websocket`
  false in `querymt/capabilities`,** where it used to follow the kernel's `api`
  feature. A root built by `querymt-agent` reports true with its `api` feature
  and false without, as before (the wire answer of every runtime a root build
  composes is unchanged).
- **BREAKING (Cargo feature): `querymt-agent-kernel` has only `test-support`.**
  `oauth`, `plugin-loaders` and `api` are removed (`remote` was removed with the
  mesh). A dependency on the kernel drops these features from its line. OAuth
  credential use is always on (see the `oauth` entry). `plugin-loaders` only
  forwarded `querymt/dynamic-plugins`; name that, or
  `querymt-agent/plugin-loaders`. `api` only set the `websocket` flag, which the
  composition root sets now. `plugin-loaders` had no `cfg` site in the kernel: no
  code changes with its removal.
- **BREAKING (Rust API): the package `querymt-agent-runtime` is
  `querymt-agent-kernel`.** `querymt_agent_runtime::` is removed.
  `querymt_agent::` is the one path for consumers and keeps its module layout;
  packages below the composition root name `querymt_agent_kernel::` for kernel
  items and the home package for an item that moved (`querymt_agent_config`,
  `querymt_agent_core`, `querymt_agent_services`, `querymt_agent_knowledge`, the
  feature packages).
- **BREAKING (Rust API, `querymt-agent-kernel`): the kernel no longer
  re-exports the config, template, tools, worktree and knowledge modules.** Use
  the home package:
  `config` and `template` are `querymt_agent_config::{config, template}`;
  `tools` and `worktree` (with the `tools::builtins` glob) are
  `querymt_agent_services::{tools, worktree}`, except that
  `tools::builtins::builtin_tool_names` is
  `querymt_agent_config::config::builtin_tool_names` and
  `tools::builtins::all_builtin_tools` is not in the services package: it is
  `querymt_agent_kernel::agent::builtin_tools::all_builtin_tools`;
  `knowledge` is `querymt_agent_core::knowledge` (with
  `querymt_agent_core::knowledge::text_processing`) and `querymt_agent_knowledge`
  (as `repository`); `knowledge::sqlite` (it existed only under `test-support`)
  is `querymt_agent_sqlite::knowledge::sqlite`; the test-support re-exports
  `worktree::test_support` and `worktree::repo_workspace` (they existed only
  under `test-support`) are `querymt_agent_services::worktree::test_support` and
  `querymt_agent_sqlite::repo_workspace`. The kernel's `agent::SnapshotPolicy`
  and `agent::core::SnapshotPolicy` are removed: use
  `querymt_agent_core::config::execution::SnapshotPolicy`;
  `agent::mcp::validate_mcp_server` is
  `querymt_agent_core::config::mcp::validate_mcp_server`; and
  `agent::builtin_tools::builtin_tool_names` is
  `querymt_agent_config::config::builtin_tool_names`. Three `querymt_agent::`
  paths went with them: `agent::core::SnapshotPolicy` (use
  `querymt_agent::agent::SnapshotPolicy`), `agent::mcp::validate_mcp_server`
  (use `querymt_agent::config::validate_mcp_server`) and
  `agent::builtin_tools::builtin_tool_names` (use
  `querymt_agent::tools::builtins::builtin_tool_names`). Every other
  `querymt_agent::` path is unchanged apart from `simple`.
- **BREAKING (Rust API, `querymt-agent`): `querymt_agent::simple` is removed**
  (it was a `#[doc(hidden)]` alias of `querymt_agent::api`; use
  `querymt_agent::api`).
- **BREAKING (Rust API, `querymt-agent-runtime`): the API, the profile
  catalog, the plugins and the knowledge host are the composition root's
  (task 9.6).** Removed from `querymt_agent_runtime`: the module `api`
  (`AgentSession`, `AgentSessions`, the callbacks and the session list types are
  at `querymt_agent::api` and `querymt_agent::api::sessions`, as before; the
  ACP listing code, `SessionMeta` and `ACP_GLOBAL_PAGE_SIZE` are in
  `querymt_agent_kernel::session::acp_listing`, and
  `AgentSessions::{list_for_acp_with_runtime, list_for_acp_from_view_store}`
  stay at their path as thin wrappers); `knowledge::host`
  (`querymt_agent::knowledge::host` keeps `default_config_dir` and
  `registry_from_settings`); the catalog types `ProfileCatalog`,
  `ProfileDocument`, `ProfileProviderMode` and `ProfileProviderRequirement`
  from `profile_host` (`querymt_agent::profile_host` shows them with the rest
  of its names); the module `plugin_update` (`querymt_agent::plugin_update`
  under `plugin-loaders`); `LocalModels::models_or_refresh` (the delegate-model
  check calls `querymt_agent_providers::models_or_enumerate_local`). New and
  `#[doc(hidden)] pub` in the kernel: `AgentRuntime::delete_session_owned` and
  `agent::handle::utils::error_message_of`. The log target of "repository
  knowledge delivery skipped" is now `querymt_agent_knowledge::delivery`.
- **BREAKING (log targets): the configuration logs under
  `querymt_agent_config`.** The quorum deprecation notice, the dotagents tool
  warning and the template warning moved from `querymt_agent_runtime::config`
  and `querymt_agent_runtime::template` to `querymt_agent_config::config` and
  `querymt_agent_config::template`. A bare `querymt_agent=debug` filter still
  matches them; a filter written against `querymt_agent_runtime::config` no
  longer does.
- **BREAKING (Rust API, `querymt-agent-runtime`): the configuration is the
  package `querymt-agent-config` (task 9.4).** `config/` and `template.rs` moved
  to `querymt_agent_config::{config, template}`; only `querymt_agent::{config,
  template}` re-export them, and the kernel paths are gone (see the entry on the
  kernel's removed re-exports). `SnapshotPolicy` and `validate_mcp_server` are
  defined in `querymt_agent_core::config` and `builtin_tool_names` in
  `querymt_agent_config::config`; the kernel paths of the three are gone too.
  `Permissions::unmatched` is removed (it had no caller outside the runtime).
- **BREAKING (Rust API, `querymt-agent-runtime`): the ACP package is
  `querymt-agent-acp` (task 9.3).** `querymt_agent_runtime::acp::{shared,
  delivery, stdio, shutdown, transport, plans, extension}`, `AcpServer`,
  `AcpTransport`, `AcpSessionLoadOutcome`, `load_session_with_replay`,
  `serve_stdio` and `querymt_agent_runtime::control::elicitation_recovery`
  are in `querymt_agent_acp` (`elicitation_recovery` at its root). The kernel
  keeps `querymt_agent_kernel::acp::{protocol, client_bridge, cwd,
  trace_context}`. `querymt_agent::acp` paths are unchanged (the façade
  re-exports both), as is `querymt_agent::control::elicitation_recovery`. The
  log target of the moved code starts with `querymt_agent_acp`, so a
  `querymt_agent=debug` filter still matches it and a filter on
  `querymt_agent_runtime::acp::<module>` does not. For the package, nine
  kernel items are `pub`: `NotificationForwardingState` (with `record_result`
  and `take_flush_result`), `AgentRuntime::{session_config_options,
  bound_session_handle, persisted_session_title, owned_session_ref}`,
  `SessionConfigProjection::options` and
  `agent::handle::ext_methods::session_delivery_barrier`; `MethodScope` is
  exhaustive when `test-support` is on.
- **BREAKING (Rust API, `querymt-agent-runtime` and below): the ACP boundary is
  prepared (task 9.2).** The `MESSAGE_ID_META_KEY` path
  `acp::delivery::MESSAGE_ID_META_KEY` and `acp::delivery::with_message_id` are
  removed; both are in `querymt_agent_core::meta`, with
  `QUERYMT_META_NAMESPACE` (the `pub use` in `acp::shared` is gone). The four
  `Mesh*Notification` payloads are in `querymt_agent_protocol_types` (module
  `mesh_notifications`); `ModelsChangedNotification` and
  `MODELS_CHANGED_REASON_REFRESH_COMPLETED` are in `querymt_agent_providers`;
  `SessionPlansChangedNotification` and `announce_session_plans` are in
  `acp::plans`. `subagent_update_from_snapshot`, `delegate_tool_call_update`,
  `pending_delegation_stage`, `delegation_stage_update` and
  `SUBAGENT_STAGE_META_KEY` are in `querymt_agent_core::replay`.
- **The ACP extension is installed by the composition root.** A runtime built
  without the root's extension list (for example a bare `TestAgent`) answers
  method-not-found for `querymt/elicitation/listPendingSessions` and
  `querymt/elicitation/attachSession` and reports no `elicitation_recovery`; the listed
  and the served methods stay in step. A member no longer lists the two
  methods, the three recovery notifications or `elicitation_recovery`:
  the dispatcher calls the connection's own runtime, never a member. The wire
  answers of a root are unchanged.
- **`load_session` reports the workspace of a session hosted by a profile
  runtime** (Rust API `Agent::load_session` and `AgentSessions::{load,
  load_with_snapshot}`, and the Python `load_session`), as session creation
  already did; before, a later load of an isolated session of a profile
  reported none when the connection's root had no workspace service.
- **BREAKING (Rust API, `querymt-agent-runtime`): the built-in middleware are
  the package `querymt-agent-middleware` (task 8.8).** These types and
  modules leave `querymt_agent_runtime::middleware`: `ContextConfig`,
  `ContextMiddleware`, `LimitsConfig`, `LimitsMiddleware`, `AgentModeMiddleware`,
  `MiddlewarePresets`, `OutputLimitConfig`, `OutputLimitRecoveryFactory`,
  `OutputLimitRecoveryMiddleware`, `DedupCheckFactory`, `DedupCheckMiddleware`,
  `DuplicateWarning`, `FunctionLocation`, `SimilarMatch`, `ParallelEditGuard`,
  `ParallelEditGuardFactory`, `ParallelEditMode`, and the modules `builtin`,
  `dedup_check` and `output_limit`; they are at the root of
  `querymt_agent_middleware` (`builtin` is private there; its `member_factory`
  and `middleware_table` are public at the root). The trait, driver, state, factory and assembly
  types stay in `querymt_agent_kernel::middleware`. The `querymt-agent`
  crate keeps one `querymt_agent::middleware` path with both (and
  `querymt_agent::prelude::{ContextConfig, LimitsConfig, MiddlewarePresets}`).
  The helpers `AgentConfigBuilder::{with_limits, with_context_management,
  with_agent_mode_middleware}` are on the trait
  `querymt_agent_middleware::MiddlewareBuilderExt` (import it to call them).
  The fixtures `querymt_agent_delegation::root_fixtures::root_over_with_extensions`
  and `member::build_member_for_tests` (test-support) take the middleware table
  and member installer as parameters.
- **BREAKING (log targets): the built-in middleware log under
  `querymt_agent_middleware`.** A bare `querymt_agent=debug` filter still
  matches them; a filter written against `querymt_agent_runtime::middleware`
  for a moved middleware no longer does.
- **BREAKING (Rust API, `querymt-agent-runtime`): the built-in middleware are
  assembled from a table the composition root passes in (task 8.8).**
  `querymt_agent_runtime::middleware::MIDDLEWARE_REGISTRY` is removed.
  `MiddlewareRegistry` is now the table: `MiddlewareRegistry::empty()` has no
  named factory and no default driver, `register` adds a named factory and
  `register_default(entry_type, driver_name, condition, build)` a default
  driver; `build_from_entries` takes the table as a fourth parameter. The
  table of the built-in middleware is
  `querymt_agent_middleware::middleware_table()`; `AgentBuilder::build` builds
  it once and gives it to the root (`RootParts::middleware_table`) and to the
  members (`querymt_agent_middleware::member_factory`, listed with the other
  extensions).
  A runtime built with an empty table adds no default driver and fails every
  `[[middleware]]` entry with `unknown middleware type: <name>`. The members'
  middleware installer is now listed by the composition root (it was the
  runtime's own first installer), so it runs after the repository-knowledge
  installer. `KernelContext::create_driver` no longer adds a step limit of
  its own: the table's step-limit driver (`MiddlewareRegistry::register_step_limit`,
  `KernelContext::with_step_limit`), built from `max_steps`, is the first driver
  of the chain. `build_root` (so `AgentBuilder::build`) refuses a root whose
  `max_steps` is set while no driver of the chain reports a step limit, with
  the text `max_steps is set to <n> but no driver in the middleware chain
  enforces a step limit`; a runtime built with `AgentRuntime::from_config`
  or `from_config_with` in that case is not refused and logs one warning.
- **BREAKING (Rust API, `querymt-agent-runtime`): the auth, models and recipes
  extensions leave the runtime (`querymt-agent-providers`).**
  `querymt_agent_runtime::auth::OAuthKeyResolver` is removed from the public
  API: the type is now crate-private; there is no replacement.
  They moved to the package `querymt-agent-providers` (`crates/agent-providers`,
  features `oauth` and `plugin-loaders`, which `querymt-agent` forwards), and the
  runtime no longer depends on `querymt-recipes`. Moved paths:
  `querymt_agent_runtime::{auth, model_inventory, model_registry}` are
  `querymt_agent_providers::{auth, model_inventory, model_registry}`
  (`querymt_agent::{auth, model_inventory, model_registry}` keep their paths),
  `session::recipes` is `querymt_agent_providers::recipes`,
  `agent::handle::ext_providers::extensions()` is
  `querymt_agent_providers::extensions()` (the composition root lists it), and
  the `ext_auth`, `ext_models`, `ext_recipes` and `recipe_downloads` files are
  crate-private to the package. `AgentRuntime::model_inventory()` and
  `AgentRuntime::oauth_service()` are removed: `ModelInventory::of(&runtime)`
  replaces the first; the OAuth service belongs to the auth extension and is
  reached through the `querymt/auth/*` methods. Log and tracing
  targets of these modules start with `querymt_agent_providers::`; a filter
  written against `querymt_agent_runtime::model_inventory` (or `::auth`,
  `::session::recipes`) no longer matches them, a bare `querymt_agent=debug`
  filter still does. New kernel API: `SessionProvider::provider_resolver` is
  public and `SessionProvider::catalog_listing_config` is new (both for the
  package).
- **BREAKING (Rust API, log targets): the worktree extension is the package
  `querymt-agent-worktree`.** `ext_methods::Worktree` and
  `Worktree::create_worktree_session` are
  `querymt_agent_worktree::WorktreeExtension` (the composition root lists it:
  `querymt_agent::extensions()`; a runtime built without it answers every
  `/worktree` prompt with `workspace_service_unavailable` as a transient reply
  and lists no `querymt/worktree/*` method, and a runtime built without it
  allows restricted cold resume, which a runtime with a workspace service
  refused before). `default_extensions` no longer lists it. Log targets of the worktree
  commands are `querymt_agent_worktree`, not
  `querymt_agent_runtime::agent::handle::ext_worktree_ops`. New kernel API:
  the `BuiltinCommandHandler` port (`PortsMut::builtin_command`, one handler
  per built-in, `/compact` stays in the kernel) and `AgentRuntime::{session_host,
  creation_host, hosting_config, session_has_actor, materialize_new_session,
  is_remote_session}` with `SessionHost`.
- **BREAKING (Rust API, `querymt-agent-runtime`): the workspace service is the
  worktree extension's, not the kernel configuration's (task 8.11).**
  `AgentConfigBuilder::with_workspace_service` is removed, with five more
  public kernel items: `AgentConfigBuilder::{workspace_present,
  workspace_service}`, the field and the getter `KernelContext::workspace_service`,
  and `SessionToolsCx::has_workspace_service`. The service is given to the
  extension: `WorktreeExtension::factory(service)` (it takes an
  `Option<Arc<WorkspaceService>>`), and the composition root offers
  `querymt_agent::extensions_with_workspace(service)` and
  `querymt_agent::local_handle_with_workspace(config, first, service)` next to
  `extensions()` and `local_handle_with_extensions`. `WorktreeExtension::service_of(&AgentRuntime)`
  reads the service back. A runtime composed without the worktree extension
  holds no service: it does not advertise `/worktree`, and delegation refuses
  an isolated delegation to it.
- **BREAKING (Rust API): the closure of `AgentBuilder::middleware` takes a
  `&FactoryCx`, not the agent's handle.** `FactoryCx`
  (`querymt_agent::middleware::FactoryCx`) gives `event_sink()`,
  `tool_registry()` and `execution_policy()` of the agent being built. The
  closure runs while the runtime is assembled, before any handle exists, so a
  closure that ignores its argument (`|_agent| ..`) compiles as before, and one
  that read the handle (`agent.event_sink()`) reads `cx.event_sink()`.
- **BREAKING (Rust API): `MiddlewareFactory::create` takes a `&FactoryCx`, not
  the agent configuration.** The second parameter of
  `querymt_agent::middleware::MiddlewareFactory::create` was `&AgentConfig`
  (the type that is `KernelContext` now); it is `cx: &FactoryCx<'_>`, which
  gives `event_sink()`, `tool_registry()` and `execution_policy()` of the
  agent being built, as for the closure of `AgentBuilder::middleware`. Code
  that calls `create` itself passes `&FactoryCx::of(&config)`. A factory that
  read another field of the configuration is given that value when it is
  constructed.
- **What a finished tool call sets off is asked of the tool, not matched by
  name.** A tool named `apply_patch` that is not a built-in (an MCP or
  provider tool) no longer records a file artifact (`ArtifactRecorded`); no
  built-in of that name exists. A tool named `delegate` that is not the
  built-in no longer starts a delegation: only the built-in `delegate` tool
  of a runtime with delegation does. `write_file` records its artifact as
  before. Known limit: the tool is found by the call's name, so under
  `ToolPolicy::ProviderOnly` an MCP or provider tool named `write_file` or
  `delegate` in a runtime that has that built-in still gets the built-in's
  effect (a file artifact, a delegation).
- **BREAKING (mesh wire): session messages have new ids; all nodes of a mesh
  must run a build with the same session messages.** Every message a node
  sends to a session on another node is now a wire message with the id
  `querymt::session::<Name>` (was `querymt::<Name>`; `SubmitSessionInput` is
  `SubmitInput`, `SubscribeEvents`/`UnsubscribeEvents` are
  `Subscribe`/`Unsubscribe`) that names its session. An event subscription
  must carry a direct reference to the subscriber's relay: the name-only form
  and `after_source_seq` are gone. A node answers a message of the other form
  with "unknown message" and runs nothing; the attaching node reports the
  incompatible-build error `RemoteNodeUpgradeRequired` (ACP code `-32603`,
  `data.category = "remote_upgrade_required"`, `data.node` the node to
  upgrade), does not retry it and keeps its attachment. The wire error of
  session replies renames `AgentError::RecipeRejected` to
  `AgentError::ModelSelectionRejected`, with the same ACP mapping. Upgrade all
  nodes together. The kernel's session messages (`agent::messages`) no longer
  implement `Serialize`/`Deserialize` and lose `ForSession`, the `pass` fields
  and `SubscribeEvents`/`UnsubscribeEvents`/`VerifyAttachment`;
  `SessionActorRef::subscribe_events` (by relay name) is removed.
- **BREAKING (Rust API): `LocalAgentHandle` is renamed `AgentRuntime`.** The
  type that was at `querymt_agent_runtime::agent::handle` is at
  `querymt_agent_kernel::agent::handle` (and its re-exports); the rename
  itself changes only the name and the path; other entries of this release
  list the other changes to the type's methods (mesh traits, `from_config`,
  `schedules()`). Entries of this changelog that name `LocalAgentHandle` refer
  to the same type under its old name.
- **BREAKING (Rust API): `AgentConfig` is renamed `KernelContext`.**
  `querymt_agent::AgentConfig` and `querymt_agent::agent::AgentConfig` are
  `querymt_agent::KernelContext` and `querymt_agent::agent::KernelContext`
  (the module `agent::agent_config` keeps its name). `AgentConfigBuilder`
  keeps its name and its place in the prelude; `build()` returns the
  renamed type. Entries of this changelog that name `AgentConfig` refer to
  the same type under its old name.
- **BREAKING (Rust API): `AgentRuntime::from_config` builds the kernel alone;
  `querymt_agent::local_handle` builds the runtime with this build's
  features.** Code that called `LocalAgentHandle::from_config` compiles after
  the rename and gets a runtime without these features; nothing fails at build
  time. Use `querymt_agent::local_handle` or `AgentBuilder`.
  `AgentRuntime::from_config(config)` (it was `LocalAgentHandle::from_config`,
  whose runtime had its features built in) installs only the kernel's own
  extensions, and `from_config_with(config, extensions)` adds the listed ones.
  Such a runtime has no worktree, providers (auth, models, recipes), mesh,
  skills, scheduler, hooks, delegation or ACP extension; the entries of each
  feature say what it does without it. It has none of the composition root's
  own extensions either: repository knowledge delivery, the profile methods
  (`querymt/profiles` and the delegate-model methods) and
  `querymt/updatePlugins`. `querymt_agent::local_handle(config)` gives the
  runtime composed with this build's extensions (`querymt_agent::extensions()`
  and the composition root's own), installed and not started. Call
  `start_extensions()` on the `Arc<AgentRuntime>` to start them; `shutdown`
  stops them. Until then the models list has no model of a registered model
  source (such as the mesh's peers) and no catalog-change notification is sent,
  the worktree tools are not bound to the runtime, and the mesh always answers
  peers' delegate-model requests with an error (for
  `querymt/session/setDelegateModel`, 'profiles are not configured', even when
  they are). Without the start, the scheduler starts on its first request. It
  has no hooks, no skills extension and no delegation. The hooks
  extension (`querymt_agent::hooks::extension::factory`) and the skills
  extension (`querymt_agent::skills::extension::factory`) are given as `first`
  to `local_handle_with_extensions(config, first)`. A runtime with delegation
  is built only with `AgentBuilder::build`, which composes the whole root:
  hooks, delegation, and the skills when configured.
  `local_handle_with_schedules` and `local_handle_with_workspace` are the other
  variants.
- **BREAKING (Rust API, feature `remote`): the mesh methods of `AgentRuntime`
  and `SessionProvider` are methods of traits of the mesh package; import the
  trait to call them.** `mesh`, `set_mesh`, `clear_mesh`,
  `set_mesh_fallback`, `ensure_mesh_published`, `publish_mesh_scope`,
  `set_mesh_identity_file`, `join_mesh_invite`, `leave_mesh_scope`,
  `mark_cached_remote_node_unreachable`, `get_cached_remote_node`,
  `is_remote_node_temporarily_unreachable` and the associated functions
  `remote_node_info_timeout`, `remote_node_lookup_parallelism`,
  `remote_node_cache_ttl`, `should_skip_stale_dht_record` and
  `stale_lan_probe_ttl` are in `querymt_agent::agent::remote::RemoteMeshExt`,
  and the public field `remote_node_cache` is its method
  `remote_node_cache()`. `list_remote_nodes` is in `RemoteNodesExt`;
  `find_node_manager`, `list_remote_sessions`, `create_remote_session`,
  `create_remote_session_with_profile`, `fork_remote_session`,
  `attach_remote_session`, `resume_remote_session`, `create_remote_schedule`,
  `list_remote_schedules`, `pause_remote_schedule`, `resume_remote_schedule`,
  `trigger_remote_schedule` and `delete_remote_schedule` are in
  `RemoteSessionsExt`;
  `SessionProvider::{with_mesh, set_mesh, set_mesh_fallback, with_mesh_fallback}`
  are in `SessionProviderMeshExt` (all in the same module). Add
  `use querymt_agent::agent::remote::RemoteMeshExt as _;` (and the others you
  call).
- **BREAKING (Rust API): `SendAgent::as_any` is replaced by
  `SendAgent::local`.** It answers `Option<&AgentRuntime>` (`None` by default);
  callers that downcast `as_any()` to the handle call `local()` instead. The
  trait no longer requires `Any`.
- **BREAKING (Rust API): methods of `AgentRuntime` that belong to a feature are
  removed or moved.** `AgentRuntime::invalidate_model_cache` is removed (it had
  no caller; call `invalidate_all().await` on `ModelInventory::of(&runtime)`).
  `AgentRuntime::handle_ext_method` is no longer public: send the request
  through `SendAgent::ext_method` (the same router call).
  `AgentRuntime::history_epoch_of(session_id, source)` is
  `HistorySource::epoch_of(&source, session_id)`.
  `AgentRuntime::create_worktree_session(request)` is
  `querymt_agent_worktree::WorktreeExtension::create_worktree_session(&runtime, request)`.
  `AgentRuntime::owner_profiles`, `owner_delegate_models`,
  `owner_set_delegate_model` and `handle_ext_session_runtime_state` are no
  longer public (the router serves them: `querymt/session/runtimeState`,
  `querymt/session/delegateModels`, `querymt/session/setDelegateModel`,
  `querymt/profiles`), and `AgentRuntime::session_delivery_barrier` is no longer
  public.
- **BREAKING (Rust API): the profile host has no mesh setters.**
  `ProfileRuntimeHost::set_mesh_handle` and `ProfileRuntimeHost::set_mesh` are
  removed. `AgentServer::with_profiles` (a `ProfileRuntimeHandle`) no longer
  passes the root's mesh to the profiles; `AgentServer::with_profile_manager`
  (the concrete `ProfileRuntimeManager`) does, and `Agent::server` uses it. In
  place of `profiles().set_mesh(..)`, call `Agent::set_profiles_mesh` or
  `AgentRunner::set_profiles_mesh` (feature `remote`), which make built and
  later profile runtimes join the mesh. The profile data types
  (`ProfileMetadata`, `SessionProfileBinding`, `ProfileRuntimeView`, ...) keep
  their `profile_host` paths.
- **BREAKING (shutdown order and waiting): the scheduler stops before
  delegation, and shutdown waits for it.** `LocalAgentHandle::shutdown` stops
  the installed extensions first, in the reverse of their start order, and the
  scheduler is one of them: no schedule fires into a runtime whose delegates
  are stopping. Shutdown waits until the scheduler has stopped and released its
  lease, up to the per-extension deadline (5 s by default) and the cap on the
  whole shutdown (15 s). Before, the scheduler was asked to stop after
  delegation and its delegates and shutdown did not wait for it. A schedule
  request after shutdown (a peer's schedule change, for example) is refused as
  "scheduler unavailable" and no longer starts a new scheduler. The mesh still
  stops after delegation, and now it is one of the extensions too: the mesh is
  joined before delegation and the scheduler start (they reach peers through
  its resolver and declare it) and left in its own `stop`, after both; the
  start order is computed from what each extension declares, the stop order is
  its reverse. Delegation and its members are stopped under the same limits:
  the delegation extension's stop (no new claims, running delegations
  cancelled together within one second, then aborted and recorded `Cancelled`,
  then the members shut down) has the per-extension deadline (5 s by default)
  and the cap on the whole shutdown (15 s); before, shutdown waited for it
  without a limit. A stop that ends within its deadline keeps the order:
  scheduler, delegation and its members, the mesh, then the runtime's own
  shutdown. If it overruns, `shutdown` returns anyway: members may be shut down
  before their delegations are cancelled; in a process that goes on (a profile
  reload) the stop finishes in the background; at process exit it does not, and
  delegations it had not reached stay `Running` in the session store, where
  nothing settles them on the next start. A runtime whose extensions were never
  started leaves its mesh no longer on `shutdown` (nothing was started to
  stop); its built members are still shut down. The kernel's
  `RuntimeState::on_shutdown` is removed.
- **BREAKING (log targets): the mesh logs under `querymt_agent_mesh`.** The
  mesh moved to the package `querymt-agent-mesh`, so its log and tracing
  targets start with `querymt_agent_mesh::` (for example
  `querymt_agent_mesh::node_manager`) and not `querymt_agent_runtime::agent::remote`.
  A bare `querymt_agent=debug` filter still matches them; a filter written
  against `querymt_agent_runtime::agent::remote` (or the `control::mesh`,
  `control::remote` and `api::mesh` paths) no longer does. The `querymt-agent`
  crate keeps the re-exports `querymt_agent::agent::remote` and
  `querymt_agent::control::{mesh, remote}` (feature `remote`).
- **BREAKING (Cargo feature): `querymt-agent-runtime` has no `remote` feature.**
  The mesh is the extension package `querymt-agent-mesh`, which `querymt-agent`
  adds with its own `remote` feature (and `remote-metrics`); the runtime no
  longer depends on `libp2p` and is built without a mesh. A build that named
  `querymt-agent-runtime/remote` enables `querymt-agent/remote` instead.
- **BREAKING (log targets): the scheduler logs under
  `querymt_agent_scheduler`.** The scheduler moved to the package
  `querymt-agent-scheduler`, so its log and tracing targets start with
  `querymt_agent_scheduler::` and not `querymt_agent_runtime::scheduler`. A bare
  `querymt_agent=debug` filter still matches them; a filter written against
  `querymt_agent_runtime::scheduler` or `querymt_agent::scheduler` no longer
  does. The `querymt-agent` crate keeps the re-export `querymt_agent::scheduler`.
- **BREAKING (log targets): the hook engine logs under
  `querymt_agent_hooks`.** The hooks moved to the package
  `querymt-agent-hooks`, so their log and tracing targets start with
  `querymt_agent_hooks::` and not `querymt_agent_runtime::hooks`. A bare
  `querymt_agent=debug` filter still matches them; a filter written against
  `querymt_agent_runtime::hooks` no longer does. The `querymt-agent` crate keeps
  the re-export `querymt_agent::hooks`.
- **BREAKING (Rust API, `querymt-agent-runtime`): the runtime no longer has
  hooks.** `querymt_agent_runtime::hooks`, `AgentConfig::hooks` and
  `AgentConfigBuilder::with_hooks` are removed. Hooks are the extension
  `querymt_agent_hooks::extension::factory(Hooks::new(config)?)`, which a
  composition root lists first among the extensions of a handle
  (`querymt_agent::local_handle_with_extensions(config, [factory])`,
  `LocalAgentHandle::from_config_with`); `AgentBuilder::hooks` does it.
  `KernelContext::{has_owner_rules, may_modify_workspace_in_tool_segment}` are
  public. A handle built without the extension runs no hook.
- **BREAKING (log targets): delegation logs under `querymt_agent_delegation`.**
  Delegation moved to the package `querymt-agent-delegation`, so its log and
  tracing targets start with `querymt_agent_delegation::` and not
  `querymt_agent_runtime::delegation`. A bare `querymt_agent=debug` filter still
  matches them; a filter written against `querymt_agent_runtime::delegation`
  no longer does. The `querymt-agent` crate keeps the re-export
  `querymt_agent::delegation`.
- **BREAKING (Rust API, `querymt-agent-runtime`): the runtime no longer has
  delegation.** `querymt_agent_runtime::delegation` (the orchestrator, the
  roster, `build_root`, `RosterHandle`, `DelegationHandle`), the `delegate`
  tool (`agent::builtin_tools::DelegateTool`) and the `querymt/agents/*`
  methods are the package `querymt-agent-delegation`; `AgentBuilder::build`
  installs them. A handle built with `querymt_agent::local_handle*` has no
  delegation and does not serve `querymt/agents/*`; a runtime with delegation
  is built with `AgentBuilder::build`. `KernelContext` has no
  `roster` or `delegate_model_overrides`. `querymt_agent::tools::builtins::DelegateTool`
  and `querymt_agent::delegation` keep their paths.
- **BREAKING (Rust API, `querymt-agent-runtime`): `dotagents` no longer
  exports `merge_protocol_targets`, `DotagentsTargetMerge` and
  `protocol_layer_collision`.** They had no user outside their tests.
- **BREAKING (log targets): the `.agents` Protocol logs under
  `querymt_agent_dotagents`.** It moved to the package `querymt-agent-dotagents`,
  so its log and tracing targets start with `querymt_agent_dotagents::` and not
  `querymt_agent_runtime::dotagents`. A bare `querymt_agent=debug` filter still
  matches them; a filter written against `querymt_agent_runtime::dotagents` no
  longer does.
- **BREAKING (Rust API, `querymt-agent-runtime`): the runtime no longer has
  `dotagents`.** `querymt_agent_runtime::dotagents` is the package
  `querymt-agent-dotagents`; `querymt_agent::dotagents` keeps its path.
  `DotagentsSettings`, `DotagentsStrictness` and `DotagentsTaskTrustPolicy` are
  plain configuration data in `querymt_agent_config::config` (re-exported from
  `dotagents`), and `DotagentsSettings::load_options()` is the function
  `dotagents::load_options(&settings)`.
- **BREAKING (log targets): the skills and the slash commands log under
  `querymt_agent_skills`.** They moved to the package `querymt-agent-skills`,
  so their log and tracing targets start with `querymt_agent_skills::` and not
  `querymt_agent_runtime::skills`, `querymt_agent_runtime::slash_commands` or
  `querymt_agent_runtime::agent::slash_reload`. A bare `querymt_agent=debug`
  filter still matches them; a filter written against the old paths no longer
  does.
- **BREAKING (Rust API, `querymt-agent-runtime`): the runtime no longer has
  `skills`, `slash_commands` or `agent::slash_reload`.** They are the package
  `querymt-agent-skills`; `querymt_agent::skills` and
  `querymt_agent::slash_commands` keep their paths. `querymt-agent-dotagents`
  depends on the package instead of the runtime's `skills` paths. The
  `KernelContext::project_root` field, `config::default_script_timeout_ms`,
  `agent::tools::is_mcp_server_visible` and `agent::utils::genai::skill_name`
  are `pub` for the package. A runtime composed without the composition root's
  `extensions()` has no skills installer: its members get no skill catalog of
  their own (`skills::extension::member_factory()` lists it).
- **BREAKING (Rust API, `querymt-agent`): the scheduler API is on the
  `Schedules` extension value.** `LocalAgentHandle::schedules()` and
  `AgentConfig::schedule_repository` (with `AgentConfigBuilder::with_schedule_repository`)
  are removed. `AgentBuilder::build` starts the scheduler through the
  extensions' `start`; `querymt_agent::extensions()` lists the extensions of a
  build and `querymt_agent::local_handle_with_schedules` gives a handle with its
  `Schedules`.
- **BREAKING (Rust API, `querymt-agent`): hook, skill, dotagents plan and
  built-in command types moved below their features.** `DotagentsSubAgentPlans::from_manifest` is the
  function `querymt_agent::dotagents::plans_from_manifest`; the plan types
  (`DotagentsSubAgentPlan`, `DotagentsSubAgentPlans`, `DotagentsLlmOverlay`)
  are in `querymt_agent::config` and still re-exported from
  `querymt_agent::dotagents`. The modules `querymt_agent::hooks::config`
  and `querymt_agent::skills::permissions` are removed: the hook configuration
  types and `HookConfigError` are in `querymt_agent::config` (and re-exported
  from `querymt_agent::hooks`), `SkillPermissions` and `PermissionLevel` in
  `querymt_agent::config` (and re-exported from `querymt_agent::skills`). The
  roster data types (`AgentId`, `AgentInfo`, `RemoteMember`, `MemberOrigin`,
  `MemberLocation`, `RosterError`) and `CapabilityRequirement` are defined in
  `querymt-agent-core` (`delegation::roster`, `delegation::capability`); their
  `querymt_agent::delegation::roster` paths are unchanged (`AgentInfo` is also at
  `querymt_agent::delegation`), and `CapabilityRequirement` stays at
  `querymt_agent::tools`. The built-in commands
  (`/compact`, `/worktree`) and the catalog descriptor (`AcceptedSubmission`,
  `Subcommand`, `descriptor_meta`, `ArgumentsNeed`) are defined in
  `querymt-agent-core` (`slash::builtin`, `slash::descriptor`); their
  `querymt_agent::slash_commands::{builtin, acp, types}` paths are unchanged.
  `impl From<BuiltinError> for agent_client_protocol::Error` is removed (both
  types are now foreign to the runtime): convert through `AgentError`, which
  gives the same error.
- **BREAKING (ACP, `querymt/capabilities`): the report is built from the
  registered features.** `methods` now also lists the eight
  `querymt/worktree/{create,list,status,result,publish,remove,recover,archive}`
  methods in a runtime that manages worktrees, and `querymt/updatePlugins` in a
  build with the plugin loaders; both were served and not listed. `methods` and
  `notifications` come in registration order, not the old fixed order. A
  build without the mesh feature lists no `querymt/mesh/*` notification.
- **BREAKING (ACP): `querymt/chat` and `querymt/tokenCount` are removed.** They
  only answered "not implemented" and now answer method-not-found (`-32601`).
- **BREAKING (ACP, builds without a feature): the methods of an absent feature
  answer method-not-found (`-32601`).** In a build without the mesh feature,
  `querymt/mesh/status` and `querymt/mesh/nodes` no longer answer a result, and
  `querymt/mesh/{join,inspectInvite,leave,revokeInvite}` and
  `querymt/remote/{sessions,createSession,attachSession,dismissSession}` no
  longer answer invalid-params for bad parameters.
- **BREAKING (extension methods called without a client connection): the two
  elicitation-recovery methods answer the recovery-denied error.**
  `querymt/elicitation/listPendingSessions` and
  `querymt/elicitation/attachSession`, called through the Rust API, answer the
  error a connection without recovery support gets, not method-not-found.
- **BREAKING (Cargo feature, `querymt-remote`): the remote provider host,
  provider share, stream router and transport helpers need `kameo-mesh`.**
  Without `kameo-mesh`, `querymt-remote` no longer has the modules
  `provider_host_actor`, `provider_host_support`, `provider_share`,
  `provider_stream_router` and `provider_transport`, nor their exports at the
  crate root (`ProviderHostActor`, `StreamReceiverActor`,
  `build_provider_for_request`, `merge_remote_provider_params`,
  `params_for_remote_provider`, `ProviderShare`, `AttachStreamConsumer`,
  `DetachStreamConsumer`, `ProviderStreamRouterActor`, `RegisterRequest`,
  `RouterError`, `remote_send_error_base`,
  `remote_send_error_to_llm_error_no_handler` and `should_retry_remote_send`),
  nor `GetProviderCatalog`, `ProviderCatalogActor` and
  `fallback_provider_host_catalog`, nor the functions `destination_is_gone`,
  `classify_remote_send_error`, `classify_infallible_remote_send_error` and
  `classify_remote_send_error_with_timeout_message`. All of them were available
  without a feature in 1.0.0. `querymt-remote` now turns on `kameo`'s `remote`
  feature only with `kameo-mesh`. A crate that relied on `querymt-remote` to
  turn it on enables `kameo-mesh`, or `remote` on its own `kameo` dependency.
  `RemoteTransportFailure`, `RemoteTransportFailureKind`, `DeliveryCertainty`
  and the catalog data types (`ProviderCatalogEntry`, `ProviderCatalogNodeInfo`,
  `ProviderCatalogSnapshot`, `ProviderCatalogBackend`) stay available without a
  feature. A crate that uses any of the items above enables `kameo-mesh` on
  `querymt-remote`, which also builds `libp2p`, `libp2p-iroh` and `iroh`.
  `querymt-agent` with its `remote` feature and `querymt-agent-mesh` already
  enable it and need no change.

### Fixed

- **Unanswered attachments survive context compaction.** The latest unanswered
  prompt or steer containing a picture, recording, or embedded file follows the
  summary whole and exactly once, including after reopening. Declined inputs
  stay out of context. A separate summarizer without audio support still cannot
  summarize speech from recordings.
- **A delegate receives its planning context.** When a delegation summary was
  configured, the summary was refused with a logged warning ("session LLM config
  must be changed through session control") because the delegate's reasoning
  effort had been set first, and the delegate ran without it. It is now part of
  the system prompt of every mode of the delegate.
- **A model switch is no longer undone in the client by a starting run.** A
  switch that committed while a run announced its context window, or while a
  session loaded, could be followed by a `provider_changed` that named the
  previous model. The journal now stores such an event only while its model is
  the session's.
- **Changing the reasoning effort keeps the context window.** The
  `provider_changed` of the change carried the catalog's window (none for a
  local model) instead of the one the provider reported, so clients dropped
  their context measurement until the next request.
- **Loading a session on a recipe records the recipe's id** instead of only its
  weights file, when the load stores a `provider_changed`.
- **Delegations left running by an exited process are closed.** When a local
  parent session is loaded, a `requested` or `running` delegation that no live
  process runs (this process does not execute it, and no live process holds its
  delegation lease or the run lease of its child or parent session) ends `failed`
  with one `delegation_failed` event. The reason
  says the process exited and names a retained worktree and its `handoff_from`
  id. Remote-hosted parents are left to their host.
- **A delegation's status and its terminal event are recorded together.** They
  were two writes, so a shutdown or crash between them could lose a finished
  delegate's summary and leave the delegation shown as running. The session
  database upgrade (`0048_missing_delegation_ends`) records the missing event of
  delegations that ended that way. `delegation_failure` hooks now run just before
  the failure is recorded, while the delegation is still `running`.
- **Replies a provider reports as broken are not used.** A reply that ends with
  Anthropic's `schema_enforcement_failed`, Gemini's `MALFORMED_FUNCTION_CALL` or
  an upstream error (`error`, `network_error`, `insufficient_system_resource`,
  `aborted`) is discarded and requested again within the retry limits. Its tool
  calls could run before, or the run counted as completed.
- **`chat()` no longer returns an empty string** for replies stored as structured
  output, which is how every model reply is stored.
- **Gemini tool calls run when streamed.** A stream whose finish reason comes in a
  chunk without the call ended the run, and parallel calls in separate chunks
  shared an id.
- **Mesh: a refresh of the model list no longer ends a peer's request.** Adding
  a recipe or finishing a download emptied the node's catalog until every
  provider was listed again, and requests of peers were refused meanwhile, also
  ones whose answer was finished and counted against the quota. The last list is
  kept until the new one is there, and the catalog decides only whether a request
  starts: a model that is no longer shared does not stop a running request,
  revoking the grant does.
- **Mesh: a peer's request for a recipe downloads nothing.** The serving node
  opens the recipe's cached files by path. Before, a recipe without `revision`
  could fetch a newer file, and one without `mmproj` or `text_only` a projector.
  Such a recipe now uses a cached projector or runs as text only for a peer.
- **Mesh: why a recipe cannot be used is told by the model it runs now**, not by
  the catalog, which could describe the recipe before an edit. A peer whose
  grant does not cover the model gets `mesh_access_denied`.
- **Recipes: `HF_HUB_CACHE`, `HF_HOME` and `XDG_CACHE_HOME` are followed** when
  looking for cached models and recipe files, as when downloading them. Before,
  a downloaded recipe could stay "not downloaded".
- **Recipes: `option` of `recipe_not_supported` is the option's name** for a
  peer's recipe too. A peer that predates this sends none, and `option` is then
  left out.
- **llama.cpp: a model loaded after another one is fitted to the memory the
  other one frees.** A running node (a mesh peer serving your requests, or a
  desktop agent) kept the previous model loaded while it fitted the next one, so
  switching models could leave the new one with the smallest context
  (`n_ctx = 4096`) until the process was restarted. The previous model is now
  released first. If a request still holds it, the new model is fitted beside it
  and fitted again on a later use, once the memory is free, also when several
  models were loaded in between. A model that is still in use is shared when it
  is asked for again, not loaded a second time. A load whose request was given
  up no longer holds its model while another one is loaded. A new model that
  fails to load no longer leaves the previous one loaded.
- **Mesh: the first request to a model that is not loaded on the remote node no
  longer fails.** The node that serves a model loads it while it answers the
  contract handshake and the start of a stream, which can take far longer than
  the 10 seconds the requesting node waited. The request failed while the
  serving node kept loading, and only a second request, finding the model
  ready, succeeded. The serving node now answers within each call that the
  model is still loading, and keeps loading it; the requesting node asks again
  until the model is up or its `request_timeout_secs` has passed. A call
  is as short as a control call, so a node that does not answer is given up on
  after 10 seconds, and a model that is still loading after `request_timeout_secs`
  fails once with a non-retryable error: the node keeps loading it, so a request
  made later finds it ready. A node that waits for a model to load holds none of
  its shared request slots between calls. A load that is cut short
  is carried over: the serving node keeps what the load produced once its call
  had ended, the provider or the error, for 30 seconds, and the next call for
  the same model takes it, also from a plugin that keeps no model of its own. A
  model nobody asks for in that time is released. The wait is bounded by the
  requesting node's `request_timeout_secs`, over all the calls together. A node
  that never answers is still told from one that is loading, also when
  `request_timeout_secs` is no longer than the 10-second control timeout: its
  request fails with a retryable timeout and not with the loading failure. A
  stream start whose model is still loading at the end of the wait reports the
  loading failure like the handshake does. A serving node with a shorter
  `request_timeout_secs` than the requesting node's call now answers that the
  model is loading within its own limit, so the requesting node asks again
  instead of seeing a dropped connection.
  The mesh provider protocol version is now 5: a node that answers
  `mesh_model_loading` is not understood by an older requesting node, which
  would fail the first request to a cold model, so the two refuse each other
  with a message naming the mismatch.
- **Mesh: model recipes are no longer offered to peers as models.** A node listed
  its local recipes (`recipe:<id>`) in the catalog it offers, so a peer showed
  rows it could not run: only the node that holds a recipe can resolve it. The
  catalog and the peer access editor no longer include them, and saving a grant
  that names a model the node does not offer for a provider it lists is refused
  with `mesh_access_unknown_model`. A provider the node does not list is not
  checked, since its models may only be missing from a catalog that is still
  being filled. A model the saved grant already names may stay in it, so one
  that left the catalog can still be removed.

## 1.1.0 - 2026-12-17

### Changed

- **QueryMT Desktop moves to GPUI Kit 1.0 and the official GPUI.** The app was
  built on GPUI Kit 0.12 and a Kit-maintained GPUI snapshot; it now uses
  `gpui-kit` 1.0 and the official `gpui` 0.3.0 crates (native, web, the
  `hot-patch` feature and the film harness). Windows now open asynchronously:
  a second request for the main window or the quick panel while one is still
  opening waits for it instead of opening another window, a desktop that
  refuses the main window at startup prints "QueryMT Desktop could not open its
  main window at startup: <reason>" and exits with status 1, and the quick
  panel still falls back to a normal window where the desktop refuses its
  preferred kind. Behaviour the upgrade brings with it:
  - Buttons and toggles show a focus ring only for keyboard focus, not after a
    click.
  - On macOS, Ctrl-F, Ctrl-B, Ctrl-H and Ctrl-K move and delete inside a
    focused text field, as in native fields. Ctrl-B therefore no longer toggles
    the sidebar while a text field is focused; Cmd-B still does.
  - Pasting several lines into a single-line field turns each line break into
    a space.
  - Moving focus with Tab, the arrows, Home/End or Page Up/Down scrolls the
    focused control into view.
  - A tooltip closes on any mouse press.
  - Inline images in Markdown sit on the text baseline instead of the middle of
    the line.
  - Markdown gains footnotes, `<sup>`, `<sub>` and more inline HTML tags.
- **QueryMT Desktop: MCP servers in one dialog.** The composer's `+` menu
  offers "Attach files" and one "MCP servers…" item instead of listing every
  saved server. The dialog lists every saved server and connector, a click
  (or Enter) attaches or detaches one and keeps the dialog open, a ⋮ menu edits
  or deletes a saved server, and "New server…" adds one. Attached servers show
  as one toolbar button with a count, a problem dot and a connecting spinner,
  not as a row of chips. "Show tools" is in the command palette only.
  Settings → Connectors uses the same ⋮ menu.
- **Dependencies.** `rusqlite` 0.44, `rmcp` 3.15, `tokio` 1.54, `toml` 1.2,
  `http` 1.6, `self_update` 1.4, `httpdate` 1.0.4, `two-face` 0.5, `qrcode`
  0.15 and `png` 0.18, and `tree-sitter-lean` and the tracing crates to their
  latest releases.

### Fixed

- **llama.cpp: Flint 1.1 tool calls (#1390).** The `llama_cpp` provider now recognises Flint's
  `<tool_call>NAME<arg_key>…</arg_key><arg_value>…</arg_value></tool_call>` format (it used to
  pick Qwen3 JSON because the template also says `arguments`). Calls are parsed with schema-typed
  values, including across stream chunks, several calls, and empty arguments.
- **llama.cpp: Inkling 2 tool calls and reasoning (#1385).** With the update to
  llama.cpp 1.2.0 (#1387), the `llama_cpp` provider now reads Inkling's reply
  format: a tool call comes back as a tool call (the model's `<|message_model|>NAME<|content_invoke_tool_json|>{...}` block was
  printed as text before), reasoning is separated from the answer, both when
  streaming and when not, and a grammar (llguidance by default, GBNF as the
  fallback) keeps the call's JSON valid and, with llguidance, checks its
  arguments against the tool's schema. A model that writes no tool name before
  a further call is accepted. With thinking off the template's effort is set
  to `none`.
- **llama.cpp: CUDA aborts on Jetson (#1384, #1386).** Linux arm64 now has two
  CUDA plugin builds, and the arm64 `cuda12.9` build is gone, so `stable-cuda12.9`
  no longer resolves on arm64: switch to `stable-cuda12.6` (Jetson Orin) or
  `stable-cuda13.0`. `cuda12.6` is built with the Jetson CUDA 12.6 toolkit for
  SM 87 only, which is what JetPack 6 runs (a Jetson cannot run the code of
  another architecture, and its driver cannot compile the PTX of a newer
  toolkit). `cuda13.0` covers Jetson AGX Thor (SM 110), GH200, GB200 (SM 100),
  GB300, DGX Spark and Graviton GPUs; it needs a driver 580 or newer. Both are
  built on Ubuntu 22.04, so they need glibc 2.35 or newer. The fatal-abort
  message no longer blames memory for every error: with
  `log = "off"` (the default) the plugin keeps ggml's last error lines and prints
  them with the abort, and says when the cause is a missing GPU architecture or
  an old driver. Running the provider in a supervised subprocess, so an abort
  becomes a request error, is not part of this change.
- **llama.cpp: crash while models load at the same time.** The log mode is set
  once per process and no longer on every provider build, which could swap the
  logger while another model was generating. The fit's logger swap in
  `llama-cpp-2` is serialized (see its `lock_logger`).
- **llama.cpp: replies read in the format they were sampled in.** A tool call cut off
  or malformed inside its JSON no longer lets marker text in its arguments be read as
  further calls or answer text, and `thinking_budget` no longer reacts to reasoning
  markers inside a tool call's arguments. With tools, the tool grammar's format also
  decides whether the reply is read as Inkling. Plain non-streaming chat calls render
  the chat template like streaming ones (thinking settings, reasoning effort, the reply
  starting inside reasoning, `reasoning_tokens`), and retry with a plain-text prompt
  when the reply holds format markers only. Speculative tool streaming no longer sends
  the reasoning twice.
- **llama.cpp: memory fit for linked MTP pairs.** Documented that the fit counts
  the draft context's compute buffers in full although a linked draft shares
  the target's, so its estimate is slightly high.
- **Requests respect the model's context and output limits (#1362).** The
  runtime now accounts for a model's context window and output capacity, with
  token estimates calibrated from the provider's reported usage. When a request
  still exceeds the context, it makes one automatic recovery attempt with a
  shorter history, and context-overflow errors from compatible providers are
  recognized the same way. An automatic summary now fits the summary model's
  context and output limits, trimming older content or tool output when
  needed, and says so when it was built from a shortened history. The example
  agent configurations warn at 70% and compact at 80% of the context limit.
- **Steering keeps working until a run really completes (#1300).** A steer
  sent while a run waited for its delegations, for waiting steering, or in
  the turn-end checks was refused with "run … is closing and no longer
  accepts steering", although the run then continued. The steering inbox now
  stays open until nothing continues the run. A steer that arrives as the
  last step finishes runs as the next turn, ahead of input queued earlier,
  and only a cancelled run refuses a steer. Waiting messages are listed in
  the agent's queue order, so such a steer shows first. QueryMT Desktop
  queues the message once when the run ended before the steer arrived,
  where it used to fail.
- **Mesh: sessions of other peers (#1352, #1355).** A session that has no
  bookmark on this machine is now found through its owner: the owner from
  the authorized session listing is kept, with scoped discovery as the
  fallback, and the first load, resume and delegate controls go through the
  remote open path. A session owned by a local profile keeps its local
  routing. A first remote bookmark keeps the working directory and title the
  owner listed, so a directory-scoped list still shows the session while its
  owner is unreachable.
- **Nix: the QueryMT packages evaluate on Darwin.**

### Added

- **Withdraw a steer the agent has not applied yet.** The
  `querymt/session/discardQueuedInput` request removes queued input, and when
  no queued input has the id it now withdraws the active run's steer with that
  id, if the run has not applied it. An agent that supports this advertises
  `features.steering_discard`; the request and response are unchanged. The
  run is not cancelled and nothing already applied is rolled back. Only the
  run's authority or the local owner can withdraw; anyone else gets
  `not_pending`, as for queued input.
- **QueryMT Desktop: choose steer or queue, withdraw and copy waiting
  messages.** While the agent works and there is a draft, the composer shows
  Stop and a split send button: the main part delivers the selected way (Steer
  by default, or Queue) and the chevron opens a menu that only changes the
  selection. Holding Alt (Option on macOS) shows the other delivery on the
  button, and Alt with the send keys or a click sends it once without changing
  the selection. Message delivery is no longer in the Session options panel.
  The waiting messages offer Remove on steering the run accepted, when the
  agent advertises `features.steering_discard`, and Copy for the text of a
  queued or accepted message. Only a `discarded` answer removes a row; for
  `not_pending` the row stays until the agent's notification, for queued
  input too.
- **QueryMT Desktop: tool output can be selected and copied**, with one font
  size across the tool cards.
- **Recipes: Swift-Qwen4 and GSQ-RCO.** Hand-written recipes for UkisAI's
  Swift-Qwen4-35B-A3B and ISTA-DASLab's GSQ-RCO quants of the base Qwen4
  35B A3B model on `llama_cpp`: one for each memory tier from 16 GB to two
  24 GB GPUs, each with a "No thinking" and an "MTP speculative decoding,
  depth 3" variant. The models are trained at reasoning effort `xhigh`, so
  pick max effort in the client.
- **Codex: GPT-6.3 Astra and Sol** (`gpt-6.3-astra`, `gpt-6.3-sol`) join the
  model list.
- **A UI driver for QueryMT Desktop developers.** A `driver` cargo feature and
  `cargo d-gpui` run a debug build that a script or a coding agent can click,
  type into and screenshot when `GPUI_KIT_DRIVER` is set. It is a developer
  tool: release and packaged builds never start it, and the quick panel is not
  driven. See "Driving the app" in
  `crates/querymt-gpui/knowledge/development.md`.

## 1.0.0 - 2026-12-11

### Added

- **Unsloth recipes.** The built-in catalog has 26 recipes generated from
  Unsloth's guides for Qwen4 35B A3B, Qwen3.8 27B, Qwen3.8 Flash Next,
  Inkling 2 Mini, GLM-5.3-Flash and DeepSeek-V4-Flash-0731: one recipe for each
  memory tier, with a "No thinking" variant where the model has one. A recipe
  cannot set `reasoning_effort`: it is the session's, set in the client.

- **`shell` has a timeout and reports progress.** The optional `timeout_secs`
  argument (default 1800) kills a command that runs too long, with its child
  processes, and returns the output so far with `"timed_out": true`. A running
  command reports progress every 10 seconds, so clients show it and the
  delegation watchdog no longer cancels a delegate for a long quiet command,
  such as a test run piped through `tail`.

### Fixed

- **llama.cpp: a model that does not fit explains itself.** When the memory fit finds no
  allocation, the model loads with every layer on the device. For a model larger than the
  device that fails with "null result from llama cpp"; the error now says the fit found
  nothing and suggests `cpu_moe = true` (or `n_cpu_moe`), `n_gpu_layers`, `fit_min_ctx` or
  `fit_margin_mib`.

- **llama.cpp: reasoning effort reaches more chat templates.** The effort set in
  the client was ignored (with a warning in the log) for templates whose levels
  are not low, medium, (high,) xhigh, such as Qwen4 (low, high, xhigh), GLM-5.3
  (low, high, max) and DeepSeek-V4 (high, max). The provider now reads the
  levels a template names and uses the effort's own level, else the next higher
  one: Medium is `high` on Qwen4, GLM and DeepSeek, Low is `high` on DeepSeek,
  Max is `max` on GLM and DeepSeek. A template that names both `xhigh` and
  `max` still gets `xhigh` for Max.

### Changed

- **The llama.cpp provider reuses its context between requests.** One context
  per loaded model is kept, with the tokens it holds, and a request processes
  only the part of its prompt that the context does not hold, as llama.cpp's
  server does. Recurrent, hybrid (`qwen35`) and sliding-window models resume
  from checkpoints. New provider options `cache_prompt` (default `true`) and
  `ctx_checkpoints` (default `32`, `0` keeps none). A streaming text request
  whose consumer has gone stops between prompt batches. Speculative decoding
  (`speculative`) reuses too: the target and the draft context are kept
  together, checkpointed and restored together, and draft tokens the target
  rejected are not kept. Requests with images or audio, or with
  `backend_sampling = true`, are processed whole, as before.

- **BREAKING: llama.cpp usage fields.** `Usage.cache_read` is the number of
  prompt tokens reused from the kept context and `input_tokens` the rest of
  the prompt, the tokens processed. A `max_tokens = 0` request on a path that
  skips prompt processing (plain text, and speculative decoding) only counts
  the prompt, so `input_tokens` is all of it and `cache_read` is `0`. Requests
  with tools, and non-streaming structured output, without speculative
  decoding process the prompt even then, so on a warm context they report
  `cache_read` apart from `input_tokens`. For llama.cpp the prompt size is
  `input_tokens + cache_read`; for providers that report cache writes it is
  `input_tokens + cache_read + cache_write`. Consumers that read
  `input_tokens` of a llama.cpp response as the prompt size must add
  `cache_read`.
- **BREAKING: llama.cpp memory between requests.** The context now stays
  allocated while its model stays loaded, where it was freed after each
  request. Set `cache_prompt = false` to restore the old behavior.

- **Long `shell` output keeps its end.** Output over the tool output limits now
  keeps the exit status and the last lines of stdout and stderr, instead of the
  first 50 KB of the JSON result. The complete output is saved as plain text.
  Truncating by bytes no longer splits a multi-byte character or returns less
  than the limit.
- **A cancelled isolated delegation says what became of its worktree.** The
  `delegation_cancelled` reason, and the failure message of a failed
  delegation, now describes the worktree as it stands when the delegation ends.
  A worktree that can be continued (ready, with an owner) is named with the
  delegation to pass as `handoff_from`; any other (failed, archived, still being
  provisioned or removed, without an owner) is named with why a handoff is not
  possible; a worktree whose checkout directory is gone is not claimed to be
  recoverable. A fresh worktree the delegate never changed (still at its baseline
  commit on its managed branch, nothing uncommitted, untracked or ignored) is
  removed on cancel instead of being left behind, and the reason says so. The
  cleanup is best effort: what remains of `cancel_grace_secs` after the delegate
  was stopped bounds its checks, and a worktree not found unchanged within it is
  kept and named in the reason. A delegation cut off while its session was being
  created no longer leaves the worktree's ownership half moved, and that session
  keeps its profile, delegate role and provider locks when restored; it is
  linked to its delegation, stopped and resolved also when shutdown cut the
  delegation off.
- `.pytest_cache/`, `.ruff_cache/`, `.mypy_cache/` and `.hypothesis/` are
  ignored as whole directories. Their inner `.gitignore` made every file count
  as an ignored file and blocked removing a delegate worktree.

- **BREAKING: deleting a session removes its event journal and cost records.**
  The session's events (including `llm_attempt_started`, `llm_attempt_settled`
  and `llm_request_end` records), history epoch, remote sync state, profile
  binding and model selections are removed in the same transaction as the
  session; the delete either removes everything or nothing. Recreating a
  session with a deleted id starts from an empty journal and a history epoch of
  0. Journal data that earlier deletions left behind is removed once, on
  upgrade, for session ids that have no session, no remote session bookmark
  and no relayed events.

- **BREAKING: dismissing a remote session removes this node's copy of it.**
  Removing a remote session bookmark deletes the relayed events, history epoch,
  sync progress, coverage and profile binding stored here, unless a local
  session has the same id. Attaching again transfers the history from the owner
  again; if the owner is gone, the copy cannot be recovered.

- **BREAKING: the session database schema changes and older builds cannot open
  an upgraded database.** The event journal is re-keyed (integer session
  reference, rowid sequence, 16-byte event ids), the session search index is
  rebuilt, and further steps follow. The first open after upgrading copies the
  journal and can take minutes on a large database. To roll back, stop every
  process that uses the database, then restore a copy of the database file
  taken before the upgrade, together with its `-wal` and `-shm` files when
  present; there is no down migration.

- **Session database: large content is stored once and space is returned.**
  Text of 256 bytes or more in
  stored message parts and journal events, and each stored tool definition, is
  kept once per database however many parts, events and forks contain it
  (`content_blobs`). Existing rows are converted in the background in bounded
  steps; sessions stay usable meanwhile. The first open after upgrading also
  switches the file to incremental vacuum with a one-time `VACUUM`, which needs
  free disk space of up to twice the database (a failure is logged and retried
  on the next open); once content conversion has finished a second one-time
  full `VACUUM` compacts the converted database (same free-space need, blocks
  the database while it runs, retried after a failure); freed pages are then
  returned in steps, and the write-ahead log is cut back to 64 MiB once its
  content has been checkpointed. Twelve
  redundant indexes are dropped. See `docs/docs/agent/session-storage.md`.

- **BREAKING (Rust API, `querymt-agent-core`): `EventJournal::max_session_seq`
  returns `SessionResult<i64>` instead of `i64`.** A failed read of the highest
  stored event number is reported to the caller and no longer replaced by `0`;
  a session event stream that cannot read it fails its writes with the storage
  error and is replaced on the next use. Implementers of `EventJournal` (and
  forwarding test doubles) return `Ok(seq)` when the lookup succeeds and
  propagate a failed lookup as `Err`.

- **Rewind and fork reject a message id of another session and cut history in
  history order.** `delete_messages_after` and `fork_session_with_context` fail
  with `Message not found: <id>` when the message is not in the session (fork
  used to check this only for peer forks), and cut at the message's position in
  `(created_at, id)` order instead of insertion order.

- **BREAKING (behavior): `qmt -p <llama.cpp provider> --model <file>` applies a
  matching recipe.** When a saved or catalog recipe matches the model file, the
  run uses the recipe's options and says so on stderr. Explicit flags and `-o`
  values still win. To get the old behaviour, pass `--no-recipe`: the model then
  runs with the provider's configuration only.

- **BREAKING (ACP behavior): picking a cached GGUF file that a recipe matches
  applies that recipe, and the session reports the recipe as its model.** The
  `model` session config option reports the session's model id (for a recipe,
  `<provider>/recipe:<id>`) instead of rebuilding it from provider and model.
  To get the old behaviour, remove the saved recipe (`qmt recipes remove <id>`,
  or "Remove" in the model picker's recipe details), so the file is a plain
  cached file again (shown as "Untuned" in Desktop).

- **BREAKING (provider behavior): no name-based sampling defaults for providers
  of base `llama_cpp` or `mistralrs`.** The base is the part of the
  provider type before `+`, so a patched build such as `llama_cpp+club3090` is
  covered too. A model whose name contains `qwen`
  no longer gets `temperature = 0.55, top_p = 1.0` on a local provider (nor the
  other name-based temperature, top-p and top-k defaults). Local models start
  from the provider's configuration, or from a recipe. To get the old values,
  set the option explicitly (`temperature`, `top_p`, `top_k` in the provider
  config, a `-o` flag or the session options).
  `ModelDefaults::for_model` in `querymt-agent-services` takes the provider's
  type (the type its plugin reports, not the configured name) as a new
  argument.

- **BREAKING (display only): QueryMT Desktop shows `/worktree` replies as
  cards and colours other JSON command output.** `/worktree` replies are drawn
  as tables, state badges, file lists and alerts instead of indented JSON, and
  JSON output of other commands is coloured as well as indented. Tool calls get
  readable result views (search hits, file lists, JSON, patches, a redesigned
  shell card with ANSI colours). No ACP payload, tool output or agent
  behaviour changes. Copy still copies the agent's reply text.

- **BREAKING (provider behavior): the llama.cpp provider fits models with bundled
  MTP speculative decoding to device memory.** `speculative = { type = "mtp" }`
  without `speculative.model` no longer skips the fit: the fit counts the MTP
  draft context next to the target, as `llama-server` does. Such models now get
  a fitted `n_ctx` and offload, report a context window, and run one generation
  at a time. A `speculative.model` sidecar still skips the fit. Set
  `fit = false` to restore the previous behaviour.

- **BREAKING (ACP behavior): `/compact` on an empty conversation, or blocked by
  a `pre_compaction` hook, answers with an agent message update, not a
  `notice`.** The update carries `_meta.querymt.slashCommand` (and
  `slashCommandError` `blocked_by_hook` when a hook blocked it), arrives before
  the prompt response and reaches every client, not only those that advertise
  notices. It is transient and not replayed. Clients that read these two
  outcomes from `notice` (querymt-desktop) must read the message update
  instead.

### Added

- **Rename local sessions.** Desktop offers **Edit title** in the sidebar, Sessions list and session header when the connected agent supports naming. Save a custom title or reset to the original default without calling a model. The ACP `_querymt/session/setTitle` extension also works on unloaded local sessions and returns the committed title and activity time. Owner-side mesh list, lookup and resume now prefer a saved name over the initial-intent title.

- **Model recipes.** A recipe is one TOML document that describes one runnable
  setup of a local GGUF model: the Hugging Face weight files, the provider
  options to run them with (a fixed allow-list: sampling, context, KV cache,
  speculative decoding, reasoning, load options), named variants, what the
  machine needs, status, caveats and measured results. Recipes come from an
  `https://` URL, a self-contained `qmt://recipe/…` link, or a catalog (a JSON
  file of recipes; QueryMT ships one, seeded from club-3090 with attribution,
  refreshed daily, with an embedded copy for offline use). See
  `docs/docs/core/recipes.md`.
  - **`qmt`:** `qmt --recipe <reference>` (`-r`) runs a prompt or a chat with a
    recipe, asking once before it saves or downloads; `--no-recipe`, `--yes`;
    `qmt recipes list | show | add | pull | remove | export | init | pack |
    update | sources`.
  - **Agent (ACP):** `querymt/models` lists recipes with their state (ready, not
    downloaded, downloading, fits this machine); new methods
    `querymt/recipes/preview | add | remove | get | download | cancelDownload`
    and the notification `querymt/recipes/downloadProgress`, advertised in
    `querymt/capabilities`. Picking a recipe whose files are missing is refused
    with an error naming the download; sessions keep the options they were
    given. `provider_changed` gains an optional `model_id`.
  - **QueryMT Desktop:** a "Recipes" group in the model picker with the download
    size or progress and the status, Enter to download (cancel with the button
    or Cmd/Ctrl+Backspace; the recipe becomes the model that was asked for when
    it completes), a preview when a recipe URL or link is pasted, recipe details
    (options, variants, caveats, "Copy link", "Copy as TOML", "Remove"), and an
    "Untuned" mark on cached files no recipe covers. Agents without recipe
    support are unchanged.
  - **Provider types and patched builds.** A recipe is for a provider *type*,
    `<base>` or `<base>+<build>` (`[provider] factory = "llama_cpp+club3090"`),
    the type the provider's plugin reports, never the name it is configured
    under. A provider of type `llama_cpp+club3090` runs recipes for
    `llama_cpp+club3090` and for `llama_cpp`, not the other way round. A recipe
    for a build may set the options that build accepts (`dspark_window`, ...);
    a recipe a provider's build cannot take is listed as not supported, with
    the option named.
  - **Recipes per provider.** `querymt/models` lists a recipe once for each
    provider that runs it (new fields `provider_type`, `support`,
    `support_reason`, `pin`, and `takes_recipes` on cached files). `preview`,
    `get` and `add` return `targets` (provider, `model_id`, support, pin) and a
    `problem` when no provider runs the recipe; the top-level `model_id` of
    `preview`, `add` and `get` is gone. Desktop shows a row per provider
    (named when there are several), lists unsupported rows last without an
    action, and shows "Untuned" only where `takes_recipes` is set. `qmt -r`
    chooses the provider by type, accepts `--provider`, and fails naming the
    candidates when several run the recipe.
  - **Pinned builds.** A recipe may pin the OCI artifact of its provider
    build (`provider.artifact` with an optional `provider.signer`, in
    `recipes/providers.toml` once trusted). When no configured provider runs
    the recipe, the host asks once, separately from the download of the model
    files, shows the artifact, digest and signature result, and adds a provider
    named `<type>-<12 hex digits>`. `--yes` does not answer that question;
    `qmt --trust-provider <DIGEST>` trusts exactly that digest without a
    terminal. New agent method `querymt/recipes/trustProvider {artifact,
    confirm}` (errors `provider_confirmation_required`, `unknown_artifact`; the
    selection errors `recipe_not_supported`, `provider_not_trusted`,
    `recipe_provider_mismatch`, `provider_unavailable`), and the download
    notification gains `phase = "provider"`. Desktop asks with "Trust and
    continue" / "Cancel".
  - **`querymt` signature policy.** A provider the host adds from a pin is
    checked per artifact: the host's signer by default, the signer a recipe
    names (a GitHub repository, with GitHub's certificate issuer), or the
    digest alone once the user trusted it. A provider that is not trusted by
    digest only is checked again whenever it is loaded. `qmt recipes init`
    gains `--type <TYPE>` (default `llama_cpp`); `qmt recipes list` and
    `show` show the provider type, the pin and the providers that run each
    recipe.

- **llama.cpp MoE expert placement and larger-than-RAM models.** New `llama_cpp`
  keys `cpu_moe` (`-cmoe`), `n_cpu_moe` (`-ncmoe`) and `no_host`
  (`--no-host`); `cpu_moe` and `n_cpu_moe` are shortcuts for `override_tensor`
  entries on the expert tensors, and setting both is rejected. The bundled
  llama.cpp is now b13075: with `moe_cache_mib` set, a model whose
  memory-mapped host experts exceed 1.2 times the available memory streams them
  from disk with direct I/O (Linux and Windows; not with `load_mode` `none`,
  `mlock` or `dio`, which do not map the file; `LLAMA_MOE_CACHE_DIRECT_IO` forces
  it on or off). `moe_cache_mib` now logs a warning at load when the model has no
  experts, no GPU is available, or every layer is offloaded with no tensor
  override. See
  `docs/docs/core/available-providers.md`.

- **llama.cpp load options.** New `llama_cpp` keys: `load_mode`
  (`auto|none|mmap|mlock|mmap+mlock|dio`), `lazy_mode` (`on|auto|off`),
  `override_tensor` (`"<tensor regex>=<buffer type>"`), `shards` (alias `ple`;
  extra GGUF files, local or Hugging Face files of any extension, loaded with
  `model`), `moe_cache_mib` and `moe_cache_cpu_share`. `speculative.type` also
  accepts `draft-mtp`. The fit keeps `override_tensor` entries, and with
  `shards` only the first part of a split `model` is fetched. All options are
  optional and default to llama.cpp's behaviour. See
  `docs/docs/core/available-providers.md`.

- **BREAKING (config): `[agent.vars]` declares your own system prompt variables.**
  A value is a literal string, `{ env = "NAME", default = "..." }`,
  `{ file = "path" }` (relative to the config file) or
  `{ command = "...", timeout_sec = 5 }` (run in the session's directory), read
  in templates as `{{ vars.<name> }}`. Values are resolved when a session is
  created, for the names its prompts reference; a source that fails leaves the
  variable undefined and logs a warning. `[[delegates]]` accept `vars` too and
  inherit the agent's. `vars` is a new key in `[agent]` and `[[delegates]]`, so
  older builds reject a config that uses it, and `vars` is a reserved template
  name. `querymt/agents/add` refuses an agent that carries `vars` (invalid
  params, error code `vars_not_accepted` in `querymt-agent-py`), and agents added
  that way, `.agents` profiles and the `.agents/system-prompt.md` / `agents.md`
  bodies appended to a prompt do not receive the configuration's vars. See
  `docs/docs/agent/configuration.md`.

- **BREAKING (Rust API): `querymt_agent_runtime::template::validate_template`
  takes the declared var names as a second argument** (also
  `querymt_agent::template`). Pass `&[]` for the old behaviour. It now also
  rejects a subscript on `vars` and any `vars.<name>` that is not declared.

- **Delegates can use repository knowledge.** `repo_knowledge_query`,
  `repo_knowledge_get`, `repo_knowledge_list` and `repo_knowledge_stats` are valid
  in `[[delegates]] tools`, in a local member added with `querymt/agents/add`, and
  in the `[planner] tools` of a `[quorum]` configuration (which failed with
  `Unknown local tool` before). A delegate that lists one while
  `[agent.repository_knowledge] enabled` is not `true` is rejected, at load time, at
  build time and by `querymt/agents/add`, with an error naming the delegate, the tool
  and the key. The root agent's `tools` list is not checked, so the documented
  rollback of root-only profiles is unchanged. Python: `SubagentError.code` gains
  `repository_knowledge_disabled`.

- **Per-delegate automatic delivery: `[delegates.repository_knowledge.delivery]`.**
  The keys `orientation`, `index_context`, `max_cards`, `max_tokens` and `max_bytes`
  replace the profile's `[agent.repository_knowledge.delivery]` value for that
  delegate (same caps); an absent key inherits it. Orientation, index enrichment,
  the per-turn budget, post-compaction re-delivery and the session-start warm-up
  follow the agent's own settings. `querymt/agents/add` accepts the same table for a
  local member. Rust: `DelegateConfigBuilder::repository_delivery` and the public
  `RepositoryKnowledgeDeliveryOverride`.

- **A delegate tool call reports a delegation that has no child session yet
  (additive).** For clients that advertise `subagents`, a `tool_call_update`
  with `_meta.querymt.delegation` (`{ delegationId, stage }`, stage `queued`
  while the delegation waits for a slot, `executing` once it holds one) is sent
  on accept and on each stage change until the child is announced. A
  delegation that ends without a child (fails, or is cancelled while it waits)
  gets one last such update with `stage: null`; the tool call's status is not
  changed. Load snapshots carry the same state in the new
  `delegateToolCallUpdates` list (older snapshots decode as empty). ACP history
  replay (`session/load` without a snapshot) does not carry the stage. The
  `session` reference of a delegate
  tool call is also no longer lost when the child was announced before its
  tool call id was known.

- **qmacp connects to agents other than QueryMT.** `--agent`/`-a` accepts a URL,
  the shorthand, `stdio:PROGRAM ARGS` (a spawned agent) or `@NAME` from the new
  config file; `--spawn`, `--connect-timeout`, `-H`, `--cacert` and
  `--agent-stderr` are new. Against an agent without the QueryMT extensions,
  `prompt` ends with `observationState: "prompt_returned"` and existing sessions
  are opened only with the advertised `session/resume` or `session/load`.
  `qmacp serve --script FILE` is a scripted mock agent for client tests.

- **qmacp is a universal ACP tool.** Everything below is additive; the BREAKING
  changes are listed under Changed.
  - Addresses and config: a config file (`<config dir>/config.toml`, or
    `QMACP_CONFIG_DIR`, `--config`, `--no-config`) holds `default_agent`,
    `[defaults]` and named `[agent.NAME]` entries selected with `@NAME`;
    `QMACP_AGENT` names the default agent.
  - Stdio agents: `stdio:PROGRAM ARGS` and `--spawn` start the agent in its own
    process group, stop it with its descendants (also on SIGINT, SIGTERM and
    SIGHUP), and report an early exit as `agent_exited` with its status, signal
    and stderr tail.
  - Raw RPC: `call` and `notify` send any method verbatim; `caps --raw` prints the
    `initialize` result; `--meta`, `--request-timeout`, `--protocol-version`,
    `--client-capabilities`, `--advertise`, `--client-name`, `--client-version`
    and `--authenticate` shape the handshake and every request.
  - `listen` prints the agent's inbound requests and notifications verbatim, with
    `--method`, `--match`, `--count`, `--timeout` and `--attach`; `--trace` records
    every frame as NDJSON; `--extension-events` adds `_`-prefixed notifications
    to the event stream.
  - Responders: `--reply`, `--reply-error` and `--reply-exec` answer inbound
    requests (`--reply-timeout`); an unanswered request now gets `-32601`.
  - `--permission ask` (or `permission = "ask"` in the config) asks on the
    controlling terminal for each permission request.
  - Extension manifests (`ext`, `--ext`, `--no-ext`, `--use-ext`, the embedded
    `querymt` manifest): TOML manifests add typed commands, `[advertise]`,
    `[[reply]]` and `[discovery]` for any ACP extension; `ext list` and
    `ext describe` show what an agent and the manifests offer.
  - `pipe` connects stdin and stdout to the agent (`--rpc`, `--init`, `--linger`,
    `--auto-reply`); `proxy` forwards frames between stdio or WebSocket clients
    and the agent, with one agent connection per WebSocket client and
    `--listen-public` for a non-loopback listener; `serve` is the scripted mock
    agent, also over a WebSocket listener. `pipe`, `proxy`, `serve` and `listen`
    write only protocol frames to stdout and report errors on stderr.

- **`delegation_cancelled` carries the reason of a runtime cancellation.** The
  event has an optional `reason`, omitted when the user cancelled and on older
  events, so older readers still parse it. A watchdog cancellation reads, for
  example, `no delegate activity for 600s (wait_timeout_secs = 600); last event
  snapshot_start 600s ago` for a `shell` call that hangs. The delegating agent's outcome message contains the
  same text, from the live event and from journal recovery alike.
  querymt-desktop may show it in its delegation views; no change is needed for
  it to keep working.

- **`session/load` of a remote session reports whether it is attached:
  `_meta.querymt.remoteAttachment`.** `state` is `attached` or `detached`
  (`reason` `owner_unreachable`), with the owner's `nodeId`, its `nodeLabel`
  when known, and `retryAfterMs` while the agent refuses connects to the
  session after failed ones. `history.stale` alone cannot tell the two apart: an
  attached session whose history sync failed is `attached` with a stale history.
  The field is additive; local loads do not carry it.

- **QueryMT Desktop shows a detached remote session and reconnects it.** A
  session opened while its owner does not answer shows a notice above the
  composer that names the node ("nas is unreachable — showing the last saved
  copy.") with a `Reconnect` button, which sends `_querymt/remote/attachSession`
  and, once the owner is attached, applies its options and reloads the
  transcript. The app also tries once when the window becomes active (at most
  every 30 s, and not before `retryAfterMs`), quietly. A prompt or option change
  that succeeds clears the notice. The composer stays usable throughout: the
  agent connects on demand. The model, mode and reasoning-effort controls keep
  their values when a load answers with no options.

- **The context window of a local llama.cpp model is reported to the agent,
  clients and mesh peers.** Chat capabilities carry an optional
  `context_window`; llama.cpp reports the `n_ctx` it was configured or fitted
  with, and reports none when it has no size. The effective window of a model is
  the provider's report, else the models.dev limit. The context middleware's
  warning and compaction threshold, request preparation's size check (and its
  output-cap clamp), the `context_window` of context hooks and output-limit
  recovery all use it. A run announces a reported window with `provider_changed`
  (`context_limit`) before its first model request, so the context meter of a
  local model appears after its first prompt. A hosted model's window reaches
  the requesting node in the provider contract, and the host caps its quota
  reservation at it; the provider-name match on `n_ctx` is gone. llama.cpp also
  logs a warning at load when no `n_ctx` is set and the fit is off, skipped or
  finds no allocation.

- **System prompt templates can ask which shell tools exist:
  `available_commands([...])` and `missing_commands([...])`.** Each takes a
  list of command names and returns the ones found (or definitely not found)
  by the same login shell (`sh -lc`) the `shell` tool uses, so the answer
  matches what the agent can actually run. Names are probed once per session,
  only when a template calls the functions, with a 5 s timeout; a probe that
  fails, times out or does not run to completion puts a name in neither list,
  so a prompt never claims a tool is absent without evidence. Text printed by
  rc files cannot be mistaken for a result, and the probe's background
  processes do not outlive it. Names outside `[A-Za-z0-9._+-]` are ignored.
  The standard `code_meta.jinja2` uses them to say which of `rg`, `fd`, `jq`,
  `ast-grep`, `gh`, `timeout`/`gtimeout`, `uv`, `sqlite3` and `docker` are
  installed, to prefer `rg`/`fd`/`jq` over `grep -r`/`find`/python one-liners,
  and to list the tools not to call. New: `template::KNOWN_TEMPLATE_FUNCTIONS`;
  `validate_template` accepts these function names.

- **`querymt/session/lookup`** resolves exact session UUIDs without loading a
  session. An opt-in request can return a short, read-only excerpt of the latest
  completed turn, with access checked at the owner for remote sessions.

- **`[agent.workspace] after_accept` retires a merged delegate worktree.**
  `"keep"` (default, unchanged), `"archive"` or `"remove"`. After
  `accept_delegation_result` integrated a result (or found it already
  integrated), the delegation's worktree is retired the way `/worktree merge
  --archive` / `--remove` does it: the idle delegate session that owns it is
  unloaded, the archive is announced on that session's stream with the merge
  commit, and with `"remove"` the checkout is removed through the usual
  conservative checks (retained result refs stay). Retirement never fails the
  acceptance: a worktree whose owner is still running, or with content no
  result preserves, stays, and the tool result says why. New:
  `WorkspaceSettings::after_accept` (`AfterAccept`),
  `WorkspaceService::with_after_accept` / `after_accept`,
  `WorktreeOps::retire_accepted`, `RetireOutcome`, and the provided method
  `ToolContext::owner_host` (default `None`; a context without it cannot
  retire and says so).

- **Session tool inventory: `querymt/session/tools` and
  `querymt/session/toolsChanged`.** `querymt/session/tools` (`{ "sessionId" }`)
  returns the tools a running session offers the model with their source
  (`builtin`, `provider`, or `mcp` with the server), the tools left out with
  their reason (`denied`, or `shadowed` by an earlier source), and the session's
  MCP servers with origin (`agent` / `client`), status (`connected`, `skipped`,
  `disconnected`), tool count and, for a skipped server, the kind and error. It
  never reports arguments, URLs, environment or header values. A session that is
  not running or is hosted on another node fails with `-32002`; nothing is
  loaded. MCP servers claim tool names in session order (agent-provided first),
  whatever order they connected in. `querymt/session/toolsChanged`
  (`{ "session_id" }`, from the new ephemeral `AgentEventKind::ToolsChanged`) is
  a hint, which may repeat, to read the inventory again: it is sent after a
  resume changed the servers, when a server announced a new tool list and when a
  turn offers another tool set than the previous one. Both are listed in
  `querymt/capabilities`. Additive; the payload types are `control::tool_inventory`
  (typeshare).
- **Subcommands in the slash-command catalog.** An `available_commands_update`
  entry may carry `_meta.querymt.subcommands`, a list of `{ "name",
  "description" }` objects next to `source`, `effect`, `input` and `accepts`;
  entries without subcommands omit it. `/worktree` advertises `create`,
  `handoff`, `list`, `status`, `result`, `publish`, `merge`, `archive`,
  `remove` and `recover`. QueryMT Desktop's command palette lists each as its
  own row (`worktree list…`), searchable by name and description; picking one
  only puts `/worktree list ` in the composer. Additive: clients that ignore
  unknown `_meta` keys are unaffected. `SlashCommandView` in
  `querymt-agent-session-core` gains `subcommands` (and the new
  `SlashSubcommandView`), so the typeshare output changes.
- **Colour themes in QueryMT Desktop.** Settings -> Appearance has a Dark theme
  and a Light theme select next to the System / Light / Dark cards; System
  switches between the two with the desktop. QueryMT Dark and Light stay the
  defaults and look as before. 48 themes (36 from gpui-kit: Catppuccin, Tokyo
  Night, Gruvbox, Solarized, Flexoki, Everforest and others; six converted from
  Zed: Ayu Mirage, One Dark, One Light, Gruvbox Dark Soft, Gruvbox Light Hard
  and Light Soft; Kanagawa Wave, Dragon and Lotus converted from the Zed
  extension `kanagawa-themes`, with kanagawa.nvim's own surface and border
  shades; Rosé Pine, Moon and Dawn converted from Rosé Pine's Zed extension)
  are bundled and recolour the whole window, including code.
  The command palette (Ctrl/Cmd+P) has Select theme…: it previews each theme
  as you move through the list, Enter keeps it (a theme of the other
  appearance also switches the mode to Dark or Light; System stays System for
  one of the desktop's appearance), Esc puts the previous one back. The Accent
  color row has a Theme swatch
  (the default): the accent follows the theme, and a picked preset overrides it
  on every theme. The quick panel keeps its dark glass colours and QueryMT
  Dark's code colours. New preferences: `theme_dark`, `theme_light` and an
  internal `appearance_version`; an `accent` of `orange` saved by an older
  version is read as the theme's accent once. Film scenes may name a
  `color_theme`.
- **Provider account snapshots: plan, usage limits and credits.** The new ACP
  method `querymt/auth/account` (`features.auth_account` in
  `querymt/capabilities`) reports, per configured provider, what the provider
  says about the credential QueryMT uses: an optional plan, usage limits
  (percent used, window, reset time, scope) and credits, with a status of
  `ok`, `unsupported`, `unauthenticated` or `error`. Credentials are resolved
  as for model listing, with a separate 10 s bound on each account request.
  Concurrent reads for a provider share one query. Successful and unsupported
  answers are cached for 60 s, failed reads for 10 s, and auth mutations
  invalidate older reads. `querymt/mesh/providerAccountUsage` lets permitted
  peers see a host's applicable limits and plan, without credits or raw errors.
  Codex reports the ChatGPT
  plan, weekly window and credits; xAI (Grok OAuth logins) the weekly credit
  pool and per-product usage; Anthropic (Claude OAuth logins) the five-hour and
  seven-day windows and model-scoped limits. API keys report `unsupported`.
  `qmacp account [--provider] [--refresh]` and the qmcp `account` tool expose
  it.
- **Account contract for provider plugins.** `LLMProviderFactory::account`
  returns `AccountReport::{Unsupported, Account(ProviderAccount)}`; HTTP
  factories implement it with `HTTPLLMProviderFactory::account_request` and
  `parse_account`, like model listing, and may declare extra account hosts
  with `account_hosts`. `impl_extism_http_plugin!` exports
  `account_request`, `parse_account_response` and `account_hosts`; plugins
  built before this report `unsupported`. The Wasm host issues an account
  request only to an allowed host or a host the plugin declared at load;
  declared hosts do not widen the plugin's own HTTP reach. New public types
  `ProviderAccount`, `UsageLimit`, `CreditBalance` and
  `querymt::plugin::account::parse_rfc3339_utc`.
- **The embedded dashboard is served gzipped and cached.** `qmtcode
  --dashboard` embeds the QueryMT Desktop web assets gzipped (level 9,
  reproducible): the wasm drops from 17.6 MiB to 7.2 MiB in the binary and on
  the wire. Gzip is used because browsers accept it over plain HTTP from
  another machine on the LAN, where Brotli and Zstandard are only offered to
  secure origins. Responses carry `Content-Encoding: gzip` (decompressed for
  clients that do not accept gzip), `Vary: Accept-Encoding`, `Cache-Control:
  no-cache` and an `ETag`; a matching `If-None-Match` gets `304 Not Modified`,
  so reloading the page transfers no assets until qmtcode itself changes.
  Assets from `QMT_UI_DIST` are gzipped the same way.
- **`dashboard-server` feature for `querymt-agent`.** The dashboard server code
  (dashboard routes, the same-origin ACP guard, asset serving and qmtcode's
  `--dashboard`) without the embedded UI: it serves a placeholder page and
  never builds the QueryMT Desktop web wasm. `dashboard` now means
  `dashboard-server` plus the embedded UI and is otherwise unchanged. The
  `t-agent`/`cl-agent` aliases and `test-agent.yml` use `dashboard-server`, so
  they no longer need a `QMT_UI_DIST` fixture; the CI fixture is removed.

- **Lean 4 support in the code index.** `.lean` files are now accepted by
  `index`, `get_symbol`, `get_function`, `find_symbol_references` and
  `replace_symbol`, and yield symbol records in the repository knowledge store.
  Declarations map to the usual kinds (`def`/`theorem` functions, `structure`,
  `class`, `inductive`, `instance`, `axiom`, `example`, macro commands).
  Namespaces nest their declarations, symbols are addressable by dotted
  qualified name (`Geometry.dist`), and a declaration's range covers its
  attributes. The `index` outline gains a `theorems` section for top-level
  `theorem`/`lemma` declarations (Lean only; other languages are unchanged).
  The grammar is `Julian/tree-sitter-lean`, pinned by git revision. API:
  `querymt_agent_index::symbol_index::outline_projection::symbols_to_sections`
  takes a new `language: &str` argument (**BREAKING** for direct callers).
- **`qmacp` and `qmcp` live in this workspace.** The ACP client CLI (`qmacp`,
  `crates/qmacp`) and the MCP-to-ACP bridge (`qmcp`, `crates/qmcp`) moved from
  their separate repositories, follow the workspace version, and are built for
  every platform and attached to stable and nightly releases. The qmacp agent
  skill moved to `skills/qmacp`. Use `qmacp mesh` to inspect directional sharing,
  manage grants and quotas, and wait for access changes.
- **llama-cpp: LoRA adapters.** New provider option `lora`, a list with one
  GGUF adapter (`path`: local file or Hugging Face `<repo>:<selector>`,
  `scale`: finite float, default `1.0`, `0` disables). The adapter is loaded
  with the base model and applied to chat, streaming, completion, tool-call,
  multimodal and speculative (target) generation. Changing the adapter path
  reloads the model; changing only the scale does not. New exports
  `LoraAdapterConfig`, `LoraScale` and `LoraScaleError`.
- **Skill discovery follows symbolic links.** A skill folder, or a category
  folder holding skills, that is a symbolic link is now offered wherever the link
  points. A broken link or a link loop is reported as a skill problem and no
  longer hides the other skills of that folder, and a single unreadable entry no
  longer fails a refresh. Supporting files of a linked skill are read from the
  link target and may not leave it; links inside a skill folder are listed with
  the skill's files. A source folder that is a dangling link is reported as a
  problem. A skill definition must be a regular file of at most 1 MiB (a link to
  a pipe or device no longer blocks a refresh), and a `SKILL.md` placed directly
  in a global or project source folder is no longer treated as a skill. A
  configured `skills.paths` entry may still point at a single skill folder.
- **`nested_depth` in every skills table** (`[agent.skills]`, a delegate's
  `skills` table, the deprecated `[planner.skills]`): how many directory levels
  below a project `.agents/skills` folder may hold a skill directory. Integer
  from `1` to `16`, default `4`; `1` means direct children only. Any other value
  fails configuration loading with an error naming the key. Other skill sources
  accept direct children only, as before.

- **Skill problems are announced to the client.** A skill that is found and not
  offered (a malformed definition, a broken or looping link, an unreadable entry,
  a duplicate ID, an unreadable source folder) is recorded per workspace and, for
  a client that advertises notice support, announced as an ACP `notice` with
  severity `warning`, a title with the count, a description listing at most 10
  `<path>: <message>` lines, and the complete list in
  `_meta.querymt.skillProblems` (items with the string fields `path`, `source`,
  `kind` and `message`). It is sent before the first model request of a session
  and again only when the set changes; a set that became empty is announced once
  with severity `info` and an empty array. It is live only and never replayed.
  New live-only event `AgentEventKind::SkillProblemsChanged`
  (`skill_problems_changed`) with the typeshare type `SkillProblemInfo` (follow-up
  for querymt-desktop), and `replay::SKILL_PROBLEMS_META_KEY`.

- **Providers declare prompt-cache support; new `[agent.execution.prompt_cache]
  ttl_secs`.** `ChatCapabilities` has a new `prompt_cache` field
  (`explicit_breakpoints`, `max_ttl_secs`), `Copy` and defaulted, so a plugin that
  omits it reads as declaring nothing. New exports `PromptCacheCapabilities`.
  `ttl_secs` (0 to 86400, default 0 for the provider's default) sets the lifetime
  of the agent's default cache hints, capped at the provider's `max_ttl_secs`.
  Anthropic declares 3600 and OpenAI Responses, on a model and endpoint with
  breakpoint support, 1800. A value out of range, not an integer, or an unknown
  key in the table fails the load naming the key.

- **`ChatProvider::output_provenance` and `HTTPChatProvider::output_provenance`.**
  A provider can state the `ChatOutputProvenance` (provider, protocol, model,
  endpoint) it stamps on its output; the default is `None`. `ValidatedLLM`,
  `ToolEnabledProvider`, `LLMProviderFromHTTP` and `MeshChatProvider` forward
  it, `RemoteChatProvider` reports `None` (the provider contract carries no
  provenance), and the OpenAI (Responses mode), xAI (Responses path) and Codex
  providers implement it. The plugin contract is unchanged, so an Extism
  provider reports `None`.

- **ACP: subagent updates for delegations.** For a client that advertises
  `clientCapabilities.subagents`, a delegated child session is announced on the
  parent session with a `subagent_update` (title = target agent, description =
  objective, `running` while the delegation executes, verifies or finalizes,
  `idle` once it ends, `_meta.querymt.stage`, model, node and timestamps), before
  any event of the child. The delegate tool call gains a `session` reference to
  the child. Load snapshots carry `subagentUpdates` and `session/load` replays one
  `subagent_update` per child. The `querymt/session/delegationUpdate`
  notification and `delegationUpdates` are still sent for now, and are removed
  with the desktop switch.

- **ACP: session cursors and fork at a cursor.** For a client that advertises
  `clientCapabilities.session.cursors`, the agent sends a `cursor_update` after
  each user message, agent message, thought, tool call and compaction, live and
  on replay. Ids are derived from the anchor, so they are the same after a
  reconnect or restart. `session/fork` accepts `cursorId` (messages only; an
  unknown, foreign or non-forkable cursor is `-32602` and creates no session),
  which takes precedence over `_meta.querymt.message_id`. Forking a remote-hosted
  session is now done by its owner node. The load snapshot
  (`querymt/sessionLoadSnapshot.v1`) and each `querymt/session/history` page
  carry the cursors of the events they hold in `cursorUpdates`, with the ids
  replay announces; a client without `session.cursors` gets no `cursorUpdates`,
  and one without `compaction` gets no compaction cursors.

- **ACP: `PromptResponse.usage`.** `session/prompt` reports the token counts of
  the execution cycle that answered the prompt (input, output, reasoning, cache
  read and write, and their sum), on every stop reason, and omits it when no
  provider reported usage.

- **ACP: `session/cancel` on a delegation child.** Cancelling a child session
  while its delegation runs cancels that delegation, as a cancel requested by the
  agent does.

- **`/worktree merge`: merge a top-level worktree into its source checkout.**
  `/worktree merge [id] [--commit <rev>] [--archive|--remove]`, the
  `querymt/worktree/merge` extension method, `AgentWorktrees::merge` and
  `agent.worktrees.merge(...)` (Python) snapshot the worktree's working state, or
  take a chosen retained result or commit on the worktree branch, and land it as
  one squashed commit on the source checkout's current branch. Only the
  baseline-relative delta is committed, so uncommitted files a dirty source
  contributed to the baseline are not swept in. It runs the same native pipeline
  as accepting a delegate result: refusal on local edits, the repository's commit
  hooks with no bypass, compare-and-swap branch update and crash recovery.
  Refusals carry stable codes (`merge_conflict`, `touches_local_changes`,
  `source_missing`, `source_active`, `commit_not_on_workspace_branch`, ...) and
  the offending `paths`; Python's `WorktreeError` gains `.paths`. `--archive` and
  `--remove` run after the source contains the result, and a failure there never
  undoes the merge. See "Merging a worktree" in the worktrees guide.

- **New crates: `querymt-agent-protocol-types` and `querymt-agent-session-core`.**
  `querymt-agent-protocol-types` (`crates/agent-protocol-types`) holds the plain
  wire types clients consume (agent events, the load snapshot payload, accounting
  and history-window payloads, input-state notifications, the shared replay
  projection). It has no async runtime and builds for `wasm32-unknown-unknown`;
  the old `querymt_agent_core`, services and runtime paths re-export it.
  `querymt-agent-session-core` (`crates/agent-session-core`) is a pure,
  deterministic reducer from the load snapshot, ACP `session/update`
  notifications, older-history pages and client observations to a conversation
  view (turns that are runs, entries with stable ids and revisions) with change
  reports and borrowed reads; querymt-gpui uses it natively. Both are in hakari
  `[final-excludes]`. `querymt` builds for `wasm32-unknown-unknown` without
  default features (`which` is now optional, enabled by `mcp`). A WebAssembly
  build and release artifact of the reducer was dropped from the plan.

- **ACP: run identity and gap-free loads (QueryMT extensions on v1).** New
  extension notification `querymt/session/stateUpdate` (`sessionId`, `state`
  `running` / `requires_action` / `idle`, `runId`, `stopReason`), sent for every
  run transition in order and not coalesced; message, thought, tool call and
  compaction updates carry `_meta.querymt.runId`, live and on replay; the
  `session/prompt` response carries `_meta.querymt.messageId`. On `session/load`
  the agent holds live updates from before it reads the history, drops those at
  or before the cut point, sends the text of a message still streaming at the
  cut as one chunk, and then sends the current run state, so a load no longer
  loses or repeats events (local and remote-hosted sessions). Every load
  snapshot carries the whole-session `summary`, and a model change sends a
  `session_info_update` with `_meta.querymt.contextInvalidated` and the new
  model. The live `completed` compaction update carries its summary, and replay
  sends the todo plan once as a `plan_update` for plan-operations clients.
  Clients that ignore unknown notifications and `_meta` keys see no change.

- **A delegate can run in an earlier delegate's worktree (`handoff_from`).** The
  `delegate` tool takes an optional `handoff_from`: the id of an earlier isolated
  delegation of the same session. The new delegate session takes over that
  delegation's worktree by ownership handoff (the compare-and-swap transfer
  `/worktree handoff` uses): same checkout, branch, baseline and edits, no
  worktree allocated, the previous owner becomes read-only (`owner_transferred`)
  and the new delegate session is a delegate of the requesting session (fork
  origin `delegation`). A refused handoff (`not_parent_session`,
  `no_isolated_workspace`, `owner_active`, unknown delegation, owner not local)
  fails the delegation before the delegate runs and changes nothing; combining it
  with `isolation = "shared"` is rejected. The worktree keeps the id of the
  delegation that created it, so `accept_delegation_result` takes that id with
  the latest result and merges every owner's edits; each retained result
  records the delegation whose completion published it (new nullable
  `workspace_results.delegation_id` column, migration
  `0042_workspace_result_publisher`), and acceptance requires that run to be
  complete, so a completed reviewer's result is accepted after a failed coder.
  A delegation holds its delegate's worktree until it reports its terminal
  state (verification, summary and result capture run after the delegate's
  turn): a handoff, archive or snapshot merge in that window is refused with
  `owner_active` instead of unloading the delegate. A delegate successor that
  fails after ownership moved to it, also after its actor started, returns the
  worktree to the previous owner, which stays writable. **BREAKING (tool and wire
  shape, additive):** the `delegate` tool schema, the `delegation_requested`
  event (`handoff_from`, omitted when unused; older events deserialize without
  it) and the `pre_delegation` hook input (`handoff_from`, `null` when unused,
  read-only for hooks) each gain an optional field. querymt-desktop can show
  "continues delegation X" for events that carry it.
- **`coder-team` example profile.** An orchestrator in plan mode that explores,
  delegates and merges (every `accept_delegation_result` asks the user), an
  isolated `coder`, a `reviewer` that takes over the coder's worktree with
  `handoff_from`, reviews and fixes in place and ends with a verdict, and a
  shared read-only `explorer`. `[dotagents]` and `[agent.workspace]` are on.
  Embedded in `qmtcode` next to `coder-delegate` and selectable there; the
  mobile catalog does not include it.
- **Additive Rust API for baseline capture statistics and linked snapshot
  stores (not breaking).** `querymt_agent_services::worktree::CaptureStats`
  (`files_read`, `bytes_read`, `objects_written`, `reused_index_entries`) is
  returned by the new provided method
  `RepositoryOps::capture_working_state_with_stats`, whose default calls
  `capture_working_state` and returns zero statistics, so existing implementors
  compile unchanged. The new provided method
  `SnapshotBackend::link_object_source(worktree, objects_dir, baseline_commit)`
  is a no-op by default; `GitSnapshotBackend` implements it. `CapturedWorkingState`
  gains no fields and no existing signature changes.
- **OAuth MCP servers of any profile can be attached by a client; `mcp_url` in
  the auth status.** The auth status entry of an `mcp:<server>` login now
  carries `mcp_url` (the declared URL; omitted for providers and by older
  agents). A client-supplied HTTP server that asks for OAuth
  (`_meta.querymt.auth`) is accepted when the agent configuration or any profile
  declares it with that name and URL; the OAuth settings still come from the
  declaration. Declarations of one name that disagree are not accepted.
  `McpConnectContext::for_agent` and `AgentConfigBuilder::with_shared_oauth_servers`
  are new. The entry also carries `mcp_profiles` (ids of the profiles that
  declare the server) and `mcp_agent_config: true` when the agent configuration
  declares it; both are left out otherwise. QueryMT Desktop uses them to mark a
  connector of the launch profile "From profile" on the start page. The profile
  runtime manager reads every profile's declarations once before it builds its
  first runtime, so a session can be resumed with another profile's connector
  before any client asked for the auth status; a profile that cannot be read
  keeps the declarations last read from it.
- **`strict_tools` in `[agent]`.** Keeps MCP servers a client attaches under the
  `tools` allow-list and the tool policy (see Behavior changes). Default
  `false`. `AgentBuilder::strict_tools` and
  `AgentConfigBuilder::with_strict_mcp_tools` set it from code.

### Changed

- **The `coder-team` profile enables repository knowledge for its explorer.** Its
  explorer gets the four `repo_knowledge_*` tools and orientation cards; the
  coder and reviewer get neither. In a checkout without `.qmt/knowledge.toml`
  nothing is read or built. The profile is embedded in `qmtcode`.

- **The "retrieval tools are excluded" warning is logged per runtime.** It is
  emitted only when no agent of the runtime, root or delegate, can use
  `repo_knowledge_query` and `repo_knowledge_get`, not for every session of an
  agent that does not list them.

- **BREAKING: qmacp and qmcp use a full `ws://` or `wss://` URL as given.** A URL
  without a port no longer gets port 3030 and a bare or `/` path no longer becomes
  `/acp/ws`; a missing port is the scheme default. Only the `HOST[:PORT][/PATH]`
  shorthand is completed. This applies to `qmacp --url`, `qmcp --url` and
  `QMCP_ACP_URL`: spell out port and path, or use the shorthand.

- **BREAKING (qmacp CLI and library): errors carry a `kind`, a closed stdout stops
  the command, `caps` reports a failing QueryMT request, and `exec` has quoting
  escapes.**
  - Every error JSON object has `kind` (`usage`, `connection`, `agent_exited`,
    `rpc`, `unsupported`, `decode`, `timeout`, `output_closed`). A JSON-RPC error
    from the agent also carries `rpcError` with its `code`, `message` and `data`.
    The exit code follows the failure kind, not the message text: an RPC error
    that mentions a timeout now exits 3, an undecodable response exits 3, and a
    request deadline exits 4.
  - When stdout is closed (broken pipe), `follow`, `watch`, `prompt` and `exec`
    stop, write `kind: "output_closed"` to stderr and exit 4. Remote work is not
    cancelled. Before, they ran on and exited 0.
  - `caps` reports `querymt: null` and no `querymtError` when the agent answers
    `-32601`; any other RPC error is reported as `querymtError`, and a lost
    connection during that request fails with exit 2. Before, every error became
    `querymt: null`.
  - `exec` lines split with `argv::split`: inside double quotes `\"` and `\\` are
    escapes, backslashes elsewhere are literal, and an unterminated quote rejects
    the whole batch (exit 1). Before, a backslash had no meaning and an
    unterminated quote was accepted.
  - Library: `qmacp::error::CliError` is `#[non_exhaustive]` and gains
    `RpcResponse`, `Unsupported`, `AgentExited`, `Decode` and `OutputClosed`;
    `output::write_error` takes the target stream. Library users that match
    `CliError` exhaustively must add a wildcard arm.
  - A permission request whose params do not parse is answered with `-32602`
    instead of being left unanswered.

- **BREAKING (ACP behavior): a detached `session/load` of a remote session
  carries the last-known configuration options.** When the owner does not answer
  and the local copy is served, `configOptions` holds the mode, reasoning effort
  and model the local copy's events last recorded (it was always empty). It stays
  empty when the copy does not record all three. A client that treated an empty
  list as "detached" must read `_meta.querymt.remoteAttachment.state` instead.

- **BREAKING (Rust API, `#[doc(hidden)]`): `LocalAgentHandle::session_ref_for_agent_session`
  is now `local_session_ref`.** The name states what it does: a lookup of the
  actors registered on this agent that never consults bookmarks and never
  connects a remote owner. Operations that must reach a remote session use the
  session-operation path (`execute_session_operation`).

- **BREAKING: unknown-session errors without the `remote` feature.** Session
  operations are routed the same way in every build. An operation on a session
  that is neither stored nor bookmarked fails with `-32602` and error data
  `code: "session_not_found"` (it used to carry `{"message": "unknown
  session"}` without `remote`); match the code, not the message. A stored local
  session that is not loaded stays `-32602` "unknown session" with `remote`
  too (it was `-32603 session_resolution_failed`), and cancelling it succeeds
  without effect. A remote session in a build without `remote` fails with
  `-32602` `code: "remote_unsupported"`. `_querymt/session/undo` and
  `_querymt/session/redo` for an unknown session (or a stored one that is not
  loaded) now fail with the same `-32602` error in every build instead of
  answering `success: false` with "Session not found"; the owner's own
  refusals (nothing to redo, no snapshot backend) are still `success: false`.

- **QueryMT Desktop keeps one model per agent mode (**BREAKING**, behavior, app
  only).** Per agent and mode the app remembers the model last picked while
  that mode was current (`mode_picks` in the app's preferences, next to the
  unchanged `recent_models` and `launch_models`), from the Start page, setup, a
  session or the quick panel. Only a pick sets it; starting a session, sending
  a prompt or opening a session sets nothing. The Start page, its header and
  the quick panel show and launch the launch mode's model, else the model
  chosen for new sessions, and change it when the mode changes. Changing a
  session's mode in the app puts the session on the model it last had in that
  mode, else the mode's model, else the model it had, whatever model the agent
  moved it to; the next prompt after a switch is sent without the previous
  model's cache. A mode change made by the agent or another client does not
  make the app switch the model. A model picked in a session or in the quick
  panel is now the model of new sessions in that mode and a recent pick; before,
  only a pick on the Start page or in setup was, and the quick panel's pick was
  the panel's own. While a mode change is unconfirmed the session's model
  control is busy. The model picker lists "Recent" (current model first, then
  the last five picks), starts on the previous model, keeps the highlight on
  its model when the list changes, follows the mouse, and searches as one flat
  list ordered by match quality. Shift+click on the quick panel's model swaps
  to the previous recent pick. No agent, ACP or config change.

- **QueryMT Desktop's palette is split into sessions and commands
  (**BREAKING**, keyboard, app only).** Cmd/Ctrl+P now switches sessions: it
  lists the top-level sessions of every connected agent (not only the
  sidebar's), most recently shown first, with the highlight on the previous
  session, so Cmd/Ctrl+P, Enter returns to it. Cmd/Ctrl+Shift+P (or typing `>`)
  runs commands: Actions, Slash commands and Go to, never sessions. `/` lists
  the open session's slash commands and subcommands only. The search's first
  character sets the scope; a hint line names the prefixes. Cmd/Ctrl+P no
  longer lists actions, pages or slash commands until `>` or `/` is typed. On
  the web a browser may keep Ctrl+Shift+P; commands stay reachable with
  Ctrl+P and `>`. No agent, ACP or config change.

### Behavior changes

- **BREAKING: `[agent.delegation] max_parallel` limits delegations per parent
  session, not per runtime.** Before, every session of a profile shared one set
  of slots, so with the `coder-team` profile (`max_parallel = 2`) four busy
  sessions made each other's delegations wait for minutes. Now one session
  runs at most `max_parallel` delegations at once, further ones of that session
  queue, and sessions never wait for each other. A delegate that delegates
  counts as its own parent session. The deprecated `[quorum]
  max_parallel_delegations` behaves the same. Key names, type, default (5) and
  validation are unchanged and no config edit is needed. More delegations can
  run at once across sessions, so provider load and rate limits can rise; lower
  `max_parallel` for a stricter limit.
- **MCP servers a client attaches are no longer hidden by the agent's `tools`
  allow-list.** A client-supplied server whose name no agent-provided server
  uses has its tools and skills offered although `tools` does not list them
  and although the policy is built-in only; before, they were all left out as
  `denied`. The deny list still applies, and a client server with the name of
  one of the agent's own servers keeps the agent's rules. Set
  `strict_tools = true` in `[agent]` for the old behavior. `ToolConfig` gains
  the fields `attached` and `strict_mcp`.
- **A tool call runs the tool that was offered for its name.** Dispatch applies
  the tool policy the way the offered list does: under a built-in-only policy,
  a tool an attached server offers runs on that server even when an agent
  server provides the same name, and under a provider-only policy an MCP tool
  named like a built-in runs instead of the built-in. A call of a name no
  included source provides (also one an older `tool_updates` list still
  offers), or that a provider listing its tools does not list, gets the error
  result "tool 'x' is not available" and does not run; before, it could run a
  tool the policy excluded or go to the provider. Parameter validation and
  scheduling (execution class, declared file access) follow the tool that runs.
  A call also stays on the server and definition its model request offered:
  when that server stops listing the tool mid-run, the call is not available
  instead of running on another server that provides the name.
  `ToolsAvailable` is no longer repeated after a server change that left the
  offered tools the same.
- **A run no longer ends while a delegation suspended by a steer is still
  owed.** A steer during a delegation wait suspends the wait; if the model then
  answers without a tool call, the run now waits for the suspended delegations
  instead of completing, and the model receives their results. Before, the
  run completed and a result arriving later never reached the parent's
  conversation. A new steer during that wait suspends it again as before;
  cancelling the run ends it. With `wait_policy = "any"`, that wait ends on the
  first result and the delegations it did not report stay owed: the next run end
  waits for them too.
- **Delegate summaries count tool calls instead of listing them.** The
  `Tools used:` list (one line per call with its path, URL or command) is
  replaced by `Tool calls: N`; files modified, patches and the delegate's final
  reply are unchanged. The list made up 20-50% of large delegation results in
  the parent's context.
- **`coder-team` profile: budget-sized chunks, a deviation ledger and worktree
  cleanup.** The orchestrator's loop moved from the plan-mode reminder into its
  system prompt (`prompts/coder_team_orchestrator.md`), so it applies in every
  mode. A coder gets all remaining task groups and stops at its context warning
  (now 30%) with a `Handoff` note for the next coder
  (`prompts/coder_team_coder.md`). Coders record deviations from the plan in
  `openspec/changes/<change>/deviations.md`; the reviewer rules on each one and
  its verdict tags open reasons `NEEDS-CODER` or `NEEDS-USER`; the orchestrator
  merges only on PASS and asks the user about spec-level deviations. A
  whole-change review closes an OpenSpec change. `max_parallel` is 2 and
  merged worktrees are removed (`after_accept = "remove"`).
- **BREAKING (hooks): context hook `trigger` is `after_compaction` for the first
  request after a compaction (was `user_prompt`).** The `trigger` values are now
  `user_prompt`, `after_tool_batch` and `after_compaction`, read from the newest
  stored message that is neither a tool record nor a notice-only message. Hooks
  that match `trigger` exhaustively must handle the new value. See
  `docs/docs/agent/hooks.md`.
- **Delegation handoff seeds the previous owner's compaction summary when the
  work is continued.** A delegate that takes over a worktree by `handoff_from`
  starts with the previous owner's latest compaction summary (no model
  request) when the previous owner's delegation failed or was cancelled, or
  the new delegate runs the same agent. A different agent after a completed
  delegation is unchanged. A summary the previous owner worked past is
  labelled as older. `WorktreeOwnershipTransferred.summary_seeded` is `true`
  for such a handoff; if the summary cannot be stored the delegation fails
  before the delegate runs. The delegation planning brief also reuses the
  parent's compaction summary when only notices, tool records and the
  `delegate` call follow it. See `docs/docs/agent/delegation.md`.
- **BREAKING (hooks): `pre_compaction` and `post_compaction` run for worktree
  handoff summaries, with `trigger = "handoff"`.** A `/worktree handoff` summary
  (every management surface) now goes through the compaction pipeline: a
  `pre_compaction` hook can block it (the handoff is refused with the new code
  `summary_blocked`, and nothing is created) or supply it, `post_compaction` can
  append to it, and the previous owner's active task is added. When the owner's
  latest compaction summary is current (only notices and tool records follow it)
  it is seeded without a request and without hooks. Hooks that match `trigger`
  exhaustively must handle `handoff`. `HandoffHost::summarize` returns a
  `HandoffSummary` (`Empty`, `Summary`, `Blocked`). See
  `docs/docs/agent/hooks.md` and `docs/docs/agent/worktrees.md`.
- **Isolated delegation starts faster, and its startup is traceable.** The
  time between the `delegate` tool and the delegate's first prompt (3.4 s on a
  1,934-file checkout in one trace, none of it visible) is cut and attributed:
  - Baseline capture reads only what changed. A tracked file whose stat data
    matches its index entry, and that is not racily clean, reuses the entry's
    object id and is not read; modified, flagged, converted and untracked files
    are still read. A blob is hashed before it is written and an object the
    repository holds is not written again. The baseline still holds raw
    working bytes and on-disk modes.
  - Capture validation compares stat fingerprints (HEAD, index entries and the
    stat data of captured and untracked paths) and re-hashes recently modified
    files, so an attempt makes one capture instead of three. A change to HEAD,
    the index or a captured path during capture is still detected and retried
    or rejected as before.
  - The snapshot store of a managed workspace is linked to its source
    repository (below), so the first snapshot does not rewrite the baseline.
  - Lock-file and gate filesystem work no longer runs on the Tokio worker
    threads.
  - New spans, each with the counts that explain its duration:
    `delegation.claim` (`attempts`), `delegation.queue_wait`,
    `delegation.admission` (`authority`), `delegation.resolve_parent` (`bound`),
    `delegation.allocate_workspace` (`workspace_id`, `handoff`),
    `delegation.start_hook` (`contexts`), `worktree.lock.wait` (`lock`,
    `checkout`, `polls`), `worktree.capture` (`attempts`, `files_read`,
    `bytes_read`, `objects_written`, `reused_index_entries`, `racy_rehashed`),
    `worktree.capture.manifest` (`paths`), `worktree.provision`
    (`workspace_id`) and `worktree.checkout` (`files`).
    `delegation.summarize` now records `history_messages`, `summary_bytes`,
    `strategy` and an `outcome` (`injected`, `rejected`, `timeout`,
    `skipped`). See `docs/docs/agent/worktrees.md`.
  No configuration key, tool argument, ACP shape, session database schema or
  stored format changes; baselines, results and undo behave as before.
- **Snapshot stores of managed workspaces gain `objects/info/alternates` and
  `qmt-baseline` (not breaking).** The store lists its source repository's
  object directory as an alternate and names the workspace's baseline commit in
  `qmt-baseline`; it stays a plain Git object store that `git` can read. Only
  objects reachable from the baseline are deduplicated against the source;
  everything else, including content the delegate staged or committed and every
  file of 16 MiB or more, is written to the store itself. The store is linked
  when a managed session is created, handed off, forked, loaded or resumed, so
  existing managed workspaces are linked the next time their session is loaded
  or resumed; objects already in the store stay valid. A store stays
  self-contained when the source uses a different object format (SHA-256), and
  a busy store is linked on a later load. Sessions without a managed workspace
  are unchanged.
- **The `coder-team` profile no longer writes a planning summary before each
  delegation.** Its `[agent.delegation.summary]` is kept but set to
  `enabled = false`. The summary was an extra LLM call on every delegation's
  critical path (12-15 s per delegation in traces), and with the default
  `max_tokens = 2000` the brief was cut off and discarded, so delegates never
  received it. Delegates still get the objective, context and constraints
  written in the `delegate` call, and the result handed back to the
  orchestrator is unchanged (it never used this summary). Set `enabled = true`
  in a copy of the profile, with a larger `max_tokens`, to bring it back.
- **BREAKING (behaviour): a session reads the slash commands of its own
  folder.** Fixes `/` not offering, and `/explain` not running, the
  `.qmt/commands/*.md` of the folder a session was opened in (a `qmtcode`
  started with its embedded config has no startup directory, so no ordinary
  session saw any project command). A session outside a managed worktree now
  uses the project commands of its project root, the Git root of its working
  directory or the folder itself outside Git, for both the advertised catalog
  and prompt expansion; an idle session re-resolves from its stored folder the
  same way. It no longer uses the startup directory's project commands: a
  command that exists only there is not offered in sessions started elsewhere,
  and `/deploy` runs the session folder's `deploy.md`, not the startup
  directory's. A session without a working directory, an agent with command
  discovery off, and managed worktree sessions are unchanged. Folders above
  the project root are never searched.
- **BREAKING (ACP behaviour, additive): command files are read without a
  restart, and `available_commands_update` can arrive mid-session.** Adding,
  editing or removing a `.md` file in `~/.qmt/commands` or in an open
  session's `<project root>/.qmt/commands` updates the session's next prompt
  and sends its clients an `available_commands_update` with the complete
  command list, built-ins included. New ephemeral event
  `AgentEventKind::SlashCommandsChanged { commands }` (never journaled, not
  replayed); `AgentEventKind` is `#[typeshare]`, so generated types change.
  Configured `slash_commands.paths`, a `.gitignore`d `.qmt/commands` and a
  `~/.qmt/commands` created after the agent started are read at the next open
  or start. querymt-desktop follow-up: regenerate the typeshare types and
  accept `available_commands_update` at any time.
- **QueryMT Desktop: button label on light accent presets.** On QueryMT Light
  the label on the Teal, Green and Amber accent presets is now black (it was
  white, 1.9 to 2.5:1 contrast with those fills). A preset's label keeps the
  theme's own colour when it has at least 3:1 contrast with the fill, and is
  black or white otherwise.
- **BREAKING (ACP wire shape, additive): worktree merge.** New extension method
  `querymt/worktree/merge` (`{workspace_id|session_id, commit?, archive?,
  remove?}`; `archive` with `remove` is `invalid_options`); the native
  `/worktree` usage text lists `merge`; `worktree_command_completed` can carry
  `command = "merge"` and its reply is durable and replayed on load; the
  workspace capability metadata gains `merge: true`; merge refusals add `paths`
  to the error data. Clients should offer "Merge into source" when `merge` is
  advertised.

- **BREAKING (journal and typeshare, additive): `worktree_archived` carries the
  merge.** The event gains an optional `merged` field (`ArchiveMerge`: `outcome`,
  and `commit` and `branch` when present), set when a session merges and archives
  its own worktree, so the replayed archive update states the merge outcome.
  Consumers of the generated types (querymt-desktop) need the new field.

- **BREAKING (Rust API): `OwnerHost` gains `ensure_idle`, and `announce_archived`
  takes the merge.** Out-of-tree implementors of
  `querymt_agent::worktree::OwnerHost` must implement `ensure_idle` and accept the
  new `merged` argument; `WorktreeOpError` gains a `Refused` variant. In-tree
  implementors are updated.

- **BREAKING (ACP wire shape, additive): `session/list` reports each session's
  plans.** Entries for local sessions with a todo list carry the top-level
  `_meta` key `querymt/plans`, an array with one `items` plan
  (`planId: "querymt-todos"`) holding the same entries a `plan_update` would
  carry; sessions without a todo list omit it. The current todo plan is now
  persisted per session (session database migration `0041_session_todo_plans`,
  which backfills existing sessions from their last `todowrite`). After a
  `todowrite` changes it, connections where the session is active get a
  `session_info_update` whose `_meta` sets `querymt/plans` (`null` when
  emptied), and every connection gets the new extension notification
  `querymt/session/plansChanged` (`session_id`, `plans`), listed in the control
  capabilities. Each connection announces independently and skips plans it
  already announced. A rewind that removes the session's last `todowrite` (when
  the prompt after an undo starts) restores the earlier plan and announces it
  the same way, through the new transient event
  `AgentEventKind::TodoPlanRestored`, and `todoread` returns the restored
  list. A connection that loaded a session by replay is sent `plan_removed`
  when the list is later emptied, and a connection that falls behind the event
  stream catches up from the stored plans (new `ViewStore::get_session_todo_plans`,
  default unsupported). New field `SessionListItem::todo_plan`; new typeshare type
  `SessionPlansChangedNotification` (follow-up for querymt-desktop). Clients
  that ignore unknown `_meta` keys and notifications are unaffected.

- **BREAKING (ACP): a delegation that fails or is cancelled fails its delegate
  tool call.** The delegate tool call ends `completed` when the delegation is
  accepted. For a client that advertises `subagents`, a delegation that later
  fails or is cancelled now sends a final `tool_call_update` with status
  `failed` for that call, live and on replay. Clients without the capability see
  no change.

- **BREAKING (ACP): a `session/fork` of a remote-hosted session, and a fork
  `message_id` that is not in the source session.** A fork of a session hosted
  on another mesh node is created by that node and recorded locally as a remote
  session; it used to fail with `source session not found`. Workspace options in
  the fork's `_meta.querymt.sessionWorkspace` are rejected with `-32602` for a
  remote source. A `_meta.querymt.message_id` that is not a message of the source
  session is rejected with `-32602`; before, the store accepted a message of
  another session.

- **Active time is run time, in the summary and on state updates.** The
  whole-session summary of a load snapshot carries `activeMs`: the sum, over
  the session's ended runs, of the time from `RunStarted` to `RunCompleted`
  (paired by run id, over the whole journal; a run still active is reported
  by the runtime status's `run_started_at_ms`). `querymt/session/stateUpdate`
  carries `atMs`, the event's timestamp in milliseconds, on every transition
  the agent derives from an event; the current-state sync after a load has
  none. The session reducer reports both as `SessionHeader.active_time`.

- **A replayed compaction is sent where it happened.** On a load without a
  snapshot the agent used to send every finished compaction before the whole
  conversation. It now sends each one at the position of the event that
  settled it, between the messages around it. A compaction without an id is
  still paired with its start, and the todo-list, tool-kind and workspace
  announcement rules are one projection
  (`querymt_agent_protocol_types::replay`) shared with the session reducer.

- **Compaction updates carry their token counts.** Live, in a history replay
  and in a load snapshot's projection, a `compaction_update` has
  `_meta.querymt.compaction.tokensBefore` (the last context measurement before
  the compaction started, or its token estimate when there is none) and, once
  known, `tokensAfter`. A count that is not known is omitted. The session
  reducer merges `_meta` key by key, so a later update that adds `tokensAfter`
  keeps `tokensBefore` and the run id.

- **The replay identity of a stored reply comes from the provider.** The agent
  used to complete the protocol and endpoint a reply is replayed against from
  the latest stored reply of the same provider and model. When the provider
  states its provenance it now uses all of it (provider, protocol, model and
  endpoint, whatever alias the session configuration gives the provider), so
  after the configured endpoint changes a reply stamped at the old endpoint is
  sent in portable form (no encrypted reasoning or signatures). A stored reply
  with no provenance (stored before provenance existed) is also sent in
  portable form to such a provider, instead of being matched on provider and
  model alone (`OutputTarget::fallback_provider_model` is off for a stated
  identity). Providers that state nothing keep the old completion and the old
  comparison. OpenAI Responses streams are now stamped with the configured
  endpoint, like their non-streamed replies; before, a streamed reply carried an
  empty endpoint and never replayed natively.
- **A run resolves its model once, before any middleware hook.** When the
  session's provider cannot be built (after the provider-setup retries) the run
  fails with the provider-initialization error before any middleware hook runs
  and before any model request, with the user's prompt already in the history;
  no pre-turn snapshot is taken for it. Hooks therefore always see the model's
  real profile. Native `/compact` with a provider that cannot be built still
  runs the `pre_compaction` hook first: a summary the hook supplies is stored
  without a provider, and so is a compaction policy that names another working
  provider. When the summary has to come from the session's own provider, it
  fails with the provider failure before the `compaction_start` event, instead
  of an internal error after it (an empty conversation still answers "nothing
  to compact" without a provider). The
  `agent.execution.provider_init` span is a child of `agent.prompt.execute`.
  The tools a run offers are still collected for every request, so an MCP
  server's `tools/list_changed` still takes effect mid-run.
- **BREAKING (config semantics, compaction): provider errors during compaction
  follow `[agent.execution.rate_limit]`.** `[agent.execution.compaction.retry]`
  (`max_retries`, `initial_backoff_ms`, `backoff_multiplier`) now applies only to
  a reply the agent rejects as a summary (empty, refused or cut off). A provider
  error is retried only when it is retryable (an overloaded or rate-limited
  provider, a 5xx status, a lost connection), after the wait the error calls for
  (the provider's own delay, `transport_wait_secs` or `default_wait_secs`), for
  at most `max(1, rate_limit.max_retries)` requests, and the run's cancellation
  stops the wait. A rejected credential or an invalid request fails the compaction
  after one request; before, it was retried `compaction.retry.max_retries`
  times. A request timeout is still not retried. No key is added or removed.
  A compaction can now send up to `(compaction.retry.max_retries + 1) ×
  max(1, rate_limit.max_retries)` requests (12 with the defaults, 4 before);
  each is in the cost accounting. A response stream that closes before its
  terminal event is a lost connection and is retried like one (it used to count
  as a rejected summary). A request timeout is recorded as a failed attempt.
  Cancelling stops a request in flight, also while its stream is open, keeps the
  usage it had reported, and a summary that finishes after the cancel is not
  stored. The same retry-wait events as for a model request
  (`llm_retry_wait`, `rate_limited` and their resume events) are now sent during
  a compaction. A compaction request span (telemetry) carries
  `gen_ai.request.attempt` and its events. `querymt-desktop` should confirm that
  retry notices during a compaction render like those of a model request. The
  public `compaction::RetryConfig` (re-exported as `CompactionRetryConfig`) is
  removed. `SessionCompaction::process` and `process_with_instructions` are one
  method, `process(messages, max_prompt_bytes, instructions, &CompactionDispatch)`;
  `CompactionDispatch { provider, config, cancel, ledger }` carries the provider,
  the `&AgentConfig`, the `CancellationToken` and the `DispatchLedger`. The model
  and the session of a compaction request (and its span) are now the ledger's
  (`AttemptOperation::model()` / `session_id()`), no longer a `model` argument
  and the first message's session. Retry-wait events of a compaction are
  written to that initiating session (an empty or blank history session used to
  send them to session `""`).
- **Fix (compaction): `[agent.execution.compaction]` `provider` and `model` now
  choose where the compaction request goes.** Before, both were only labels:
  the request always ran on the session's model, while the cost accounting, the
  pricing and the span named the configured `model`, so a cheaper compaction
  model was charged at its rates for a request that ran on the session's model.
  `model` alone is that model on the session's provider (and mesh node);
  `provider` is resolved like any provider and needs a `model` (the session's
  model belongs to another provider), otherwise the compaction fails before a
  request is sent. The session's own settings (system prompt, reasoning effort,
  local-model options) are not carried over to another model. A configuration
  that set only `provider` used to be accepted and is now refused when it
  loads (see the hooks entry below). The worktree handoff summary follows the same policy, and a
  price-limit refusal of it is reported as such (`summary_failed`, "price limit
  reached") instead of as a provider failure. `AttemptOperation` gains
  `model()` / `session_id()`.
- **BREAKING (hooks, compaction): `pre_compaction` and `post_compaction` name
  the compaction model.** Their `model` was the session's model even when
  `[agent.execution.compaction]` sent the request elsewhere; it is now the model
  the summary is requested from, and both payloads gain `provider`.
  `post_compaction` also gains `summary_source` (`model` or `hook`). The
  committed input schemas set `additionalProperties: false`, so a hook that
  validates its stdin against the old schema rejects the new fields.
  `compaction.provider` without `compaction.model` is refused when a
  configuration file loads (`agent`, `planner` and every delegate; a session
  stored by an earlier version still loads, and its compaction then fails before it starts;
  it used to be accepted and silently ignored, and
  afterwards was refused only when a compaction started); a configuration built
  in code is refused when the compaction starts, before any event or hook.
- **Fix (worktree handoff): `session/cancel` stops a handoff summary.** The
  owner's actor is unloaded for a handoff, so the cancel found nothing to stop
  and the summary kept running with the workspace held exclusively. It now
  stops the request in flight, or the provider setup that precedes it, and the
  handoff ends with the new `summary_cancelled` code, ownership unchanged and
  the workspace released. The
  summary still has no time bound beyond the retry budgets.
- **Skipped tool results are stored before the steering that skipped them.**
  When steering is applied before a tool batch starts, the stored order is now
  the assistant message with the calls, one message with the skipped results,
  then the steering message (before, the steering message was stored first and a
  load moved the results behind it, so the request a run sent differed from the
  one a reload sends). Sessions stored with the old order still load: the
  results are moved to directly after their calls, as before.
- **Token figures of a compaction use the request's estimate.** `compaction_start`
  and `compaction_end` events, the `context_tokens` that follow a compaction and
  the delegation summary budget are now the estimate of the request the history
  projects to (steering, reasoning and compaction summaries included, and the
  tool list and tool-change definitions when the session's provider takes tool
  changes as messages), where three different partial estimates were used. The
  numbers change for histories that hold any of those parts; for one with a
  4,000-byte tool-change definition the figure grows by about 1,000 tokens.
- **Duplicate-code review runs in every run that changed files (middleware
  `dedup_check`).** Before, its "already reviewed" flag was cleared only by
  `MiddlewareDriver::reset`, which no run called, so after the first review of
  a process no later run of any session was reviewed; and it continued a run
  from the last context any session had stored, so with concurrent sessions a
  continuation could carry another session's conversation. Now the review
  runs once per run that added or modified files, considers only that run's
  changes (`SessionRuntime::turn_diffs` is cleared when a run starts and when
  it ends), and continues with the reviewed session's own conversation. It is
  still opt-in (`type = "dedup_check"`) and can be turned off with
  `enabled = false`.
- **The context-usage warning is stored at most once per run (middleware
  `context`).** Before, the "already warned" state was reset whenever any
  session used a different model than the one before it, so concurrent
  sessions on different models could store a `context_usage` notice on every
  step, and a session that stayed above the threshold was warned once until
  the model changed. Now each run stores one notice, at the first request at
  or above `warn_at_percent`, and the next run warns again.
- **Scheduled runs record `run_started`.** A run started by a schedule now
  records a durable `run_started` event with `origin = "scheduled"` after the
  run lease is acquired and before its other events, with the same `run_id` as
  its `run_completed`. Before, only interactive and queued runs did. It is one
  more durable event per scheduled run. Follow-up in `querymt-desktop`:
  confirm nothing assumes `run_started.origin` is always `interactive` and
  that a scheduled run renders as a run.
- **BREAKING (Rust API, llama-cpp):** `qmt_llama_cpp::LlamaCppConfig` has a new
  public field `lora: Vec<LoraAdapterConfig>`. Struct literals must add
  `lora: Vec::new()`, or better `..LlamaCppConfig::new(model)` /
  `..Default::default()`: `LlamaCppConfig` now implements `Default` and has
  `LlamaCppConfig::new(model)`, so later new options won't break callers again.
  Config files are unaffected.
- **BREAKING (model requests, prompt caching):** the model request is now an
  append-only prefix of stored history plus one trailing request message.
  - The run objective is no longer sent with every request by default. Set
    `[agent.execution] run_objective = true` to restore it (new key, default
    `false`). When on, it is sent in the trailing message, so it no longer
    changes the cached prefix.
  - Reminders (agent mode, output limit, progress review, Stop-hook and
    task-completion messages, duplicate-call and duplicate-code guidance,
    parallel-edit and context-usage warnings, background-command notices) are
    stored once as `notice` message parts instead of being added to every
    model call. A mode reminder is stored when the mode changes, with a leave
    notice when the session moves to a mode without one.
  - Context hooks now receive durable history only (no run objective and no
    other hooks' `additional_context`). Their `additional_context` is sent in
    the trailing request message and is not stored.
  - Rollback: a session that holds a `notice` part cannot be loaded by a build
    from before this change (unknown message part kind).
- **BREAKING (provider plugins, prompt caching):** the agent now adds default
  system cache hints from the provider's declaration, not from a list of provider
  names. A provider plugin built before this change declares nothing and gets no
  default system hints until it is rebuilt against this version. `qmt-codex`
  declares nothing either: its backend rejects explicit breakpoints and the
  adapter dropped every hint, so no request changes. `qmt-openai` Responses now
  sends a 30-minute lifetime for any cache hint asking for 1800 seconds or less
  (it failed for anything but 1800) and still fails for longer.
- **Retries after transport failures wait 10 seconds, not 60.** A model request
  that fails without an answer from the provider (connection refused or reset,
  DNS failure, timeout, a stream that breaks or cannot be decoded) is retried
  after `[agent.execution.rate_limit] transport_wait_secs` (new key, 0 to 300,
  default 10; then doubled by `backoff_multiplier`). Failures the provider
  answered keep the provider's own retry delay, or `default_wait_secs` (60) when
  it gave none. Set `transport_wait_secs = 60` for the old behaviour. Rollback:
  after a revert the new key is an unknown key in `[agent.execution.rate_limit]`
  and fails the load until removed.
- **Higher starting output cap at high reasoning effort.** With no `max_tokens`
  configured and reasoning effort `high` or `max`, requests start at
  `min(64000, model output limit)` instead of `min(32000, ...)`; the ceiling for
  escalation is unchanged. An unknown output limit stays at 32,000 and an
  explicit `max_tokens` still wins.
- **Path arguments expand a leading `~`.** Every built-in tool argument that
  names a file or directory (`path`, `file_path`, `root`, `paths`, and `workdir`
  of `shell`) treats `~` and `~/...` as the home directory of the user running
  the agent. Before, the path was taken relative to the working directory, so
  `~/x` named a directory called `~`. `~name/...` and a `~` that is not first are
  unchanged. Approval prompts and file-conflict detection use the expanded path;
  the arguments stored in the assistant message are not rewritten. If no home
  directory is known the call fails with an error naming the argument. New
  `ToolContext::resolve_path_arg(arg, value)` (default method; `resolve_path`
  calls it with `path`); `resolve_target` in the built-in helpers takes the
  argument name and returns a `Result`.
- **Fewer exported spans by default (telemetry).** Actor message dispatch spans
  (`kameo`, about 60% of exported spans) are no longer exported unless
  `QMT_TELEMETRY_LEVEL` names `kameo` (for example `info,kameo=info`), and
  eleven per-step bookkeeping spans (`middleware.driver`, `middleware.phase`,
  the `agent.execution.middleware.*` spans, `agent.tool.side_effects`,
  `agent.request.cache_breakpoints`, `model_inventory.get_snapshot`,
  `function_index.remove_file`) are exported only at `debug`. Model request and
  tool call spans are unchanged.
- **Model request spans report their attempts (telemetry).** The `chat {model}`
  span carries `gen_ai.request.attempt` (attempts started) and one event of that
  name per attempt that ended, with `error.type` on failed attempts. Error
  messages are not exported. `otelite retries` lists a request
  retried this way with its final attempt number (checked against a local
  otelite).
- **llama-cpp:** adjacent plain user messages are joined (with a blank line)
  before the chat template is applied, because the agent now stores notices as
  user messages and strict templates (Gemma, Mistral) reject two user messages
  in a row. Media markers keep their order; a message with several nested tool
  result images now yields one user message holding all markers.
- **Request attribution:** `llm_request_end` events carry `prefix_change`
  (`first_request`, `model`, `tools`, `system`, `history` or `none`) and
  `idle_secs`, and the model request span carries `qmt.cache.prefix_change` and
  `qmt.cache.idle_secs`.
- **Tool order:** the tool list sent to the model is sorted by name, and
  `ToolRegistry` keeps its tools in name order too, so the tool prefix is
  byte-stable between requests.
- **Tool changes inside the conversation (Anthropic):** a tool that appears,
  disappears or changes mid-session (an MCP server connecting, `tools/list_changed`,
  a changed `skill` description) no longer rewrites the prompt cache on models
  that accept in-conversation tool changes (Opus 4.8, 5 and 5.5, Sonnet 5.5,
  Haiku 5.5, Fable 5 and Mythos 5 families). The agent stores the offered tools
  as a `tool_baseline` message part (before the first request, after a
  compaction and after a model change; never sent as a message) and later
  differences as `tool_change` parts, sent as `tool_addition` / `tool_removal`
  entries with the `inline-tools-2026-09-15` beta header. The request keeps the
  baseline's tool list and records `prefix_change = "none"`. Other providers are
  unchanged. New `querymt` API: `ChatCapabilities::tool_updates` (default
  `false`, so older provider plugins keep working), `ChatInputPart::ToolChange`,
  `ToolChange`, `ChatMessage::from_tool_change`, `reject_tool_changes`, and
  `LLMProviderFromHTTP::with_name`. Rollback: a session holding a `tool_baseline`
  or `tool_change` part cannot be loaded by a build from before this change
  (unknown message part kind), like `notice` above.
- **Compaction:** the summary is followed by the session's active task, so a
  compacted session keeps its task commitment.
- **Subagents API (Rust, Python, hooks, ACP):** `Agent::builder()`,
  `AgentBuilder::subagent`, `Agent::add_subagent` / `remove_subagent` /
  `subagents` / `has_subagents` / `on_subagents_changed` /
  `subscribe_subagent_changes`; Python `Agent.create`, `add_subagent`,
  `remove_subagent`, `subagents`, `on_subagents_changed`, `SubagentError`.
  New observe-only hooks `subagent_added` / `subagent_removed`;
  `querymt/agents/changed` and the add/remove replies now carry `added` /
  `removed`. Deprecated: `Agent::single`, `Agent::is_multi`,
  `Agent::from_quorum_config*`, `Agent::builder_from_quorum_config`, and in
  Python `Agent.single` and `is_multi()` (`DeprecationWarning`).
- **BREAKING (Rust API, delegation):** every runtime has one root agent and a
  typed roster of members it can delegate to (`unify-agent-runtime`). A plain
  agent is a runtime with an empty roster and now gets the delegation service
  too. Removed: the `AgentHandle` trait and `RemoteAgentHandle`,
  `register_remote_agent*`, `AgentRegistry` / `DefaultAgentRegistry`,
  `ProtocolTargetFactory` and `DotagentsTargetFactory`, `DelegationMiddleware`
  and the `DelegationContextConfig` / `DelegationContextTiming` types and
  builder methods, `AgentQuorum*`, `QuorumBuilder`, `DelegateAgent`,
  `Agent::multi` / `Agent::quorum` / `Agent::planner`, `collect_event_sources`
  (every transport uses the root's single `EventFanout`), the services
  `ToolContext::extensions()` / `with_extension` API and its `http`
  dependency, and `skills::ApprovalMode` with `NonInteractive`. Use
  `Agent::roster()`, `add_member`, `remove_member`, `MemberSpec` and
  `AgentRoster` / `AgentId` (all in the prelude) instead.
- **BREAKING (behavior):** a skill approval requested by a protocol
  (`.agents`) target in an unattended run now waits for an answer instead of
  being refused (`skills::ApprovalMode::NonInteractive` is removed). Unattended
  runs that relied on the refusal need an explicit approval policy.
- **BREAKING (profile catalog):** the embedded `coder-delegate` profile is
  written as `[agent]` with `[[delegates]]`, so its `config_kind` is now
  `single`, not `quorum`.
- **BREAKING (mesh sharing):** Agent mesh runtimes start with no sharing grants.
  Joining a scope does not grant access in either direction. Use ACP to grant
  access explicitly. All mesh nodes must be upgraded together.
- **Mesh default access:** peers without a saved grant get the union of host
  defaults. `[mesh] lan_access` (CLI `--mesh-lan-access`, env
  `QMT_MESH_LAN_ACCESS`, Python `MeshRuntime.lan(lan_access=...)`) applies to
  peers connected from a private-network address; it defaults to `"none"`.
  `[[mesh.trust]]` scopes give holders of an offline-signed token access over
  any transport; issue tokens with `qmtcode --mesh-trust-issue`. ACP
  `getPeerAccess` reports `outgoing.source`, and the new
  `querymt/mesh/clearPeerAccess` returns a peer to the defaults. Rust:
  `MeshRuntimeConfig` has a new `access` field (**BREAKING** for struct
  literals), `AccessEdit` has a new `Inherit` variant, `GrantStore` gains
  defaulted `grant_source` and `access_defaults`, and the grant-aware wire adds
  a trust presentation exchange.
- **Mesh remote sessions with your own model:** a remote session bound to a
  model on the prompting node no longer fails with `mesh_access_denied`. The
  host sends that inference back to the prompting node, which authorizes and
  meters it, instead of checking its own model grant and quotas. Session access
  is enough to select such a model; selecting one of the host's own models
  still needs Full. A request for an actor that is not
  exported, such as one from before the host restarted, now fails as
  `ActorNotRunning` instead of an unknown message, so clients reattach. Hosts
  log refused mesh requests and denied turns with the reason.
- **Mesh model passes (third-node models):** a hosted session may be bound to a
  model on a node that is neither the session host nor the prompting peer (a
  desktop prompts an agent on a phone that uses a GPU server). Session access is
  enough to select such a model. The prompting node signs a short-lived
  **model pass** (default one hour, no renewal) that names the session host, the
  model node, the provider, the model and the session, and attaches it to the
  `Prompt` or `SubmitSessionInput` when the model node reports that it shares
  the model with it. The host runs the turn under the pass: the model node
  authorizes and meters the host's calls under the prompter's grant and
  quotas, the host checks neither its own model grant nor its own quotas, and
  removing the prompter's access on the model node stops the stream. Without a
  pass, only a peer with Full access can have the host use its own access on a
  third node; below Full, and for scheduled turns, the host refuses the turn. A
  pass that does not match the turn, and a model node that does not confirm
  that it charges the issuer (for example one that predates passes), refuse the
  turn: the host never falls back to its own access. Rust, feature `remote`:
  `querymt_remote::ModelPass`; `GetProviderContractInfo`,
  `ProviderChatRequest` and `ProviderStreamRequest` gain an optional `pass`,
  `ProviderContractInfo` gains `charged_peer` (**BREAKING** for struct
  literals), `Prompt` and `SubmitSessionInput` gain an optional `pass`, and
  `InboundAccess` gains `Handler`.
- **Mesh quotas:** Provider and model quotas apply to all shared models on Custom
  grants. Direct calls and hosted turns use the same prompt-plus-output estimate.
  Actual usage is charged even above the estimate; missing usage is charged at
  the estimate by default. Exhaustion blocks new requests but lets admitted work
  finish. Full access does not spend Custom quotas.
- Configuration: `[agent]` accepts `[[delegates]]`, `[agent.delegation]`
  (`wait_policy`, `wait_timeout_secs`, `cancel_grace_secs`, `max_parallel`,
  `verification`, `summary`) and `snapshot_policy`. `[quorum]` / `[planner]` is
  deprecated: it still loads and builds the same runtime, logs one notice per
  load, and a file mixing it with `[agent]` is rejected. See "Migrating from
  `[quorum]`" in `docs/docs/agent/configuration.md`. The shipped
  `coder_agent`, `coder_delegate`, `learning_pair` and `multi_agent` profiles
  use the new form.
- ACP: new `querymt/agents/list`, `querymt/agents/add` and
  `querymt/agents/remove` (optional `profileId`) and the
  `querymt/agents/changed` notification change the roster of a running
  runtime. Changes are not persisted. Members added this way reject `peer`,
  file system-prompt parts and `isolated` without a workspace service, and do
  not expand `${VAR}` in `api_key`. See "Changing agents while running" in
  `docs/docs/agent/delegation.md`.
- Remote agents are no longer contacted at startup. They are listed whether or
  not the peer is reachable and resolved on first delegation; an unreachable
  peer fails that delegation with an error naming the peer. Remote delegation
  sessions are marked as delegations and are not listed as user sessions. New
  mesh message `CreateRemoteDelegationSession`: nodes in one mesh need the same
  version for remote delegation. New session-database migration
  `0038_remote_bookmark_fork_origin` (nullable column); bookmarks written
  earlier have no recorded origin.
- **BREAKING (log filtering):** the agent is split into `querymt-agent-core`,
  `-index`, `-knowledge`, `-sqlite`, `-services` and `-runtime`, with
  `querymt-agent` as the facade. `log` and `tracing` targets come from module
  paths, so they gain the crate prefix: `querymt_agent::agent::remote` is now
  `querymt_agent_runtime::agent::remote`. A filter on the bare crate name
  (`RUST_LOG=querymt_agent=debug`) is a string-prefix match and still covers
  every agent crate; a filter on a deeper old path matches nothing. Update
  deeper filters (see `docs/docs/agent/mesh.md`).
- **BREAKING (Rust API):** `ViewStore` loses `get_atif`. ATIF export is a
  function over the existing audit-view query.
- **BREAKING (Rust API):** `SessionError::Database` holds a database-neutral
  `DbError` (boxed source plus a `NoRows` / `Busy` / `Other` kind) instead of
  `rusqlite::Error`, and `From<rusqlite::Error>` for `SessionError` and
  `KnowledgeError` is removed. `is_no_rows()`, `is_transient()` and the
  `source()` chain behave as before.
- Existing `querymt_agent::…` module paths keep working through the facade.
  `querymt-agent` features (`remote`, `oauth`, `plugin-loaders`, `api`) forward
  to `querymt-agent-runtime`. Session database schema, config, hooks, ACP wire
  shapes and typeshare output are unchanged.
- **BREAKING (Rust API, journal):** `querymt_agent::events::AgentEventKind` gains
  `ElicitationResolved { elicitation_id, session_id, outcome, selection }`
  (kind `elicitation_resolved`, durable) and the `ElicitationOutcome` enum
  (`accepted`, `declined`, `cancelled`). The enum is not `#[non_exhaustive]`, so
  exhaustive matches downstream stop compiling. Built-in questions, skill
  approvals and MCP server elicitations now journal how they ended; MCP form
  content is never recorded. An older binary cannot decode journals that
  contain the new event, so downgrading over existing sessions is not
  supported. Typeshare output gains the types (UI follow-up for
  querymt-desktop, not done here).
- **BREAKING (Rust API):** `ToolContext::ask_question` takes `&[QuestionOption]`
  instead of `&[(String, String)]` (`QuestionOption` moves to
  `querymt_agent::tools`; the `question` tool re-exports it).
  `SkillCatalog::bind` and the skill tool binding take the session's skill
  grant set.
- Skill approval prompts offer "Allow", "Allow for this session" and "Deny".
  "Allow for this session" skips later prompts for the same skill ID, and its
  supporting-file reads, in that session only. Configured `deny` still wins,
  non-interactive agents still fail at once, and denials and one-time allows
  are never remembered.
- An invalid skill `file` path now fails before any approval prompt, for local
  and MCP skills (a configured `deny` still reports the denial first).
- The skill registry refresh debug log now says "local skills".
- **BREAKING (Rust API):** `querymt_agent::tasks::run_verification` and
  `tasks::extract_verification_commands` are removed. Nothing called them, and
  they ran substrings of model output through `sh -c`. `TaskWatcher` is
  unchanged, and delegation's `run_verification` config option is unaffected.
- **BREAKING (Rust API):** run ids are `TurnId` end to end. `ActiveRun`,
  `SteeringInbox`, `TurnControlError`, `PromptFinished`, `RunPhaseChanged` and
  `RunObjective` carry `TurnId` instead of `String`.
  `ExecutionContext::new` now takes the run's `TurnId` and the context's
  `turn_id` is no longer optional (read it with `turn_id()`).
  `ExecutionContext::turn_id_string` and `with_turn_id` are removed, and
  `impl Default for TurnId` is removed (use `TurnId::new()`). Wire formats are
  unchanged. Hook input `turn_id` is now always a UUID: hooks inside a run
  (including native `/compact` and maintenance compaction) carry that run's id,
  and delegation hooks get a freshly generated one instead of an empty string.
- `ScheduleInfo.state` is typed as `ScheduleState`, and `PendingInputSummary`
  `delivery`/`state` as `InputDelivery`/`PendingInputState`. JSON values are
  unchanged. querymt-desktop should regenerate its typeshare output for
  `ScheduleInfo.state` and `PendingInputSummary` (UI follow-up, not done here).
- **BREAKING (mesh wire, feature `remote`):** the error arm of the
  `querymt::AdmissionRequest` reply is now a structured `AdmissionRejection`
  instead of a string. Nodes on different versions see a decode error instead of
  the rejection reason, so upgrade all mesh nodes together.
- **BREAKING (Rust API):** `WorkspaceIndexError` is replaced by `IndexError`
  (also used by `FunctionIndex::build`, `CodeSearch::search` and the workspace
  actor replies). `HooksConfig::validate`, `Hooks::new` and `Hooks::run_stop`
  return `HookConfigError` / `HookError` instead of `anyhow::Error`.
- **BREAKING: `.gitignore` applies to undo snapshots outside git repositories.**
  Before, it was ignored there, so ignored files were snapshotted and could be
  reverted by undo. `.ignore` and `.git/info/exclude` are honoured too; `.ignore`
  is the way to opt paths out.
- **Snapshot GC is supported and off by default.** `max_snapshots` and
  `max_age_days` default to unset, and nothing is deleted unless one is set.
- **BREAKING: setting `max_snapshots`/`max_age_days` now prunes and deletes old
  snapshots for the whole workspace** (before, the values were ignored).
  Undo/redo past the window fail without changing files.
- **BREAKING: `max_snapshots = 0` or `max_age_days = 0` is a config load error.**
  Remove the key, or use JSON `null`.
- Snapshots cover files of every size (the unreleased `max_file_bytes` key is
  removed; setting it is an unknown-field error). Large files are stored
  uncompressed and restored by streaming.
- New warnings for files of 64 MiB or more entering snapshots and for snapshot
  stores of 5 GiB or more, both pointing to `.ignore`.
- Undo of moved files now restores the original path. Undo and redo report
  restore failures (writes are atomic and keep permissions), and a failed undo
  still records a redo frame. That frame never deletes history and is discarded
  by the next prompt; `undo_stack` entries (`querymt/session/undoStack`, undo
  and redo responses) gain `restore_failed` so UIs can tell it apart.
- **BREAKING (Rust API):** `GitSnapshotBackend::with_snapshot_base` is public;
  `SnapshotError` gains `Io`; `GcResult` gains `deleted_objects`;
  `GcConfig` limits are `NonZero*` and `GcConfig::default()` has no limits.
- Dev note: after running a `fix/snapshot` development build, clear
  `querymt/snapshots` in the user cache dir (stores from that build may lack
  large files).
- **Undo restores files again for turns recorded since steering support.** Undo
  that can't find a turn's pre-turn snapshot fails without changing files
  instead of reporting success. A revert frame left by the broken undo can be
  removed with redo before the next prompt.
- **BREAKING: undo to a message inside a turn (for example a steering message)
  is refused.** Undo to the turn's prompt instead.
- **BREAKING (Rust API):** `snapshot::SnapshotId` is a newtype instead of a
  `String` alias, and turn ids use the new `TurnId` in `MessagePart` turn records
  and `ExecutionContext`. Stored sessions, revert frames and mesh payloads are
  unchanged.

- **BREAKING: default system cache hints cover only the first and last section,
  and the Anthropic provider enforces its cache breakpoint limits.** For
  Anthropic, Codex and OpenAI Responses the agent no longer adds a default `cache`
  hint to middle system sections; add an explicit `cache` hint to keep a boundary
  there (explicit hints and `cache_control` are never changed). The Anthropic
  provider now sends at most four `cache_control` markers per request, keeping the
  last system block, the last two messages, the first system block, then older
  messages and remaining system blocks, and logs one warning with the number
  dropped. It also raises an earlier marker's lifetime to the longest one that
  follows it (a `1h` marker no longer follows a `5m` one), so such a raised marker
  is billed at the `1h` write rate. Requests that previously failed with a 400 for
  too many breakpoints now succeed.
- **BREAKING: llama.cpp tool-call grammars use llguidance by default, and tool
  arguments are schema-aware in every format.** New provider parameter
  `grammar_backend` (`llguidance` | `gbnf`, default `llguidance`; set it in
  `[agent.parameters]` or llama-cpp provider parameters). Parameter names, value
  types, enums and required parameters now follow the tool's JSON schema in all
  six formats (Qwen3 JSON, Qwen XML-function, Ministral, LFM2, FunctionGemma,
  Gemma 4); before, only Qwen XML-function did, and the others accepted any JSON
  object or keyword list. Undeclared parameters are allowed only when the schema
  allows additional properties. An uncompilable schema falls back to a
  structure-only llguidance grammar, and a build or mid-request llguidance failure
  falls back to GBNF for the rest of the request (logged once). Set
  `grammar_backend = "gbnf"` for the previous engine.
- **llama.cpp grammars are enforced by rejection sampling**: the sampled token is
  checked and the whole vocabulary is masked only when it is rejected, also for
  speculative (MTP) decoding and thinking-budget forced tokens. Sampling with a
  fixed `seed` can produce different output than before, because a rejected draw
  consumes one extra random number.
- **llama.cpp tool calls are much faster.** A tool-call string value cost about
  0.5 s of CPU per token with GBNF on a 150k vocabulary, which left GPUs idle on
  long `write_file`/`edit` calls. llguidance needs about 0.3 ms, and GBNF text
  values are narrowed so each state has at most four alternatives (13 ms).
- **Selecting the profile's model keeps the profile's `[agent.parameters]`**
  (`max_tokens`, `n_ctx`, `enable_thinking`, sampling, ...). Previously any
  model selection, including mesh clients re-selecting the profile's own
  model, rebound the session to a configuration without them. Other models
  still start without the profile's parameters. Re-selecting the model, provider
  and node a session is already bound to is now a no-op, so a configuration set
  with `set_llm_config` survives automatic re-selection. Existing sessions are
  not repaired.
- **`agent_mode` / `plan_mode` `default`** is now applied: sessions start in the
  configured mode (it was ignored and every session started in `build`). The
  planners in `coder_agent`, `coder_delegate` and `learning_pair` now really
  start in plan mode. An unknown mode name fails the config load.
- **Hooks are enabled by default** when any are configured; set
  `[agent.hooks] enabled = false` to switch them off. An invalid hook matcher
  regex now fails the config load instead of never matching.
- **A failing `post_tool_use` hook** no longer turns a successful tool result
  into an error; the result is kept and a `hook_notice` is emitted.
- Hook tool matchers also match the server-qualified MCP name
  (`server.tool`); hook input gained `mcp_server`; hook commands get
  `QMT_PROFILE_DIR`.
- **BREAKING (storage, mesh wire): session events are delivered and replayed in
  production order.** Every event now carries a per-session `session_seq`,
  assigned when the session produces it. Each session has one ordered writer
  that persists durable events in batches (up to 64 per transaction) and
  publishes them after commit. Ephemeral deltas wait only for earlier durable
  events. Replay uses the same order as live delivery, so back-to-back events
  such as a tool-call start and end no longer swap. Relayed events keep the
  host's `session_seq`.
  - **`session/prompt` responses follow their updates.** The prompt reply
    carries an internal `event_tip`, and the connection holds the response until
    it has delivered every update of the run. The wait is released on
    disconnect, lag-recovery failure, connection close or a 30 s safety limit.
    The client-facing `PromptResponse` is unchanged.
  - **Lagging consumers recover.** The WebSocket forwarder used to stop
    delivering session updates for the rest of the connection once it fell
    behind the live buffer. The WebSocket and stdio forwarders and the remote
    relay now reload the missed durable range from the journal (the relay
    fetches it from the host) and keep receiving. Ephemeral deltas missed while
    lagging are not replayed. The recovered durable event supersedes them.
  - **Journal migration `0024_event_journal_session_seq`** adds the
    `session_seq` column and a unique index on `(session_id, session_seq)` for
    locally produced rows, and backfills existing local rows. Relayed legacy
    rows stay unnumbered.
  - **File databases now use WAL with `synchronous=NORMAL`.** The latest commits
    can be lost on power loss, but the database cannot be corrupted.
    In-memory databases are unchanged.
  - **Upgrade all mesh nodes together.** A node that does not send `event_tip`
    is treated as "no watermark", but ordering across mixed versions is not
    guaranteed. An older binary cannot read a migrated journal correctly, so
    roll back by restoring a pre-upgrade database copy together with the
    matching binary.
  - **UI follow-up:** `session_seq` is added to the typeshare types for
    `DurableEvent`, `EphemeralEvent` and `AgentEvent`. querymt-desktop should
    regenerate its types (not done here).
  - See `docs/docs/agent/event-ordering.md`.
- **Session database: read indexes and read cache.** Migration
  `0037_session_message_read_indexes` runs on start. It adds
  `idx_messages_session_order` (`messages(session_id, created_at)`) and a partial
  `idx_message_parts_prompt` (prompt and steering parts only), and drops
  `idx_messages_session`, which the first makes redundant (about 0.2 s on a
  3.6 GB database; no data changes). File-backed session database connections now
  use a 64 MiB page cache (`cache_size = -65536`) and memory-map up to 256 MiB of
  the file (`mmap_size = 268435456`), with or without migrations. Older binaries
  can still open a migrated database.


### Breaking

- **BREAKING: the llama-cpp provider resolves a quantization tag in `model` and
  `speculative.model` through Hugging Face.** `<owner>/<repo>:<tag>` no longer
  becomes the file name `<repo without -GGUF>-<tag>.gguf`; the provider asks
  Hugging Face which GGUF file the tag names and uses the answer, so
  repositories that keep each quantization in a folder
  (`UD-Q5_K_M/<name>-UD-Q5_K_M-00001-of-00002.gguf`) load. Hugging Face's choice
  is final, including for a partial tag (`Q4_K_XL` can load the `UD-Q4_K_XL`
  file); the pick is logged at info level. A model split into parts is fetched
  whole, at one repository commit, and loaded from its first part, for a tag and
  for an explicit file naming any part. A tag that resolved once keeps working
  without network. A tag Hugging Face rejects fails with its message and the
  repository's GGUF files; an inaccessible repository names `HF_TOKEN`.
  **Migration:** a selector that is not a quantization tag and only worked
  because the guessed file name existed now fails; write the file as
  `<owner>/<repo>:<path>.gguf`. `lora[].path`, `mmproj_path` and the `mistralrs`
  provider keep resolving `<repo>:<selector>` by file name. The cached-model
  list for `llama_cpp` and `mistralrs` now includes GGUF files in subfolders of
  the Hugging Face cache and shows a split model once, by its repository-relative
  path. Tags need `huggingface.co/v2/<repo>/manifests/<tag>` (or the same path on
  `HF_ENDPOINT`), which Hugging Face does not document as a contract; explicit
  files do not use it. The llama-cpp provider uses `llama-cpp-2` at its newest
  `feat/bump_llamacpp` commit.

- **BREAKING (Rust): `querymt-provider-common` model references carry a
  selector.** `HfModelRef` has `selector: HfSelector` (`File` or `Tag`) instead of
  `file`, and `impl From<&HfModelRef> for HfFileRef` is gone: use
  `HfModelRef::conventional_file_ref()` for the file-name convention, or
  `resolve_hf_model` and `download_hf_model_sync` to resolve a tag and fetch all
  parts. `CachedGgufModel::filename` is the repository-relative path, and
  `parse_gguf_metadata` ignores a folder and a split-part suffix. New:
  `validate_hf_tag`, `split_parts`, `HfModelFiles`, `list_cached_gguf_models_in`.
  The crate now depends on `reqwest` 0.13 (already in the build through
  `hf-hub`), `serde` and `serde_json`.

- **BREAKING: `[agent.delegation] wait_timeout_secs` is a per-delegation silence
  limit under both wait policies, and its default is 600 (was 120).** The
  orchestrator watches each running delegate: every event of the delegate's
  session (streamed output, tool progress) restarts a clock of
  `wait_timeout_secs`, and a delegate that stays silent that long has its
  delegation cancelled (status `cancelled`, an isolated worktree is kept). Time
  waiting for the user's answer to a permission request or question does not
  count. The clock of a delegation starts when its prompt is handed to the
  delegate, so queue time is not charged, and one stalled delegation no longer
  takes others of its batch with it. Nothing is sent to any model. `0` still
  turns it off. The key keeps its name and type, so existing configs load; the
  deprecated `[quorum] delegation_wait_timeout_secs` maps to it, with the same
  new default. The parent's wait has no timer of its own any more: it ends on
  outcomes, steering or cancellation. Before, the timer existed only under
  `wait_policy = "all"`, was reset only when a delegation finished, and so
  limited the total running time of a single delegation. **Migration:** a budget
  such as `2400` meant total time; set the longest silence you expect instead,
  `600` for most setups, and raise it when your delegates run tool calls that are
  silent for longer. The shipped `coder_delegate.toml` and `coder_team.toml` use
  `600` now.

- **BREAKING (Rust): `AgentConfigBuilder::with_delegation_wait_timeout_secs` and
  `with_delegation_cancel_grace_secs` are removed**, with the `AgentConfig`
  fields behind them; nothing read them once the parent's timer was gone. Set
  the values in `DelegationSettings`. `DelegationOrchestratorConfig::
  wait_timeout_secs` is now `wait_timeout: Option<Duration>`, and
  `AgentEventKind::DelegationCancelled` has a `reason` field (construct it with
  `reason: None`, match it with `{ delegation_id, .. }`).

- **Known limit:** a delegation that no orchestrator claims (its session is not
  bound to a profile, or the orchestrator's channel lagged past the request)
  stays `requested`, and an `all` wait for it no longer ends by itself, because
  the parent's timer that used to cancel it is gone. Cancel the delegation or the
  run.

- **BREAKING (mesh): one mesh protocol and one mode. Upgrade every mesh node
  together.** A node serves protected requests only in the sharing protocol and
  always enforces peer access, however it is started: by the agent, through the
  Rust library or through the Python binding. The legacy kameo-format wire, the
  mode that served requests without a grant, the choice of protocol per peer and
  the fallback between them are gone. A node never serves a request in the
  legacy format, whatever the sender's grant, and never repeats a refused request
  in another format. A node on an older build can no longer use or serve
  anything on the mesh: its requests fail with an error saying its node must run
  a compatible build, and the peer access report shows it as `incompatible`.
  `kameo` keeps actor discovery; its inbound message dispatch is not used, so
  the `linkme` registrations of remotely reachable messages, `link_remote` and
  link-death notices of session attachments are removed (attachment liveness is
  verified on next use). A saved `mesh_state.json` and stored schedules are read
  unchanged; a stored `"protocol"` key of a peer schedule origin is ignored.
  Roll back by reverting every node together.

- **BREAKING (`querymt-remote` API).** Removed:
  `bootstrap_mesh_runtime_guarded` and `bootstrap_mesh_handle`; the `ingress`
  and `use_mesh_state_policy` parameters of the bootstrap with ingress;
  `MeshHandle::sharing_enabled`, `select_sharing_protocol` and `known_sharing`;
  `SharingProtocol` and its parameter of `InboundAccess::permits`, the
  `PeerGrant::allows_*` methods, `PeerRequest::protocol`, quota reservations and
  `Owner::Peer`; `InboundDelivery` and the `delivery` parameter of
  `InboundRouter::register`; `LegacyWire`, `Legacy` and `MeshIngress::handle_legacy`;
  `ask_remote_with_timeout`, `ask_with_sharing`, `ask_with_sharing_timeouts` and
  `with_sharing_protocol` (one `request_timeout::ask` remains);
  the legacy size preflight of `provider_transport` and the `ProviderChatRequest`
  host route (chat uses `MeteredChat`). Changed: `bootstrap_mesh_runtime` opens
  the mesh state file beside the identity; `MeshStateStore::in_memory()` is new
  and `bootstrap_mesh_runtime_with_policy` takes a store (also an in-memory one);
  `MeshHandle::policy` is not optional, `inbound_router()` and `quota_store()`
  return references, and `MeshHandle` derefs to the new `MeshEgress`, which
  `sharing_egress()` returns; `MeshHandle::sharing_protocol` is a boolean probe.

- **BREAKING (`querymt-agent-runtime` API).** Removed: the `registry_exchange`
  module (`RegistryExchangeActor`, `GetRegistrations`, `NotifyRegistration`,
  `RegistrationEntry`) and the cache prewarm of `CachedMeshTransport` that used
  it (the lookup cache fills on a miss and is evicted on peer expiry as before);
  the protocol in node info, admission, account usage and session
  subscriptions; `SessionRegistry::link_remote` and `unlink_remote`.
  `querymt-agent-core`: `ScheduleOrigin::Peer` has no `protocol` and
  `SchedulePeerProtocol` is removed.

- **BREAKING (ACP): `querymt/mesh/getPeerAccess` never reports `legacy`.** The
  `incoming` status is one of `granted`, `denied`, `unavailable` or
  `incompatible`; a peer that does not support the sharing protocol is
  `incompatible`. Desktop no longer shows a "Legacy sharing" state.

- **BREAKING (Python): `querymt.MeshRuntime.lan()` always enforces peer
  access, and shares nothing by default.** Without `peer_access_store`, grants
  are kept in memory and start empty; `lan_access` (`"none"` default, or
  `"full"`) is accepted with or without a store, and any other value raises
  `ValueError`. A script that shared a provider with `MeshRuntime.lan()` alone,
  relying on the former mode without grants, now refuses every request with an
  access error, and hides the provider from the peer's catalog (a Python
  client's `find_provider` reports it not found): pass `lan_access="full"` on a
  trusted network, or a `peer_access_store` with grants. `share_provider` logs
  a warning and issues a Python `UserWarning` when the runtime has no saved
  grant and `lan_access` is `"none"`. A client needs no
  grants of its own to use what a host shares.

- **BREAKING (mesh): session requests carry a session id, and sessions are
  served only over the sharing protocol. Upgrade every mesh node together.**
  A reference to an actor on another node is a peer id plus a sequence number,
  and the sequence restarts at 0 in each process, so after a restart of the
  owner a reference held by a peer can denote another actor. Every request to a
  session on another node over the sharing protocol now names the session it is
  for, and the owner refuses a request for any other session as "actor not
  running, not delivered". The ingress also refuses a request whose actor kind
  differs from that of the actor now exported under the id, instead of
  answering "unknown message". Session requests are accepted only over the
  sharing protocol: a session request in the legacy wire format has no session
  id and is refused whatever the sender's grant, and no node sends one
  (`RemoteSession::ask` always names the session). A node on an older build
  fails session requests with `RemoteNodeUpgradeRequired` ("must be upgraded:
  it runs an incompatible build"); a protocol mismatch is never retried and
  never selects a fallback.
  `SessionActorRef::Remote` is now `SessionActorRef::Remote(RemoteSession)` and
  `SessionActorRef::remote` takes the session id.
  Chunked transfer is now the only history transfer between nodes: the paged
  history requests (`GetEventStream`, `GetEventStreamSince`) are no longer
  served on the mesh, the fallback to paging for owners without chunk support
  and the per-process memory of which owners support chunks are removed, and
  `SessionActorRef::get_event_stream_since` and
  `SessionActorRef::owner_supports_chunks` are gone. The gap repair of the live
  relay and the history access check use chunk requests.

- **BREAKING (llama.cpp): the model is fitted to free device memory by default,
  as `llama-server` does, with or without `n_ctx`.** Unless `fit = false`, the
  fit chooses the placement (`n_gpu_layers`, tensor split, MoE experts kept on
  the CPU). Without `n_ctx` it also picks the context size: the model's trained
  size when that fits, else the largest that fits (at least `fit_min_ctx`), so
  it can take all free memory but `fit_margin_mib` (1 GiB by default),
  measured once at load. With `n_ctx` set the size is kept and the model is
  placed so that context fits. The fit is still skipped when `n_gpu_layers`, a
  device placement or `speculative` is configured. Loads take longer while the
  fit measures memory. Set `fit = false` for the previous behaviour, or `n_ctx`
  to choose the size.
- **BREAKING (Rust API): `ChatCapabilities` is `#[non_exhaustive]` and gains
  `context_window: Option<NonZeroU64>`.** Build it with `ChatCapabilities::NONE`
  or `Default` plus the builders (`with_context_window` is new); a struct
  literal outside `querymt` no longer compiles. The builders are `#[must_use]`.
  `QuotaEstimate::for_chat` takes `context_window: Option<NonZeroU64>` instead of
  `n_ctx: Option<u64>`.
- **BREAKING (mesh wire): binary payload fields are sent as MessagePack `bin`.**
  Inline media (`MediaSource::Inline`), transcription audio, speech audio and
  cloned-voice reference audio were integer arrays and are now `bin`. A mesh peer
  built before this change cannot decode inline media or cloned-voice audio sent
  by a new peer; no negotiation is added, so upgrade all peers of a mesh
  together. JSON payloads (Extism, stored session history) keep their shape.
- **BREAKING (native plugins): new native plugin interface, ABI 3.** Native
  plugins export `querymt_native_plugin_abi` and `querymt_native_plugin` (a
  versioned C table; payloads are MessagePack) instead of Rust trait objects, so a
  plugin no longer has to be built by the host's compiler. Use
  `querymt::export_native_plugin!` (feature `querymt/native-plugin`) and rebuild
  every native plugin (llama.cpp, mistral.rs, izwi) against this release. The host
  accepts exactly `NATIVE_PLUGIN_ABI` 3; a configured `plugin_api` must equal it.
  Removed: `plugin_factory`, `plugin_init_logging`, `querymt_plugin_api`,
  `querymt_plugin_name`, `FactoryCtor`, `LogCallbackFn`, `PluginInitLoggingFn`,
  `plugin_log` and `NATIVE_PLUGIN_API`. Plugins need `panic = "unwind"` (the
  default); streams are flow-controlled (1024 chunks). Dropping the host's last
  factory of a library calls `close(0)`: the plugin waits for the providers closed
  earlier, drops its factory (freeing what it caches, such as a loaded model)
  before the call returns, and creates a new factory on the next factory call. A
  process therefore no longer exits with a model still on the GPU (on Metal this
  aborted with `GGML_ASSERT([rsets->data count] == 0)`).
- **BREAKING (native HTTP providers): `plugin_http_factory` is removed.** The 14 HTTP
  providers (anthropic, openai, ...) are no longer built as native plugins. Use the
  Wasm plugins, or link a provider statically with
  `PluginRegistry::register_static_http`.
- **BREAKING (plugin tags): version tags are written by releases only, and the
  unversioned per-platform tags are retired.** `<version>`, `<version>-<feature>`
  and `stable*` are written by `v*` release builds. A build of `main` writes
  `<version>-dev.<sha7>*` and `latest*`, so it can no longer overwrite a release.
  The tags `<os>-<arch>-<feature>` (e.g. `darwin-arm64-metal`) are no longer
  published; use `<version>-<os>-<arch>-<feature>`. Native manifests carry
  `mt.query.plugin.api` (the native plugin ABI) and `mt.query.plugin.revision`
  (the commit); the host checks the ABI before it downloads a plugin, pulls a
  cached plugin for another ABI again, and keeps the cached plugin when an update
  fails. The documented recipes and `providers.example.toml` use `stable*`.
- **BREAKING: `SessionRegistry::resume_session`, `materialize_session_actor` and
  `merged_mcp_servers` are removed.** Every resume goes through
  `SessionMaterializer`, which records which servers the client supplied; the
  removed path did not, so attached servers lost their tools under an allow-list.
  `McpToolState::new` takes the adapters (`Vec<Arc<McpToolAdapter>>`), and
  `McpToolSnapshot` loses `tool_defs` (read the adapters of `tools` or
  `servers`) and `tools_hash`.
- **BREAKING: duplicate `mcpServers` names are rejected.** `session/new`,
  `session/load` and `session/resume` fail with `-32602` naming the duplicate
  when `mcpServers` holds two servers with the same `name`; the last one used to
  win silently. Nothing is created, loaded or changed. An invalid
  client-supplied server (bad `socket_path`, OAuth that the agent configuration
  does not declare, an invalid header) is likewise rejected before any server
  of the request connects. Sessions with a runtime MCP attachment source now
  order attached servers before client-supplied ones (they used to come
  after), so an attached server wins a tool name it shares with a client
  server.
- **BREAKING: a client-supplied MCP server that fails to connect is skipped and
  reported.** A process that does not start, a failed handshake or tool listing,
  or no answer within 60 seconds no longer fails `session/new` or
  `session/load`: the session starts with the other servers and the server is
  reported in `_meta.querymt.skippedMcpServers` and through
  `querymt/session/mcpAuthRequired` (also the transient `McpServerAuthRequired`
  event). Both gain `kind`: `auth_required`, `auth_unavailable`,
  `connect_failed` or `unsupported_remote`; a payload without it reads as
  `auth_required`. Connection failures of servers from the agent configuration
  still fail session setup, with no time limit. The error text of a skipped
  client-supplied server carries no URL query, fragment or credentials, no URL
  query value of 8 characters or more (as written, decoded or encoded), and no
  environment or header value of that length.
- **BREAKING: `session_configured` no longer carries MCP server secrets.**
  Each server in `mcp_servers` lists `env_names` / `header_names` instead of
  `env` / `headers` values, drops `args`, and its `url` is reduced to scheme,
  host, port and path (typeshare `McpServerInfo` changes shape). Events already
  stored keep the values they were written with and still load; the old fields
  are ignored when read.
- **BREAKING (ACP behaviour): `session/resume` replaces the client-supplied MCP
  servers of an idle running session in place.** A resume used to ignore
  `mcpServers` for a session that was already running. Now the list replaces the
  session's client-supplied servers: added and changed servers (compared by name
  and settings; the order of servers, environment variables and headers does not
  matter, the order of arguments does) are connected, dropped ones are closed,
  unchanged connected ones are left alone, and a client-supplied server that is
  skipped or whose connection the agent saw end (a stdio process exited; a dead
  HTTP server may go unnoticed) is tried again. Servers from the agent
  configuration, `.agents/mcp.json` and runtime attachments stay (an empty list
  removes only client-supplied servers, and removing one that overrode an agent
  server connects the agent's again; if that fails the resume fails and nothing
  changes). The session is not restarted: approvals, mode, model and history stay
  and no session start or end hook runs. While a turn runs a changed list is
  rejected ("MCP servers can only change while the session is idle"); a prompt
  that arrives during a change waits for it. The list is one per session for all
  clients. `session/load` of a running session still ignores `mcpServers`.
  Every `session/resume` response of a local session now lists the servers the
  session skips in `_meta.querymt.skippedMcpServers` (left out when none);
  resuming a session hosted on another node
  reports each requested server with kind `unsupported_remote` and does not apply
  it. `querymt/capabilities` reports `features.session_mcp_replace: true`
  (`ControlFeatureInfo` gains the field; it defaults to `false` when absent).
- **BREAKING (Rust API): wire types moved to `querymt-agent-protocol-types`.**
  `impl From<McpServerConfig> for McpServerInfo` is replaced by
  `McpServerConfig::server_info()`, and `AccountingSnapshot::from_reducer` /
  `from_events` are now `querymt_agent_services::accounting::snapshot_from_reducer`
  / `snapshot_from_events`. The reducer mutators of `ScopeTotals`,
  `ComponentSums` and `TokenSums` are private functions in
  `agent-services`. Other paths under `querymt_agent_core`, services and
  runtime keep resolving through re-exports.
- **Slash command files validate a new `arguments` key (BREAKING, slash
  commands).** A command file may declare `arguments: none | optional |
  required`. A file whose `arguments` value is anything else is not loaded and
  discovery reports a diagnostic that names it; the key was ignored before.
  Without the key the input need is `required` when the file has an
  `argument-hint` or its template contains `$ARGUMENTS`, else `none`, and the
  ACP `input` is advertised exactly when it is not `none` (as before for the
  default). Every catalog entry also carries `_meta.querymt` with `source`,
  `effect`, `input` and `accepts`. Documented in
  `docs/docs/agent/slash-commands.md`.
- **Steering: a command is rejected by name, other `/` text is steered (BREAKING,
  ACP behaviour).** Steered text that starts with `/` but names no command of
  the session's catalog (for example `/tmp/build.log is empty`) is now accepted
  as steering. A steered command, built-in or user-defined, is rejected with an
  invalid-prompt error (`-32602`) that names the command and says to queue it,
  instead of the `slash_command_not_steerable` turn-control error, which no
  longer exists. Documented in `docs/docs/agent/slash-commands.md`.
- **`ControlFeatureInfo` gains `auth_account` (BREAKING, Rust API).** The
  `querymt/capabilities` feature flags struct is not `#[non_exhaustive]`, so
  Rust code that builds it with a struct literal must add the field. The wire
  format is compatible: payloads without `auth_account` deserialize it as
  `false`.
- **The `qmtcode --dashboard` UI is QueryMT Desktop web (BREAKING, build
  inputs).** The `dashboard` feature of `querymt-agent` now embeds the wasm
  build of `crates/querymt-gpui` instead of the querymt-desktop Svelte
  dashboard. `crates/agent/build.rs` compiles it for `wasm32-unknown-unknown`
  (profile `release-gpui-web`, cached in `target/querymt-gpui-web`), runs
  wasm-bindgen as a library and `wasm-opt` when it is on `PATH`; Node.js and
  npm are no longer needed. The page connects to the serving qmtcode's
  same-origin `/acp/ws` and `/querymt-ui.json` now reports
  `"app": "querymt-gpui"`. `QMT_UI_DIST` still embeds a prebuilt directory
  (`.tar.gz` archives are no longer accepted); `QMT_UI_REVISION`,
  `crates/agent/embedded-ui-revision` and the `querymt-desktop` flake input
  are removed, and the flake's `dashboard-ui` package is now
  `querymt-gpui-web`. Building `querymt-agent` with `dashboard` outside this
  workspace requires `QMT_UI_DIST`.
- **Worktree removal accepts published work; native `/worktree` replies are
  durable (BREAKING, ACP session updates).** `/worktree remove` now removes a
  checkout with uncommitted or untracked files when its full working state is
  exactly the tree of one of the workspace's retained published results
  (`/worktree publish`); the response reports the preserving result ref as
  `preserved_by`. Ignored files, working state that differs from every
  published result, results whose ref no longer exists or points elsewhere, and
  staged content that was changed or deleted on disk afterwards, still refuse
  removal. An archived owner session may run `/worktree publish` so a refused
  `remove --archive` can be recovered from the same conversation. The
  `unpreserved_content` message now
  names publishing as a way forward and, when a published result exists but the
  files changed since, names it as stale. Published result commits carry the
  message `QueryMT result <workspace-id>` instead of `QueryMT private
  baseline`. The replies to the mutating native commands `publish`, `archive`,
  `remove`, `recover` and `handoff` are recorded as a durable
  `worktree_command_completed` event (new `AgentEventKind` variant) and
  replayed on load with `messageId = worktree-cmd-<id>` and
  `_meta.querymt.worktreeCommand = {command, code?, archived?}`; `list`,
  `status`, `result`, `create` and usage errors stay transient. `remove
  --archive` now records the owner's `worktree_archived` update after the
  removal attempt, with a new optional `removal` field (`removed`, or
  `refused` with `code` and `message`), and its text no longer asks the user to
  run `/worktree remove` when removal was just attempted. `session/cancel` on an
  archived owner or a previous owner succeeds without effect instead of
  returning an internal error. Rust API: `RemovalReport` and
  `WorktreeRemoveResponse` gain `preserved_by`;
  `WorktreeError::UnpreservedContent` gains `stale_result`;
  `OwnerHost::announce_archived` takes the removal outcome;
  `WorktreeOps::remove_announced` returns a `RemoveOutcome`;
  `worktree_archived_chunk` takes the removal outcome. Journals containing the
  new event kind are not readable by older binaries. Clients (querymt-desktop)
  should render `worktreeCommand` replies and switch to read-only live on
  `worktreeArchived` / `worktreeHandoff` metadata.
- **BREAKING (`querymt_agent::skills`): skill discovery returns a scan report.**
  `discover_all` and `discover_all_strict` are replaced by
  `discover(sources, &SkillScanOptions) -> SkillScanReport` (skills, problems,
  whether a source folder was unreadable, entries visited), and
  `discover_from_source` takes the nested depth and returns a report.
  `SkillRegistry::load_from_sources` and `SkillRegistry::reload_from_sources` are
  removed; `SkillCatalog` refreshes through one path, including at startup. New:
  `SkillProblem`, `SkillProblemKind`, `SkillInventoryEntry`, and
  `SkillCatalog::problems` and `SkillCatalog::inventory` for a workspace.
- **BREAKING: skill discovery no longer applies `.gitignore`** or other ignore
  files. A skill folder that version control ignores is now offered; set
  `enabled: false` in its frontmatter or a skill permission rule to hide it.
- **BREAKING: a project `.agents/skills` folder is scanned to `nested_depth`
  levels (default `4`)** instead of without limit. Skills nested deeper are no
  longer found; raise `nested_depth` (up to `16`) to find them.
- **BREAKING (`querymt_agent::dotagents`): the resolved manifest's skill list is
  an inventory.** `DotagentsManifest.skills` is now
  `BTreeMap<String, SkillInventoryEntry>` and holds exactly the local skills the
  skill tool offers for the resolved workspace, from every skill folder and not
  only `.agents/skills`, each with its source kind, source folder, skill
  directory and, for a linked skill, the link target. It is empty for an agent
  with skills disabled or a tool list that does not name `skill`
  (`DotagentsLoadOptions::with_skill_scan` and `DotagentsSkillScan` set the scan;
  without it the defaults of the skills configuration apply). Skill bodies and
  `enabled` flags are no longer in the manifest, and a skill under a layer root
  override (`with_global_root`, `with_workspace_root`) is listed only when a
  skill folder contains it. `DotagentsSkill`, `parse_skill_document` and
  `DotagentsLayerContent::skills` are removed. A skill folder reached through a
  link outside the layer is accepted.
- **BREAKING: skill problems are manifest warnings.** A malformed skill
  definition, a broken or looping link, an unreadable skill entry or a duplicate
  skill ID is a warning diagnostic naming the path, no longer an error, so it
  does not fail a `Strict` resolution (a malformed `skill.md` used to).
- **BREAKING: the middleware trait is replaced by `Middleware` and
  `TurnMiddleware`** (`querymt_agent::middleware`). A middleware is now an
  agent-scoped `Middleware` (configuration and shared services) that creates one
  `TurnMiddleware` per run; all state of a run lives in that instance, so it
  cannot leak into another session or the next run (before, per-run state kept
  in a shared driver was cleared by `reset`, which no run called). Hooks take a
  `HookCx` (reads of the run, `queue_notice`, `set_request_overrides`) and
  return a verdict that names only what the stage allows (`StepVerdict`,
  `ReplyVerdict`, `EndVerdict`, `StopVerdict`) instead of any `ExecutionState`.
  Before and after, a middleware that stops a run at its sixth request:

  ```rust
  // Before
  struct Budget;
  #[async_trait]
  impl MiddlewareDriver for Budget {
      async fn on_step_start(&self, state: ExecutionState, _rt: Option<&Arc<SessionRuntime>>)
          -> Result<ExecutionState> {
          match state {
              ExecutionState::BeforeLlmCall { context } if context.stats.steps >= 5 =>
                  Ok(ExecutionState::Stopped {
                      message: "budget used".into(),
                      stop_type: StopType::Other,
                      context: Some(context),
                  }),
              other => Ok(other),
          }
      }
      fn reset(&self) {}
      fn name(&self) -> &'static str { "budget" }
  }

  // After
  struct Budget;
  impl Middleware for Budget {
      fn name(&self) -> &'static str { "budget" }
      fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> { Box::new(BudgetTurn) }
  }
  struct BudgetTurn;
  #[async_trait]
  impl TurnMiddleware for BudgetTurn {
      async fn on_step_start(&mut self, cx: &mut HookCx<'_>) -> Result<StepVerdict> {
          if cx.stats().steps >= 5 {
              return Ok(StepVerdict::Stop(Stop::new(StopType::Other, "budget used")));
          }
          Ok(StepVerdict::Proceed)
      }
  }
  ```

  Removed from the trait: `reset` (a run gets new instances), the
  `on_processing_tool_calls` hook (only test code implemented it), the
  `Option<&Arc<SessionRuntime>>` parameter (use `HookCx::runtime`), a hook's
  freedom to return any `ExecutionState` (a middleware can no longer complete or
  cancel a run), and `get_limits` (now `Middleware::limits`). `on_turn_start`
  remains and returns a `StepVerdict`. `CompositeDriver::run_*` and `reset` are
  gone; `CompositeDriver::begin_turn` returns the run's `TurnStack`.
  `MiddlewareFactory::create`, `AgentBuilder::middleware`,
  `AgentConfigBuilder::with_middleware(s)` and `AgentConfig::middleware_drivers`
  take `Arc<dyn Middleware>` / `impl Middleware`. See the
  [middleware guide](docs/docs/agent/middleware.md).
- **BREAKING: five unused middleware types are removed:**
  `DelegationGuardMiddleware`, `DuplicateToolCallMiddleware`,
  `MaxStepsMiddleware`, `TurnLimitMiddleware` and `PriceLimitMiddleware`. None
  was built by any preset, assembly or configuration entry. Use
  `LimitsMiddleware` for the three limit types
  (`LimitsConfig::default().max_steps(n)`, `.max_turns(n)`,
  `LimitsConfig::with_manual_pricing(input, output).max_price_usd(cap)`); the
  other two have no replacement. `StopType::DelegationBlocked`,
  `NoticeSource::DuplicateToolCall` and `Delegation::retry_count` stay.
- **`SessionRuntime::turn_diffs` is removed.** The files a run changed are held
  by the run itself and reach middleware through `HookCx::changed_paths`.
- **BREAKING (Rust API): the run no longer holds its history as provider
  messages.** `HookCx::history()` returns `&[AgentMessage]`, the messages as the
  session stores them (a notice with its source, a tool baseline, a steering
  message), not the `&[ChatMessage]` a provider is sent. `ConversationContext`
  is removed, and the `ExecutionState` variants no longer carry a `context`: the
  history, statistics, queued notices and request overrides of a run belong to
  the run and reach a hook through `HookCx` (`history`, `stats`,
  `pending_notices`, `last_applied`, `request_overrides`).
  `SessionHandle::add_message` is `pub(crate)`, and `SessionHandle::history`
  and `SessionHandle::project_history` are removed: the run is the only writer
  of its history, and a model or compaction request is projected from the stored
  messages in one place. Public `SessionRuntime` fields `turn_snapshot` and
  `pre_turn_snapshot_task` are removed with `turn_diffs`.
- **BREAKING (Rust API): the removed public `SessionRuntime` fields.**
  `SessionRuntime::turn_snapshot`, `pre_turn_snapshot_task` and `turn_diffs` no
  longer exist: they were state of one run kept on the session. The pre-turn
  snapshot and the changed paths belong to the run, and a reader fails to
  compile instead of reading a value of another run.
- **BREAKING (Rust API): `BudgetWarnings::take_new` takes `&mut self`**
  (`querymt_agent_services::accounting::BudgetWarnings`). It held a mutex only
  because the run shared it; the run now owns it.
- **BREAKING (Rust API): `ExecutionState` is removed** from
  `querymt_agent::middleware`. It was the loop's position, and middleware stopped
  using it when hooks got typed verdicts; the loop's position is now internal.
  `ExecutionOrigin` is exported from `querymt_agent_runtime::agent::execution`
  (the module `execution_context` is gone), and a run's failure is the internal
  `TurnError`, which keeps its source (a provider error, or the name and source
  of a failed middleware) where the loop used to wrap it in a string.
- **A scheduled run executes like an interactive one.** Both start through one
  `SessionActor::start_run`, and the run reports its phase through a `watch`
  channel, so a burst of phase changes publishes the latest phase instead of
  every step. Events and their order are unchanged. A provider that cannot be
  built now fails the run before the first middleware hook and before the model
  is asked, the provider is built once per run, and a middleware error names the
  middleware.
  A failed write of the stored conversation keeps the store's error as its
  source; the messages that were already prefixed (`Failed to store assistant
  message: ...`, `... wait message: ...`, `... tool results: ...`) are unchanged,
  and the writes that reported the store's bare error (queued notices, steering,
  tool baseline and change records, intent projection) now carry the same kind of
  prefix.
- **A run that panics fails instead of leaving its session stuck.** The panic
  is caught where the run is started and becomes the run's failure: the client
  gets an `Internal` error (`run panicked: ...`), an `Error` event is emitted,
  a scheduled run emits `ScheduledExecutionFailed`, and the run is closed as
  `failed`, so the run lease is released or handed to the next queued prompt.
  Before, the session kept a run that never ended: later prompts queued behind
  it for good and the client was told `prompt execution dropped`. The workspace
  changes a panicking run made are still recorded for undo, and steering the
  run had accepted but not applied gets a `SteeringDiscarded` event
  (`run_failed`) instead of none; a run that fails by an error ends the same
  way.

### Fixed

- **Operations on a remote session opened while its owner was unreachable now
  connect the owner.** A remote session loaded from the local copy has no
  attachment; changing its model, mode, reasoning effort or LLM parameters,
  undo, redo, and `AgentSession::steer` / `queue` used to fail with
  "unknown session" (`-32602`). They now connect the owner first, within the
  operation-recovery budget, like prompts and cancellation. An owner that stays
  unreachable fails the request with the retryable remote-connect error and the
  local copy is left unchanged. `session/set_config_option` answers with the
  options of the owner's state change, without reading the state back. The
  mesh directory lookup of a connect now uses at most a third of the budget, so
  a slow lookup leaves time to resume through the owner's node, and a load
  served from the local copy logs a warning naming the session, node and error.

- **The slash-command catalog of an unattached remote session is the remote
  catalog.** A session bookmarked as hosted on another node no longer advertises
  this node's commands while no attachment is installed. Worktree location
  checks use the same bookmark test.

- **A provider stream relay ends at once when the consuming node no longer has
  its receiver.** When the receiving node answers a relay message with "actor
  not running" (it restarted, or its session stopped), the host stops relaying,
  cancels the provider request and releases the stream, instead of retrying for
  the whole reconnect grace and logging a warning per message on the other
  node. Timeouts and closed connections keep the retry until the grace expires.
  `querymt_remote::destination_is_gone` is the shared predicate.
- **Stream receivers are released when their session stops.** A node created a
  receiver for each session and provider host and never removed it, nor its
  relay route. A stopping session now calls the new
  `querymt_remote::release_session_stream_receivers(mesh, session_id)` from
  `SessionActor::on_stop`: the receivers are withdrawn from the ingress and
  stopped, and a later stream gets a new one. Receivers of other sessions and
  of provider calls outside a session are kept. `chat_stream` of the remote
  provider no longer leaves its setup span entered on the thread between polls.
- **Stale session attachments are recovered through one path, and verified
  after an outage.** Loads, reads, config options and operations on a remote
  session replace an attachment whose owner restarted, with a single retry
  rule. After a lost mesh connection to the owner, an attachment is verified
  once on its next use (`VerifyAttachment`); a session nobody uses shows no
  live events until then.

- **Provider-locked profiles check every provider they use before the runtime
  starts.** A `locked` profile in the `[agent]` shape could name an undeclared
  provider for a `[[delegates]]` entry, a delegate's compaction model or the
  `[agent.delegation] summary`, and load fine: the first delegation or
  compaction then failed with "Unknown provider", and the summarizer was
  silently skipped. The check now reads the lowered agent (root, delegates,
  compaction models and an enabled summarizer, for `[agent]` and the
  deprecated `[quorum]` alike) and compares it with the profile's provisioned
  registry, so the error names the setting (`delegate 'coder' provider`, ...).
  It also refuses a delegate with `peer` in a pinned profile (pinned providers
  never run on the mesh) and now covers `overlay` profiles, whose registry
  pins providers as well: a provider that is neither declared nor configured
  globally is refused. The check runs when the profile's runtime is built
  rather than in `load_profile`; quorum error labels change from
  `delegates[0].provider` to `delegate '<id>' provider`.

- **Runs continue after automatic compaction on models that reject assistant
  prefill.** The request after an automatic compaction ended on the summary
  (an assistant message), so Anthropic models refused it with a non-retryable
  `invalid_request` and the run or delegation failed right after a good summary
  was stored. An automatic compaction now stores a continuation notice (new
  notice source `compaction`) before its next request, in the same user message
  as any other notice queued for it, so the request ends with a user turn for
  every provider. Notices stored for a request that was never sent (a Stop-hook
  reason, for example) are stored again after the summary instead of being
  folded into it. Manual `/compact` stores no continuation notice. Older builds
  load the new source as `unknown` and still send its text.

- **Stopping a delegate's session finds it in config-file runs.** The root's
  idle-unload and busy check looked only in its own registry and the profile
  runtimes, so a delegate's actor living in its member's registry was reported
  as not loaded while it was still running. `/worktree handoff`, archive and
  removal of a delegate-owned worktree now unload (or refuse as `owner_active`)
  the member's actor first.

- **A failed scheduled run is attributed to its own cycle.** The scheduler now
  names the run it fires, and the run's terminal events (including a failure
  and the cycle timeout) carry that id. Before, every failure was reported
  without a run id and the scheduler remembered it per schedule, so after a
  schedule's first failure its later failures were dropped as duplicates (the
  schedule was never re-armed with backoff or marked failed), and the late
  failure of a cycle that had timed out could end the cycle that followed it.
  A terminal event of an earlier cycle is now ignored while a later one is in
  flight, and failures that name no run (startup recovery, the reconciliation
  sweep) are each applied.

- **`shell` returns when its command exits.** A command that leaves a background
  process holding its output (for example `server & echo started`) no longer
  keeps the call open until that process ends: the call waits at most one second
  for the remaining output after the command exits. The leftover process keeps
  running, and output it writes afterwards is not part of the result. The result
  format and its truncation are unchanged.
- **Every started tool call gets one end event.** When a run was cancelled, a
  running tool call could be dropped without a `tool_call_end` event, depending
  on whether the cancel signal or the tool's own cancellation was observed first.
  Such a call now always ends with an error event reporting the cancellation. A
  call that was running when the agent process died is closed as interrupted when
  the run is reconciled on the next load.
- **Faster prompt records, and corrupt non-prompt parts no longer fail loads.**
  Structured user prompt records (remote and local session loads, older-history
  pages, peer prompt requests and history replay for clients without snapshot
  support) now come from a targeted read of prompt and steering parts instead of
  decoding the whole message history. A message part that cannot be decoded
  outside a prompt (for example a corrupt tool result) no longer fails the
  request, the load or the replay. Windowed loads include exactly the prompts of
  the window's prompt events, no longer older prompts stored in the same second.
  Messages stored in the same second are now ordered by insertion. The remote
  speed-up applies once the session's owner runs this version.
- **Forked sessions copy conversation events that point at the fork's own
  messages.** A fork gave its copied messages new ids but copied the prompt and
  assistant events with the source's ids, so inherited prompts had no structured
  records in a windowed load and replay fell back to flattened text. The copied
  events now carry the fork's message ids. Forks created before this version keep
  the old ids.
- **llama.cpp Qwen3 (JSON tool-call format) calls were dropped.** The tool
  grammar forced the tool name without JSON quotes (`"name": glob`), which the
  parser cannot read. The name is now a JSON string.
- **llama.cpp tool calls could not contain `<` in string arguments.** The tool
  grammar for Qwen-function models (Qwen3.5/3.6/3.8, AREX-2) and FunctionGemma
  forbade `<` inside every string parameter, so `write_file`/`edit` content such
  as `row[j] < best_d` came out corrupted (the sampler picked another token).
  String values now accept anything except the exact closing sequence
  (`</parameter>` / `<escape>`).
- **llama.cpp tool-call parsing keeps string arguments verbatim.** Declared
  string parameters are no longer coerced through JSON (`123`, `true`, a JSON
  file body), only the template's one newline on each side is removed
  (indentation and trailing newlines are kept), and values containing
  `</function>`, `</tool_call>` or `[TOOL_CALLS]` no longer end the call early.
  FunctionGemma values with commas or braces and Gemma 4 strings containing `"`
  now round-trip; a parameter of an unknown schema type no longer breaks the
  whole grammar.
- **llama.cpp usage reports `reasoning_tokens`.** Thinking tokens (including a
  thinking-budget close marker) were counted in `output_tokens` with
  `reasoning_tokens` always 0; they are now split out.

### Added

- **Git worktree isolation** (opt-in via `[agent.workspace]` /
  `[quorum.workspace]`, `AgentBuilder`/`QuorumBuilder` and Python keyword
  arguments). Sessions can be started in their own linked worktree and managed
  branch (ACP `session/new` metadata, native `/worktree create`, simple API,
  Python `agent.worktrees`), and delegates can run isolated through the
  per-delegate `isolation` setting (`inherit` | `isolated` | `shared`). Isolated
  delegates start from a private baseline that includes the parent's uncommitted
  edits, results are reviewed baseline-relative, and
  `accept_delegation_result` integrates a reviewed delta as one commit on
  explicit request. Existing undo/redo works inside each workspace. Sessions
  without an explicit isolation request keep running locally. Also adds
  `querymt/worktree/*` ACP extensions, handoff to a fresh owner, archive from
  any session, and recovery, with stable error codes on every surface. See
  `docs/docs/agent/worktrees.md`. Typeshare/ACP additions need a querymt-desktop
  follow-up (not done here). `gix` is upgraded to 0.90; isolation creation is
  refused for sparse sources until sparse-checkout support lands.
- **Portable repository knowledge (opt-in).** Index a checkout's Markdown notes
  and source declarations from a committed `.qmt/knowledge.toml` manifest into a
  disposable local cache, and search it with `repo_knowledge_query`,
  `repo_knowledge_get`, `repo_knowledge_list` and `repo_knowledge_stats`. It is
  off unless `[agent.repository_knowledge] enabled = true`; repository files can
  never enable it, widen it or grant tools. Two separate delivery stages can
  attach bounded, cited cards: `orientation` before a prompt's first model
  request and `index_context` after a successful `index` call. Manifest
  `[orientation] retrieval_only` keeps documents searchable but never attached
  automatically. Session creation warms the index in the background when a
  delivery stage is on, and the first prompt waits up to 8 s for it. Notes may
  carry evidence (`knowledge_sources`) that the maintenance example
  (`cargo run -p querymt-agent --example repository_knowledge -- check`) reports
  as changed. See `docs/docs/agent/repository_knowledge.md` and the
  `repository_knowledge_coder.toml` profile. On the five covered questions in
  the pilot, median fresh tokens fell 14% with similar rubric coverage; the
  feature adds a fixed per-request cost (tool schemas, policy text) and, with
  `entrypoints` configured, a map card on first prompts nothing matched.
- **A plain `cargo build/run/test` at the workspace root selects only the native
  crates** (`default-members`); the WASM provider plugins and heavy native
  providers need `-p <package>` or `--workspace`.
- **`accept_delegation_result` asks by default** before it integrates a
  delegate's result into the checkout, offering Allow once, Allow for this
  session and Reject. List it in `permissions.always_ask` to ask on every call.
  A `pre_tool_use` hook that allows the call skips the prompt; unattended
  quorum profiles need `permissions.timeout_sec` or an allowing hook.
- **Snapshots** skip built-ins that never touch workspace files (`delegate`,
  `skill`, task, todo and knowledge tools) and the provider fallback, and the
  diff policy reuses the previous workspace tree instead of re-hashing every
  file before each call.
- **Tool approval**: `[agent.permissions]` (also `[planner]` and
  `[[delegates]]`) with `ask`, `always_ask` and `timeout_sec`, and
  `permission_decision: "ask"` from `pre_tool_use` hooks, show one standard
  permission prompt before any built-in, MCP or provider tool runs. `ask`
  offers "Allow for this session"; `always_ask` and hook asks never do.
  Python: `ask=`, `always_ask=`, `approval_timeout_sec=`, `mode=`.
- Example profiles `trading_analyst.toml` and `trading_desk.toml` with guard
  hooks under `examples/hooks/trading/`.

### Breaking

- **`SessionHandle::chat`, `SessionHandle::submit_request` and
  `SessionHandle::convert_chat_to_agent` removed** from
  `querymt_agent_runtime::session`. `chat` sent the stored history as it was
  and skipped the agent's per-request tool handling, so it failed on any session
  with stored tool lists or tool changes; the other two had no other caller.
  Send prompts with `AgentSession::chat`, `Agent::chat` or ACP
  `session/prompt`.
- **`querymt_agent::middleware::PreparedModelRequest` has a new public field
  `offered_tools`**; struct literals must add it. It holds the tools the model
  can call in the request. `tools` is the request's tool list, which on a
  provider that takes tool changes as messages is the list stored when the
  session started on that model: tools added or removed since are not in it.
  Middleware that asks "can the model call X" must read `offered_tools`.
- **`querymt_agent::middleware::ConversationContext` can no longer be built
  with a struct literal outside its crate**: it has a crate-private field (the
  tool baseline in effect). Use `ConversationContext::new` and the `with_*`
  methods.
- **`qmt_llama_cpp::LlamaCppConfig` has a new public field
  `grammar_backend: Option<GrammarBackend>`**; struct literals must add it
  (`None` keeps the default). `qmt_llama_cpp::GrammarBackend` is a new exported
  enum.
- **Tool permission keys removed** (unknown-field errors that name the key):

  | Removed | Replacement |
  | --- | --- |
  | `mutating_tools`, `assume_mutating` | none; snapshots follow each tool's read-only declaration. Approval via `permissions.ask` |
  | `confirm_tools` | `permissions.always_ask` |
  | `confirm_timeout_sec` | `permissions.timeout_sec` |
  | `agent_mode.default` | `mode` on `[agent]`, `[planner]`, `[[delegates]]` |
  | Python `assume_mutating=`, `mutating_tools=` | `ask=`, `always_ask=`, `approval_timeout_sec=` |

  Provider tools no longer prompt by kind; list them in `permissions.ask`.
  A bare name in `tools` or in a deny list no longer matches MCP tools; use
  `server.tool` or `server.*`. Permission option IDs are now `allow_once`,
  `allow_session`, `reject`, and `SetAllowedTools` / `SetDeniedTools` carry
  typed selectors: upgrade all mesh nodes and the desktop UI together.
  Unattended profiles must set `permissions.timeout_sec`.

- **`querymt_agent::config::McpServerConfig`** gained fields on both variants
  (`tasks`, `cache`; `auth` and `socket_path` on `Http`) and the variants are
  now `#[non_exhaustive]`. Build values with `McpServerConfig::stdio(..)` /
  `::http(..)` and the `with_*` setters instead of struct literals, and add `..`
  to exhaustive patterns. `McpServerConfig::from_acp` now returns `Result`
  instead of panicking on unknown transports. TOML/JSON configs without the new
  keys keep working: every new key has a default.
- **`McpToolAdapter::call`** now returns `Err(McpToolError::Reported { parts })`
  when an MCP server answers with `isError: true`, instead of `Ok`. The agent
  turns this into a failed tool call (ACP status `failed`, outcome `error`) that
  carries the server's content verbatim. Other callers of the adapter must
  handle the `Err`; its `Display` is the server's text. This can surface
  previously hidden failures to hooks and middleware.
- rmcp requirement raised to `3.8` in `querymt`, `querymt-agent` and
  `querymt-mobile-ffi`.

### Added

- MCP results that carry only `structuredContent` now reach the model as JSON
  text.
- Server progress notifications for MCP tool calls become the transient
  `AgentEventKind::ToolCallProgress` event (throttled to one per 250 ms per
  call, never persisted or replayed, never published after the call's
  `ToolCallEnd`), forwarded to ACP clients as an in-progress `tool_call_update`.
- Cancelling a run sends `notifications/cancelled` for the in-flight MCP call
  (and `tasks/cancel` for a followed task).
- Opt-in MCP tasks extension (`tasks = true`): long-running tasks are followed
  until they finish. `input_required` (MRTR and task status) fails the call
  with a clear error.
- `cache = false` per MCP server disables response caching of tool listings.
- HTTP MCP servers can connect over a Unix domain socket (`socket_path`, Unix
  only).
- OAuth for HTTP MCP servers declared in the agent configuration
  (`auth = { type = "oauth", .. }`). Login uses the `_querymt/auth/*` methods
  with provider id `mcp:<server>`; credentials are kept in the secret store,
  bound to the server URL. A server that needs authorization is skipped and
  reported instead of failing the session, and a completed login applies to
  sessions that connect afterwards. See `docs/docs/agent/configuration.md`.
- New transient events `AgentEventKind::ToolCallProgress` and
  `AgentEventKind::McpServerAuthRequired` (ACP notification
  `querymt/session/mcpAuthRequired`).
- MCP server settings are validated for file configs and for servers supplied by
  ACP clients: an empty or `@` socket path, `socket_path` with `auth`, and
  `auth` with an `Authorization` header are rejected.
