# Chosen by us

| Choice | Reason and trade-off |
| --- | --- |
| Recognize an exact first token in Desktop. Share side-question readiness across Send, shortcut and palette. Prefix the whole draft from the palette; complete only the command token inline. | Older agents treat unknown slash text as ordinary input. Local interception prevents recording the question. The exact spelling is reserved in Desktop; no changes to agent prompt expansion. |
| Use a capability-discovered session request, a matching cancel request and one private notification with a client-generated ID. | Admission can clear the right draft before generation ends. The ID handles early output, late cancellation and reconnection without broadcasting or polling. |
| Hold one slot on the owning session, associate it with the calling connection and run the inference outside the actor. | Competing clients cannot start a second request or read each other's answers. No global request map, foreground lease or queue. A busy inference backend can still serialize model work. |
| Capture the last coherent committed step, not the live token buffer. Pin the selected session configuration and use the usual projection on a private copy. | A half-written answer or missing tool result would be misleading. A result committed after the snapshot is deliberately absent. |
| Use one no-tools model call with visible text deltas or one final delta for a non-streaming model. | Works with existing inference interfaces, without a second agent loop, replay state or synthetic typing. |
| Record a separate maintenance attempt using the existing optional service discriminator. | Count spend without moving the main cycle. Older readers may group it with compaction, but still read the session. |
| Keep only the transient exchange per full session key in the Desktop store. Replace on acceptance, clear on explicit reload or dismissal. | Navigation can drop the session entity; explicit reload can keep it. Neither entity lifetime nor history is the right owner. |
| Compose pending quotes as for chat, then use ordinary file handling. Map JSON to `text/plain` only in the outgoing side copy. | The draft includes the quoted passage. A one-line MIME change lets existing UTF-8 conversion handle JSON without changing ordinary sends. |
| Keep the submitted input with the transient exchange only until visible text starts. Reuse undelivered draft merging on early refusal. | The user can correct and retry without losing intervening edits, guessing PDF support or maintaining a second draft. |

## Context and scope

For `/btw Why does this build need two targets?`, the existing composer is the only input. The answer can refer to a completed step of work in progress. It does not become an instruction to the agent. This is a private exchange with the submitting client, not a private inference service: the selected provider still receives the question and relevant context under its existing terms.

One draft covers Desktop and the backend after the session-local scroll change. No new setting, process-wide service, slash command record, normal prompt fallback, tool, history type, storage migration or transport. No changes to session loading, provider code, plugin host, ABI, permission rules, credential resolution or mesh protocol.

## Submission and rendering

In `querymt-gpui` (`crates/querymt-gpui/src`), intercept in `ui/session_view/composer.rs` `send_session_prompt_as` after synchronizing the draft and before `recognise`, quote consumption, `Delivery`, clearing or forcing Tail. Match the exact `/btw` token followed by whitespace or end of input. In `readiness` keep connection, loading, read-only and error checks. Share side availability (capability, ownership and no active question) with the palette; only submission needs nonblank question text. Do not use the running-turn `can_control_run` or queue test for this operation. In `composer_actions` show the existing Send action for a side draft before the Stop-only and `split_send` branches, keeping Stop for the main run. Click and keyboard use the same path even with the alternate delivery modifier. Leave ordinary controls unchanged.

Use a single Desktop entry with required input. In `ui/keys/palette.rs` `run_slash_command` and `ui/slash.rs` `prefill_slash`, prefix the entire existing draft, even `/compact notes`, without executing it. Do not use the ordinary command-word replacement for this palette action. Inline `complete_slash` uses `complete` to replace only the partial first token and preserve its suffix. Intercept typed `/btw` even if unsupported.

Check `_querymt/capabilities` via `store/connection.rs` and the session's ownership. Refuse an attached, peer-owned session with: "This session belongs to another machine, so /btw is unavailable here." Direct connections to a remote WebSocket agent that owns the session are supported. A remote inference node is not a remote session owner.

