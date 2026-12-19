# Design

## Context

See proposal.md (Why). All of the work is in `querymt-gpui`. The current code already provides each piece the feature needs:

- **Selection.** Transcript Markdown is drawn by `src/ui/md.rs` `KeptMarkdown` over a gpui-kit `TextView` backed by `TextViewState` (gpui-base 1.0, `src/text/state.rs`). Selection is window-wide: `gpui_kit::base::TextSelection::selected_text(window, cx)` returns the selected text in document order. This is what Copy and Ctrl+C copy. Each view's `TextViewState` also exposes:
  - `selected_text()`: this view's part of the selection;
  - `selected_source_range()`: the Markdown source range of the selection;
  - `bounds_for_source_offset(offset, CaretAffinity)`: the caret box at a source offset, in window coordinates, from the last painted frame, or `None` when not painted;
  - `is_selecting()`: true while a drag is in progress.

  The selected text and a position for a floating button are therefore both available, and the gate passes. Touch selections are reported separately (`TextSelection::touch_selection`) and have their own edit menu.
- **Agent replies.** `src/ui/session_view/items.rs` `agent_message` renders an agent reply through `rc.md.markdown(find::reply_view_id(&item.key), …)`. User messages use `find::user_view_id`. Reasoning, tool cards and commands use other ids. The view id therefore tells an agent reply apart from other content.
- **Context menu.** `src/ui/text_menu.rs` `open` builds the transcript's right-click menu: "Copy" when the selection is not blank, then "Select all". It reads the selection when the menu opens, because pressing the menu would clear it. `menu_for` draws the open menu from its own view as `deferred(anchored())`, wrapped in `keep_text_selection` so that a press on it keeps the selection. `KeptMarkdown::render` calls `open` on a right-button release.
- **Waiting inputs.**
  - `src/ui/session_view/body.rs` `waiting_bubble` is a `halo_pill` with a clock icon and the count. Clicking it toggles `ChromeState::waiting_open`.
  - `waiting_panel` lists `SessionView::pending_inputs` (`src/session.rs` `PendingInput`). Each row has a state label, the text, a `kit::copy_button` (#1366) and a remove button calling `SessionPane::discard_queued` (#1367). The list sits in a `max_h(256)` scroll region over the transcript. Both are placed in the dock row built in `body.rs`, above the composer.
  - `ChromeState::close_popover` closes the open popover on Escape, the waiting list first.
- **Sending.**
  - `src/ui/session_view/composer.rs` `SessionPane::send_session_prompt_as` trims the composer text. It returns early when the text and attachments are both empty, recognises a slash command (`recognise`) and checks `readiness`. It then calls `AgentsStore::send_prompt` (`src/store/hub.rs`) and clears the composer.
  - `OpenSession::send` (`src/session/open.rs`) builds the content with `store/wire.rs` `prompt_content`: one `text` block, then the attachments. It starts a turn when idle. While running with turn control, it adds a `PendingInput` with the full text and sends `_querymt/session/steer` or `queue` (#1370's split button picks the `Delivery`; Alt sends the other one once).
  - `composer_actions` enables the send button and shows the split only when `has_draft` is true (text or attachments).
- **Drafts are per pane.** `ComposerState` (`src/ui/session_pane.rs`) belongs to the pane, not to a session. `SessionPane::show` does not clear it, so the typed draft follows the pane when the user switches sessions.

## Goals / Non-Goals

**Goals:**
- Reuse the app's own controls: the `halo_pill` dock bubble, the waiting-list row layout, `kit::copy_button`, `kit::wrap_tip` with a key hint, and the `PopupMenu` of `text_menu`.
- Keep the whole feature client-side. The prompt keeps its wire shape (one text block).

**Non-Goals:**
- Changing gpui-kit. Everything needed is already public in gpui-kit 1.0.
- A structured quote type in the session core or on the wire.

## Decisions

### D1. Quotes are appended to the typed text as Markdown blockquotes

The sent text is: the trimmed typed text, then one part per quote, in the order added, with one blank line between parts. Each quote is its lines prefixed with `> ` (an empty line with `>`). If the quote has a comment, the part continues with a blank line and the trimmed comment. Example:

```text
See below

> Use SQLite?

No, Postgres

> Step 2
> Step 3
```

A pure function, `compose_prompt(text, &[PendingQuote]) -> String` in a new `src/session/quotes.rs`, builds it, and its unit tests pin the format.

- **Why after the typed text.** Every paragraph between one quote and the next is unambiguously that quote's comment. With quotes first, the last quote's comment and the typed text would be two plain paragraphs that neither the reader nor the model could tell apart. The typed text then reads as the message, and the quotes as point-by-point replies, which is how the tester described using it.
- **Why Markdown text.** The user's own message is already rendered as Markdown (`render_user_message`), so quotes show as blockquotes with no new UI. History, other clients and models all get plain, readable text. ACP `resource` blocks or `_meta` fields would add wire surface. Clients would also have to render them, and other ACP agents ignore `_meta`.

### D2. The quoted text is what Copy copies

A quote's text is `TextSelection::selected_text`, trimmed: the same plain text the menu's Copy and Ctrl+C give. The text is read when the pill is pressed, or when the menu opens (as `text_menu::open` does for Copy), because the press clears the selection.

Alternative: quote the Markdown source (`selected_source_range`). That keeps code blocks and emphasis. But a partial selection's range can start inside a code fence or emphasis run, and an unbalanced fence would swallow the rest of the prompt, including the typed text. Plain text is always safe. See Open questions.

### D3. Pending quotes live in the store, keyed by session

`AgentsStore` gets `quotes: HashMap<SessionKey, Vec<PendingQuote>>`, where `PendingQuote { id: u64, text: String, comment: String }`. It is in memory only. The store gets these methods:

- `add_quote(key, text) -> id`;
- `set_quote_comment(key, id, comment)`;
- `remove_quote(key, id)`;
- `quotes(key)`;
- `take_quotes(key)`.

Each one notifies observers.

- **Why the store.** The pane's draft is per pane (see Context), but a quote is about one session's reply, so it must not follow the pane into another session. The store outlives the `OpenSession` (which is dropped when no surface shows it) and is shared by the main window and the quick panel. Both therefore show the same quotes for the same session.
- **Lifetime.** The map entry is dropped when the session is deleted, and nothing is saved across a restart.

Comment editing needs a window-bound input. The pane keeps a `TextareaState` per quote id that it shows, created when its row is first rendered, and writes each change to the store with `set_quote_comment`. Entries for ids that no longer exist are dropped on render.

### D4. The floating Quote pill is drawn by the reply view that holds the selection's end

`agent_message` marks its `KeptMarkdown` as quotable, giving it the session key. `Kept` already tracks every transcript Markdown view by row. For each frame it records the views that have a non-empty selection in row order (`TextViewState::selected_source_range`). The selection's end is in the last of these views.

That view draws the pill, provided four conditions hold:

- the view is quotable;
- no drag is in progress (`!is_selecting()`);
- the session takes prompts;
- the caret box at the range's end (`bounds_for_source_offset(end, Upstream)`) is painted.

The pill is drawn the same way as `text_menu::menu_for`: `deferred(anchored().position(caret.bottom_left() + 4px))`, snapped to the window with a margin and wrapped in `keep_text_selection`. That way the press does not clear the selection before the click reads it. A selection whose end is scrolled away has no caret box, so the pill is hidden until the end comes back into view. The owner of the end is decided from the previous frame's ranges. These settle when the drag ends, so a one-frame lag cannot be seen.

The pill itself:

- **Look and content:** `kit::button` ghost style in a `halo_pill`, with the quote icon (`IconName::Quote`; gpui-kit-assets 1.0 ships `icons/quote.svg`) and the label "Quote".
- **Tooltip:** `kit::tip_with_stroke("Quote without comment", "alt")`, which is not desktop-only, so the web build gets it too.
- **Click:** reads `ClickEvent::modifiers().alt`. With Alt it calls `add_quote` and nothing else. Without Alt it also opens the quotes list and focuses the new row's comment. Either way it then calls `TextSelection::clear`.

### D5. Context menu items

`text_menu::open` takes an optional `QuoteTarget` (store handle and session key). `KeptMarkdown` passes it when its view is quotable, the session takes prompts and the selection's end is in this view (D4). With a target and a non-blank selection, the menu inserts "Quote" (D2 text, no comment) and "Quote with comment" (same text, opens the list, focuses the comment) after "Copy" and before "Select all". Link items keep their place above the separator.

### D6. Count pill and list reuse the waiting bubble and panel

The dock row gets a `quotes_bubble` beside `waiting_bubble`: the same `halo_pill`, a quote icon and the count, with the tooltip "N pending quote(s)". The list is a `quotes_panel` with the same frame as `waiting_panel` (border, overlay fill, `max_h(256)` smooth-scroll region).

Each row has:

- the quote, clamped to three lines with the muted blockquote bar from the Markdown style;
- under it, a one-line-at-rest auto-growing `Textarea` with the placeholder "Add a comment…";
- `kit::copy_button`, which copies `compose_prompt("", &[quote])`;
- a remove button with the same look and tooltip pattern as the waiting list's remove.

`ChromeState` gets `quotes_open`. Opening either list closes the other, and `close_popover` closes `quotes_open` first. Escape in a comment field returns the focus to the composer (`restore_focus`), as the other composer popovers do. The list closes when the last quote is removed.

### D7. Sending

`send_session_prompt_as` changes as follows:

```mermaid
flowchart TD
  A[typed text, attachments, quotes of this session] --> B{all empty?}
  B -- yes --> Z[return]
  B -- no --> C{recognised slash command?}
  C -- yes --> D[readiness; send text only; quotes stay]
  C -- no --> E{readiness ok?}
  E -- no --> F[keep text, attachments, quotes]
  E -- yes --> G["compose_prompt(text, quotes)"]
  G --> H["AgentsStore::send_prompt (idle, steer or queue)"]
  H --> I[take_quotes + clear composer]
```

- **Button state.** `composer_actions` and the split-send condition use `has_draft || has_quotes`, so a prompt made only of quotes can be sent, steered or queued.
- **Unchanged paths.** `OpenSession::send` already puts the full text in `PendingInput.text`, so the waiting list shows the quotes and its copy button copies them. No change is needed there, or in `prompt_content` or the session core.

### D8. Web build

All of the above is shared code. The pill, menu, list and send work for mouse selections in the browser, and `cx.write_to_clipboard` is what the existing web copy buttons use. Touch selections (long press) keep their own edit menu and get no Quote action in this change (Open questions). No new `cfg(target_family = "wasm")` branches are needed. `kit::tip_with_key` is desktop-only, which is why D4 uses `tip_with_stroke`.

### D9. Previews

The film harness (`src/film/scene.rs` `RawStep` and `Action`) has no way to select text, press the right button or hold Alt. It gets three step options:

- `drag = { from, to }` (targets or `{ at = [x, y] }`), delivered as raw mouse down, move and up events;
- `right_click = <target>`;
- `alt = true` on a `click`.

A harness scene, `film/scenes/message-quotes.toml`, films a fixture session with a streamed reply and writes stills of the pill with its tooltip, the context menu and the open quotes list with one commented and one plain quote.

## Risks / Trade-offs

- [A selection that ends in non-Markdown content (a `selectable::Block` in a tool card) is not tracked by `Kept`, so a reply earlier in the same selection could claim the end] → `Kept` also records `selectable` blocks with a selection, as non-quotable. A test covers a selection from a reply into a tool card.
- [Quotes are cleared when the prompt is handed over. If delivery then fails, they are lost, as the typed text is today] → This matches the composer's behaviour. Restoring both is listed as an open question rather than special-cased for quotes.
- [Long quotes make long prompts] → No limit is added (no new knobs). The list clamps the display only.
- [The pill can cover the line under the selection] → It sits under the caret box of the end. Pressing it does not clear the selection, and pressing elsewhere clears both.

## Open questions

1. **Plain text or Markdown source.** Should a quote keep the reply's Markdown (code blocks, emphasis) when the selection covers whole blocks, falling back to plain text for partial ones? (D2)
2. **Order.** Quotes after the typed text was chosen to keep comments unambiguous (D1). Does the owner want them before?
3. **Labels.** The pill is labelled "Quote" and its plain click adds a quote *with* a comment, while the menu's "Quote" adds one *without*. Should the pill read "Quote…" or the menu item "Quote without comment", so that one word means one thing?
4. **Scope of quotable content.** Should quoting also work in the user's own messages, reasoning, tool output and the diff view?
5. **Touch.** Should the touch selection's edit menu (web on tablets) get Quote and Quote with comment?
6. **Restart.** Should pending quotes survive an app restart? Drafts do not today.
7. **Failed delivery.** Should a failed send put the typed text and the quotes back? That would be a composer change for both.
8. **Slash commands.** Quotes stay pending when a command is sent (D7). Should a prompt-template command take them as arguments instead?
9. **Shortcut.** Should there be a key to quote the current selection? None is added.
10. **Agent awareness.** If agents should see quotes as structured data (for example to answer each one separately), that needs an ACP `_meta` or content-block convention. It would be a protocol change outside this client-only change.
