# Proposal

## Why

Agent replies are often long. To answer one of their questions or comment on one point, the user now has to select it, copy it and paste it into the composer as a quote by hand. A tester asked to quote a selection in one step and to add a separate comment to each quote, outside the main input. The owner specified the controls: a floating Quote button, two context-menu items and a pending-quotes list.

## What Changes

- Selecting text in an agent reply in QueryMT Desktop (GPUI) shows a floating **Quote** pill under the end of the selection. A click adds a quote and opens its comment; Alt+click (Option on macOS) adds it without one. The tooltip reads "Quote without comment" with the Alt key hint.
- The transcript's right-click menu (today **Copy** and **Select all**) gains **Quote** and **Quote with comment** when the selection is in an agent reply.
- Pending quotes are counted in a pill in the dock row next to the composer, beside the waiting-messages bubble. Clicking the pill opens the list of quotes, built like the waiting-messages list. Each row can be copied and removed. A quote's comment is edited in its row, not in the composer.
- When the user sends a prompt (including a steer or queue while the agent works), the session's pending quotes are appended to the typed text as Markdown blockquotes, each followed by its comment. The quotes are then cleared. A prompt can be only quotes.
- Pending quotes belong to the session they were taken from, and stay with it while the app runs.

## Non-goals

- Any new ACP method, field or `_meta` key. The quotes travel as ordinary prompt text, so agents and other clients need no change.
- Quoting from user messages, reasoning, tool output, the diff view or the log view.
- Keeping quotes across an app restart, or syncing them to other clients or mesh peers.
- A quote-specific rendering of the sent message. It shows as the Markdown it is.
- New settings, limits on the number or length of quotes, or keyboard shortcuts for quoting.
- Changes to the agent, its runtime or its tools (`crates/agent-runtime`, `crates/agent`, `crates/agent-services`).

## Capabilities

### New Capabilities

- `desktop-message-quotes`: Quoting a selection of an agent reply in QueryMT Desktop: the floating Quote button, the context-menu items, the pending-quotes count and list, the comment, and how the quotes become part of the sent prompt.

### Modified Capabilities

None.

## Impact

- `querymt-gpui` only (native and `wasm32-unknown-unknown` web build, same code; no feature flag changes). Affected areas: the transcript's selectable Markdown (`src/ui/md.rs`) and its right-click menu (`src/ui/text_menu.rs`), the session view's dock and composer (`src/ui/session_view/body.rs`, `composer.rs`), the store's prompt send path (`src/store/hub.rs`), the film harness (`src/film/scene.rs`) and `knowledge/ui.md`.
- The prompt sent over ACP keeps its shape: one `text` content block (plus attachments, as today). Only the text is longer. No public Rust API, TOML/JSON config, hook, middleware, ACP or provider wire shape, Extism contract, session DB schema, Python binding or typeshare type changes. Nothing is **BREAKING**.
- `querymt-agent-session-core` is unchanged. A sent quote is part of the user message, and existing projection and history replay show it.
- No new dependencies.

## Open questions

Listed in design.md, "Open questions": plain text or Markdown source; quotes before or after the typed text; the pill's and the menu's labels; quoting other content; touch; keeping quotes across a restart; failed delivery; slash commands; a shortcut; structured quotes for agents.