Strip the prefix and pass the remainder and a snapshot of this session's pending quotes to `session/quotes.rs` `compose_prompt`. Preserve ordinary quote and comment order and separation. Read `store/quotes.rs` `quotes` without taking them. Before RPC, check every attachment for picture, PDF or known text, including `application/json`. For any other type send nothing and say: "Only pictures, PDFs and text files can go with /btw. Remove the other files and try again." Use `store/wire.rs` `prompt_content` with the current image preference. No separate upload, file-reading tool or ordinary `OpenSession::send`.

In `store.rs` `AgentsStore`, keep only the current transient exchange and its pending submission keyed by `session/open.rs` `SessionKey` (agent plus session), not an `Entity<OpenSession>`. `store/hub.rs` `OpenSessions` holds weak references and `ui/session_pane.rs` `show` and `clear` can drop the last strong reference. Route updates even when no pane shows that key. On return, render the latest exchange from the store without restoring it from history. Conversely, `OpenSession::reload` replaces only the view: explicitly retire the matching exchange at reload, not on ordinary navigation. Keep this local to Desktop; no changes to session loading or replay.

Check connection generation, request ID and `store/drafts.rs` `Draft::edit` on acknowledgment. On rejection leave all input in place and explain why. On acceptance clear only the unchanged submitted revision under its original key, even when another session is visible. Quotes live separately: remove only submitted quotes whose IDs and contents still match. Leave new quotes and edited comments alone.

Use a stable auxiliary row outside `SessionView` history, following `ui/session_view/transcript.rs` `sync_requests` without making it a pending permission request. Use the existing subdued surface and muted label, normal readable reply text and the `ui/session_view/items.rs` `turn_actions` copy icon, tooltip and check feedback. Copy the side answer, not the preceding ordinary turn. Preserve the existing reader anchor when adding, remeasuring or removing that row. Do not call `scroll_to_end`, change follow mode or write a temporary row identifier as the restore anchor. Reuse the landed scroll behavior, not a separate scrolling rule.

## Attachments and early refusal

`ui/start.rs` `mime_for` assigns `application/json`. On the side request's attachment copy alone, set that MIME to `text/plain` in one line before `prompt_content`. That function sends the original blob with the supplied MIME. `crates/agent-core/src/model.rs` `convert_prompt_blocks` already decodes `text/*` as UTF-8. Do not parse JSON, modify the original attachment or change the shared MIME table.

Use `validate_prompt_blocks`, `convert_prompt_blocks` and ordinary limits unchanged, including any `max_prompt_bytes` set by an embedding program. Before acceptance use `crates/agent-kernel/src/agent/session_actor.rs` `validate_model_image_support` exactly as for chat. Pass PDFs to the selected adapter without a capability prediction or a second validation gate. OpenAI Chat Completions can refuse a PDF; mistral.rs can silently skip it, as in ordinary chat. No provider workarounds or changes in this draft.

Until the first nonblank visible answer, retain the original submitted `/btw` text, files and unformatted quotes with the transient request. If the provider refuses before that point, show its reason. Follow `store/hub.rs` `OpenSessionEvent::Undelivered`: use `edit_draft` and `Draft::put_back` under the original key, putting missing submitted input before intervening text and files rather than overwriting them. Restore consumed quotes with their comments, not a second copy of the composed text. Skip input still present, matching files and quotes by identity; keep newer edits. Restore once, never auto-send. Discard the recovery copy on first visible text or termination. An error after text starts stays with the partial answer. Dismissal and reload are not provider refusals.

## Private exchange

Use the existing session extension router (`crates/agent-kernel/src/extension/router.rs` `session_scoped`) and method discovery. Wire names have the ACP leading underscore; registration and capability names use the existing normalized form. The following lines illustrate one successful exchange; `prompt` is the ordinary ordered ACP block array without the command prefix.

```json
{"jsonrpc":"2.0","id":1,"method":"_querymt/session/btw","params":{"sessionId":"s","requestId":"q1","prompt":[{"type":"text","text":"Why two targets?"}]}}
{"jsonrpc":"2.0","id":1,"result":{"requestId":"q1"}}
{"jsonrpc":"2.0","method":"_querymt/session/btwUpdate","params":{"sessionId":"s","requestId":"q1","update":{"sessionUpdate":"agent_message_chunk","messageId":"019412c8-4c00-7000-8000-000000000001","content":{"type":"text","text":"One is for the host."}}}}
{"jsonrpc":"2.0","method":"_querymt/session/btwUpdate","params":{"sessionId":"s","requestId":"q1","update":{"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}}}
```

