# Ask a temporary question with /btw

## Why

While the agent works, a user may want to ask what a change means without steering the work or adding another turn. Prefixing the current draft with `/btw` should ask that question in context and leave no conversation record.

## What Changes

- Desktop sends the draft after `/btw` with pending quotes, pictures, PDFs and text files, including JSON. Use ordinary message conversion and limits. Send works during a run independently of Stop. Only acceptance consumes submitted input.
- Rejection keeps the draft intact. If the provider refuses before any visible answer, show its reason and restore the question, quotes and files alongside intervening edits.
- Show one quiet, temporary inline answer in the originating session, with the usual response copy icon. Keep it across navigation, including while it streams. Dismissal or explicit reload clears it without stopping the agent.
- Answer once with the selected model, using the latest coherent committed context at acceptance. No tools. Count usage without adding the exchange to chat history or later model calls. The optional developer traffic log is unchanged.
- **BREAKING (Desktop input and ACP behavior):** Desktop reserves the exact `/btw` prefix rather than forwarding it as ordinary text or an identically named prompt command. The new session methods and private notification are additive and discovered through capabilities. Never fall back to a normal prompt on older agents.

## Non-goals

No separate draft, question list, follow-up conversation, saved answer, settings, new tool behavior, global service, mesh forwarding of another node's session, or scroll-position redesign. No changes to session loading or provider plugins.

## Capabilities

### New Capabilities

- `desktop-btw`: draft handling, attachment selection and temporary inline answers.

### Modified Capabilities

- `acp-session-updates`: add a private side-question exchange distinct from ordinary session updates, including cancellation, snapshot scope and non-replay.
- `llm-cost-accounting`: add independent attribution for temporary questions without changing the foreground cycle.

## Impact

- `querymt-gpui` (native and `wasm32-unknown-unknown`): composer, RPC handling and session view. `querymt-agent-acp` and `querymt-agent` (`dashboard-server` and embedded `dashboard`, also stdio): carry the calling connection to the extension. `querymt-agent-kernel` and `querymt-agent-services`: owner selection, read-only snapshot, independent dispatch without tool execution, and settlement. `remote` keeps existing inference routing; `oauth` keeps existing credentials. No new feature or dependency.
- ACP adds `_querymt/session/btw`, `_querymt/session/btwCancel` and `_querymt/session/btwUpdate`. No change to ordinary prompts, slash catalog records, hooks, middleware, tools or session updates. Add an accounting purpose in `querymt-agent-protocol-types`; extending the public Rust enum can affect exhaustive matches. Reuse the optional wire discriminator, keeping the generated purpose values readable by older clients. Verify generated types and downstream consumers. No new `querymt_agent::` entry point.
- No TOML/JSON settings, schema migration, session content persistence, Python or mobile API change, new log target, provider wire change, Extism change or provider ABI change. Update Desktop and ACP docs and the Unreleased changelog. Deliver one draft after the session-local scroll fix.
