---
id: pilot-repository-knowledge
title: Repository knowledge delivery
description: How repository documentation is indexed, retrieved, and delivered as orientation and index-context cards.
tags: knowledge, retrieval, delivery, orientation, gate
knowledge_paths: ["crates/agent-knowledge/src/**", "crates/agent-kernel/src/agent/repository_delivery.rs", "crates/agent/src/delivery.rs"]
knowledge_sources: ["crates/agent-knowledge/src/gate.rs", "crates/agent-knowledge/src/delivery.rs", "crates/agent-knowledge/src/budget.rs", "crates/agent-knowledge/src/maintenance.rs"]
---

# Repository knowledge delivery

Repository knowledge is off by default and enabled only by host settings. The documents
stay as Markdown in the repository; the index is a disposable SQLite cache under the
QueryMT config directory (`crates/agent-knowledge/src/root.rs`, `store.rs`).

## Selection and refresh

`.qmt/knowledge.toml` selects documents and code (`manifest.rs`, `discovery.rs`).
`reconcile` (`reconcile.rs`) compares size, mtime and file identity first and hashes
content only on a mismatch or inside the racy-timestamp window, so a warm refresh reads
no unchanged content. `RepositoryService` (`service.rs`) serializes refresh per checkout
and serves whole generations only.

## Pull retrieval

`query.rs` ranks two lanes: navigation (exact path and symbol matches, file and purpose
rows) and documentation (BM25 over authored sections). `browse.rs` implements get, list
and stats; `catalog.rs` answers "what is in this directory?" with bounded, cited pointers,
from an authored `index.md` / `README.md` when the directory has one. `map.rs` renders a
deterministic, bounded source map (files, declarations and authored `purpose:` lines, nothing
inferred). The `repo_knowledge_query`, `_get`, `_list` and `_stats` tools in
`crates/agent-services/src/tools/builtins/repo_knowledge.rs` are thin wrappers with bounded
output.

## Automatic delivery

Two independent host-enabled stages push short cited cards through the typed hook
contribution path. The `Delivery` extension of the composition root
(`crates/agent/src/delivery.rs`) selects them: it handles `SessionPrepared` (attaching the
retrieval policy), `UserPromptSubmitRequest` and `PostToolUseRequest` by running the
in-process selectors in `adapters.rs`. The kernel
(`crates/agent-kernel/src/agent/repository_delivery.rs`) admits what was selected: it
restores and charges the turn budget, drops cards a pre-tool hook already attached and
re-selects cards after a compaction.

- **Orientation** runs at an accepted user prompt. `gate.rs` applies relevance gate v1:
  NFKC and lowercase, a 2 KiB cap, identifier splitting, at most 64 tokens, fixed
  stopword and generic-verb lists, and a pass when an exact indexed path or identifier is
  named, or two tokens match title/headings/tags/description, or three match the body.
  `orientation.rs` turns passing sections into cards and falls back to configured
  entrypoints on the first task.
- **Index context** runs after a successful built-in `index` call.
  `path_knowledge.rs` selects File/Purpose rows, `knowledge_sources` documents and
  `knowledge_paths` matches for exactly that file. The tool result is never changed.

Selection is bounded and fail-open (`run_bounded` in `delivery.rs`): it runs as blocking
work with a `DELIVERY_TIMEOUT` deadline of 1.5 s (orientation gets up to 8 s while a
session-start warm-up of the same checkout is still building the index). A timeout, an
unbound or unavailable checkout, a selector error or a panic yields no cards and never fails
the turn or the tool call; abandoned work finishes in the background, and the skip is logged
at most once per 30 s.

What may be delivered unasked is decided in `delivery.rs`, after selection and before any
card cap: `draft` and `deprecated` documents never become automatic cards, and documents
matching `[orientation] retrieval_only` in the manifest are served only by explicit
retrieval. Each cited record is labeled by its evidence against current sources:
`unchanged` (delivered as authored), `unverified` (no acknowledgement; delivered, labeled),
`changed` (a supporting source differs from its acknowledgement; delivered, labeled) or
`missing` (a supporting source vanished; only the citation and label are delivered, not the
text). A failure to evaluate evidence reads as `unverified`.

Delivery is decided per agent. The registry, index and limits are shared by a runtime, but each
`KernelContext` carries its effective delivery settings (`repository_delivery()`): the profile's
`[agent.repository_knowledge.delivery]`, with a delegate's
`RepositoryKnowledgeDeliveryOverride` (`settings.rs`, from
`[delegates.repository_knowledge.delivery]`) applied by `apply`. Orientation, index context,
the turn budget, post-compaction re-delivery and the session-start warm-up read those
settings, so one delegate can receive cards while the root and the other delegates do not.
Retrieval guidance is attached per agent; the "retrieval tools excluded" warning is logged
only when no agent of the runtime can use `repo_knowledge_query` and `repo_knowledge_get`.

`budget.rs` charges both stages to one per-turn allowance (two cards, 600 estimated
tokens, 4 KiB) in stable order and refuses cards already represented in effective
history. Delivery state is rebuilt from card provenance marks on resume and after
compaction, never from a cache. `diagnostics.rs` keeps local matched, delivered,
suppressed and fetched counters.

## Maintenance

`check.rs`, `scaffold.rs`, `acknowledge.rs`, `evidence.rs` and `export.rs` implement the
deterministic maintenance operations behind `crates/agent/examples/repository_knowledge.rs`
(`refresh`, `map`, `check`, `scaffold`, `acknowledge`, `eval`). Every write follows the plan /
apply shape in `maintenance.rs`: the plan records a preimage hash of each target, apply
re-validates all of them and writes atomically, never under `.git/` or `.agents/`, never
through a symlink and never as a commit. `acknowledge` writes
`.qmt/knowledge/evidence/<document>.json`: per record, a hash of its text and of every
`knowledge_sources` file. Evidence hashes report drift, never truth: `check` only sees
changes to listed sources, and a document without evidence is never reported, only
delivered as `unverified`.

Related: [execution.md](../../agent-kernel/knowledge/execution.md) for the hooks these adapters join, and
[sessions.md](../../agent-services/knowledge/sessions.md) for the effective-history and compaction rules delivery uses.