`_querymt/session/btwCancel` takes `sessionId` and `requestId`, acknowledging with an empty result. It cannot affect another connection or newer question. Rejections use existing ACP errors with useful messages. After admission, `max_tokens`, `refusal`, `error` and `cancelled` distinguish other terminal paths from `end_turn`. Only `error` includes an error object; only one terminal outcome wins. No notification is required after disconnection.

`crates/agent-acp/src/stdio.rs` `serve_stdio` has the connection's bridge, but `call_ext_method` normally drops call-specific extras. Both WebSocket dispatchers in `crates/agent/src/acp/websocket.rs` already give `crates/agent-acp/src/shared.rs` `dispatch_rpc_message_with_context` a `session_bridge`. Supply the bridge and connection lifetime for these calls through the existing `TypeMap` and `AgentRuntime::call_extension_method`, preserving session scoping. Do not reassign the session's main bridge. Use `crates/agent-kernel/src/acp/client_bridge.rs` `ClientBridgeSender::notify_ext` on this sender alone. The registered global notifier broadcasts, so it is not suitable. No event fanout, delivery cursor, normal `session/update` or persisted notification for text.

```mermaid
sequenceDiagram
    participant D as Desktop
    participant A as Session owner
    participant M as Selected model
    D->>A: btw(session, request, blocks)
    A->>A: Reserve slot, validate and snapshot
    alt Refused
        A-->>D: Reason, input unchanged
    else Accepted
        A-->>D: Acknowledge request
        A->>M: Separate accounted request with remembered schemas; no tool execution
        loop Visible answer
            M-->>A: Text
            A-->>D: Private delta
        end
        A->>A: Settle and release slot
        A-->>D: Private terminal outcome
    end
```

Reserve the side slot before asynchronous preparation. The session actor owns only the active identity, cancellation and lifetime needed to release that slot; use independent cancellation, not `RunSlot` or `session/cancel`. Desktop records the pending identity before sending. If notifications beat the acknowledgment, associate them with that pending request and display only after acceptance. Only a visible row can be dismissed. Explicit reload or teardown invalidates the matching identity immediately and cancels active work. If acceptance is still pending, retain only the correlation needed to cancel on a late success on that connection; never clear a newer draft or recreate a row. A late cancellation must not touch a replacement request. Disconnect cancels the caller's work even if the provider is not producing chunks. Drop late updates by request and connection generation. A session switch alone never sends output to the newly selected session. Release the matching slot on rejection, completion, failure, cancellation and teardown, not on completion of an unrelated main run.

## Read-only context and inference

The normal path in `crates/agent-kernel/src/agent/session_actor.rs` `start_run` occupies the foreground and emits durable prompt events. Avoid it entirely. Use the loaded profile owner resolution in `crates/agent-kernel/src/agent/handle/session_control.rs` `local_session_ref` and verify the endpoint is local to that agent. `SessionEndpoint` has no private forwarded side-call channel. Never answer from a copied remote history. Keep existing session access and model principal checks.

At admission pin the selected session provider configuration, model, route, applicable system context and generation settings. Use the in-flight selection when a run is pinned; otherwise resolve the current session selection. `crates/agent-kernel/src/session/provider.rs` `SessionHandle::resolve_model`, `snapshot` and `output_target` already keep model routing, credentials, permissions and native replay together. Do not reuse the title service's local-only model construction. Reject a missing or unusable target before accepting; do not silently reroute or wait on the main run. Run provider work outside the actor, without holding the registry or actor across inference.

Use the committed session history at acceptance, not the Desktop's window or a later read when the worker first runs. `crates/agent-kernel/src/agent/execution/turn.rs` `History::commit` writes each message. On a private copy, exclude an unfinished compaction boundary **before** choosing the effective history, so a lone request does not cut away prior context. Use `crates/agent-core/src/history.rs` `filter_to_effective_history` and exclude the trailing assistant tool-call batch and its partial results until all expected call IDs have results. Keep earlier complete pairs, the latest committed prompt and completed summary. Do not use `SessionHandle::get_effective_agent_history` here: it invokes `repair_unmatched_tool_calls`, which would falsely tell the model the live tool was cancelled. No repair, write, compaction or wait for the next commit. Never rewrite the session to fit a side request.

Project the copy using `crates/agent-core/src/projection.rs` `project_request`, the actual replay target, ordinary prompt limits and tool changes disabled. Append the question only to this request as a final user message. Do not persist a continuation notice. Explicitly supply an empty tool slice: `crates/providers/anthropic/src/request.rs` and `crates/providers/openai/src/api.rs` otherwise allow fallback to configured tools. Do not dispatch a returned tool request or start another step. Do not run prompt expansion, history hooks, title generation or downstream agent stages for the exchange.

Use a separate `ChatCall` with no shared writable conversation state. Never feed response IDs, continuation output or the side request into subsequent calls. `crates/providers/openai/src/api.rs` `reject_reserved_extra_body_keys` enforces stateless Responses calls; `crates/providers/codex/src/api.rs` `cache_affinity_key` concerns caching, not a transcript. Do not confuse cache affinity with a conversation cursor. If a target cannot isolate a call using existing interfaces, refuse rather than mutate the main conversation. No changes in `crates/querymt/src/plugin` or to provider contracts.

## Accounting and privacy

Reuse the invocation pattern of `crates/agent/src/session_title/request.rs` `Titles::request` and `send`, not the service, prompts, model, length rules or title deadline. Keep stream consumption and settlement in `querymt-agent-services`; never execute tool calls from the side stream. Process legacy and structured chunks with `ChatStreamAccumulator` and their correct terminal semantics. Emit visible text once, never reasoning or tool arguments. Drain trailing usage; preserve available usage on cancellation or failure. Do not turn a response failure into a second model call.

`crates/agent-services/src/accounting/cycle.rs` `CycleAccounting::begin_maintenance` and `crates/agent-services/src/accounting/dispatch.rs` `AttemptOperation` give the owning session an independent cycle, pricing and durable settlement. Use a distinct `AttemptPurpose::Btw` with the established `crates/agent-protocol-types/src/accounting/mod.rs` `AttemptRefWire` encoding (`compaction` with optional `service: "btw"` on the wire, mapped back on read). This discriminator does not create a global service. Older readers group it under auxiliary compaction; they must still read totals and continue. Keep `_meta.querymt.usage` main-only, deliver accounting through existing channels. Do not save raw provider errors in the ledger.

Route `btwUpdate` to the matching transient store entry in `crates/querymt-gpui/src/store/connection.rs` before normal history handling. Never create an entry from an unsolicited or late delta. Temporary means no chat history or later model context. The existing developer wire log is off by default and can show the user's own traffic when enabled. Leave it unchanged.

## Boundaries and verification risks

The kernel needs session ownership, a short-lived slot and access to pinned selection because the client cannot reproduce those safely. Keep projection helpers in `querymt-agent-core` only where needed and request work in `querymt-agent-services`; use the existing `querymt-agent-acp` adapter and `querymt-agent` WebSocket bridge. Do not raise the kernel allowance or create a public runtime framework. Native and web `querymt-gpui` consume the same RPC. Check `dashboard-server`, `remote`, `oauth` and the feature-light agent; there is no new dependency, feature, provider `wasm32-wasip1` build change, Python or mobile API change. Verify generated protocol consumers and older accounting readers. The public purpose enum addition can affect exhaustive Rust matches; document that impact.

Provider scheduling may delay a side answer; the agent does not interrupt or wait for the main run. Verify actual concurrency, context isolation and post-reload absence with a real supported streaming model in a disposable session. Stand-ins establish edge cases, not real provider support. Use an external test-only request capture or authorized loopback forwarding fixture, not product instrumentation, to inspect later outbound content. Never record authorization headers, personal sessions or unsanitized provider traces.
