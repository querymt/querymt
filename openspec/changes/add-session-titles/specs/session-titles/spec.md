# Session Titles

## Purpose

Make conversations recognizable and searchable through optional model-generated titles and user-controlled names, without changing conversation content or planning intent.

## ADDED Requirements

### Requirement: The owner configures the title model
`[agent.session_title]` SHALL be an optional table, absent by default. When present, `agent.session_title.provider` and `agent.session_title.model` SHALL both be required non-blank strings (no defaults), and `agent.session_title.automatic` SHALL be a boolean defaulting to `true`. Unknown keys, wrong types and missing or blank required values MUST fail config load naming the offending field. Only that provider/model pair SHALL be used; no chat-model or mesh-provider fallback is allowed.

#### Scenario: Omitted service leaves manual titles available
- **GIVEN** a session owned by an agent without `[agent.session_title]`
- **WHEN** a turn completes, the client requests regeneration, and the client saves a manual title
- **THEN** no title model is called, regeneration reports `title_generation_disabled`, and manual save succeeds

#### Scenario: Configured provider and model are independent of chat
- **GIVEN** `[agent.session_title]` names a different provider/model than the selected chat model and sets `automatic = false`
- **WHEN** an eligible turn finishes and the user explicitly regenerates the title
- **THEN** completion alone does not dispatch a title request, and regeneration uses exactly the configured pair without changing the session's chat model

#### Scenario: Invalid service configuration is rejected
- **WHEN** the table has a missing or blank provider or model, a mistyped `automatic`, an invalid `reasoning_effort` value or type, or an unknown key
- **THEN** config load fails and identifies the field

### Requirement: Reasoning effort is configurable for titles only
`[agent.session_title].reasoning_effort` SHALL accept `low`, `medium`, `high`, or `max`. When set, it SHALL apply to automatic generation and explicit regeneration without changing chat settings. When omitted, the title provider/model's configured default SHALL apply. An unsupported explicit effort MUST fail generation rather than silently dropping the override or falling back to the chat model.

#### Scenario: Both generation paths use the configured title effort
- **GIVEN** a title model that supports `low` and a session whose chat effort is `high`
- **WHEN** automatic generation and then explicit regeneration run with `reasoning_effort = "low"`
- **THEN** both title requests use `low` and chat remains at `high`

#### Scenario: Omitted title effort leaves the provider default in effect
- **GIVEN** the title model has a configured default effort and the chat session uses a different effort
- **WHEN** a title is generated without `reasoning_effort` in the title service configuration
- **THEN** the title request sends no effort override and uses the title model's configured default, not the chat session's effort

#### Scenario: Unsupported title effort preserves the existing title
- **GIVEN** an explicit title effort that the configured provider/model cannot honor
- **WHEN** automatic generation or explicit regeneration is attempted
- **THEN** the name and title stay unchanged, no title patch or fallback-model request is sent, and explicit regeneration returns an actionable error

### Requirement: Automatic generation is a one-shot background operation
For a new unnamed locally owned interactive root session with automatic generation on, QueryMT SHALL attempt generation after the first successfully completed interactive turn with usable text. It SHALL NOT delay turn completion or later prompts, or start generation on list, load, reconnect, failed or cancelled turns, schedules or delegation children. It SHALL NOT automatically retry an attempted generation or backfill pre-upgrade sessions.

#### Scenario: First eligible turn gets a title without delaying chat
- **GIVEN** automatic generation is configured by omitting `automatic` and a fake title model that can be held pending
- **WHEN** an unnamed new root session finishes its first eligible turn and then another turn
- **THEN** both prompt responses complete while generation is pending, only one title request is made, and a valid result is published after the model settles

#### Scenario: Ineligible activity does not trigger generation
- **WHEN** a pre-upgrade session is loaded or prompted, a session runs a schedule or delegation, or a new session's turn is cancelled or has no usable text
- **THEN** those operations do not dispatch a title generation request

#### Scenario: Automatic failure does not retry on later turns
- **GIVEN** the automatic attempt fails or times out
- **WHEN** another turn finishes or the agent is restarted and the session is reopened
- **THEN** the fallback remains and there is no second automatic request; explicit regeneration remains possible

### Requirement: Title generation is bounded and does not run the agent
Generation SHALL make at most one tool-free request with up to 4,096 Unicode scalar values of conversation text. Only direct user text and final assistant text are eligible: the triggering turn for automatic generation, recent visible turns for regeneration. Attachments, tool and MCP data, reasoning, system prompts, injected context and undone messages MUST NOT be sent. Generation SHALL NOT add messages or invoke turn hooks or middleware.

#### Scenario: Regeneration sends only bounded visible text
- **GIVEN** a session with recent text, attachments, tool results, assistant reasoning, undone text and a large transcript
- **WHEN** the user regenerates its title
- **THEN** only bounded recent eligible text is sent; no tools are offered, and the transcript and intent remain unchanged

#### Scenario: Unusable or unavailable generation leaves the title intact
- **WHEN** explicit regeneration has no eligible text, cannot use the configured provider, exceeds 15 seconds, or yields no valid title
- **THEN** it fails with an actionable error, preserves the prior name and title, and sends no title-change patch

### Requirement: Title spend is attributed without changing chat usage
QueryMT SHALL account for dispatched title-model requests as auxiliary usage with purpose `session_title`, including usage reported for a rejected result. It SHALL charge the owning session, not a later prompt, and MUST NOT count title generation as an assistant step or as chat context usage.

#### Scenario: Rejected model result still accounts for usage
- **WHEN** the provider reports usage for a response that fails title validation
- **THEN** the session records the attempt under `session_title`, with no new main-response step or change in chat context occupancy

### Requirement: The effective title is durable and searchable
The effective title SHALL be the manual name, else the generated title, else the existing initial-prompt fallback when available. Clearing the manual name SHALL reveal the generated title or fallback without a model call. Session list, search and load SHALL report the same effective title. A title mutation MUST NOT rewrite planning intent or any message.

#### Scenario: Manual edit and reset preserve the generated title
- **GIVEN** a persisted generated title
- **WHEN** a user saves a manual title and later clears it
- **THEN** list, load and search reflect the manual title until reset, then the original generated title; a restart preserves the result, with no model call or intent change

#### Scenario: Effective title patch agrees with subsequent reads
- **WHEN** a title change is successfully persisted for an attached session
- **THEN** the client receives `session_info_update` with the effective title and any changed activity timestamp, and later list and load results agree; the title field is null only when no effective title remains

### Requirement: ACP supports explicit manual and generated title changes
QueryMT SHALL advertise `querymt/session/setTitle` and `querymt/session/regenerateTitle` on title-capable stores. Both accept a target `sessionId`; `setTitle` requires a `title` string or explicit null to reset. Trimmed manual titles and generated titles MUST be plain single-line text of 1-80 Unicode scalar values. Invalid input SHALL fail. Successful operations SHALL return the persisted effective `title` (nullable) and `updatedAt`.

#### Scenario: Unloaded local session can be edited over ACP
- **WHEN** an ACP client calls `_querymt/session/setTitle` with a valid name for a stored local session that has no live actor
- **THEN** it receives the committed title and activity time without loading the transcript or calling a model

#### Scenario: Invalid title mutation does not change state
- **WHEN** a client sends a missing, blank, multi-line or overlong title, or targets an unknown session
- **THEN** the request fails and no title change is published or persisted

#### Scenario: Explicit regeneration replaces the title only on success
- **GIVEN** an existing manual or generated title
- **WHEN** the user explicitly regenerates it and a valid result arrives
- **THEN** the result becomes the persisted generated and effective title, and any prior manual override is cleared in the same commit

#### Scenario: Manual edit wins against an in-flight generation
- **GIVEN** automatic or explicit title generation is waiting on the provider
- **WHEN** a manual save or reset commits before the generated result returns
- **THEN** the generated result does not overwrite that edit; an explicit regeneration reports a conflict

#### Scenario: Remote replicas cannot be renamed or regenerated locally
- **WHEN** a title mutation targets a session bookmarked as hosted by another node
- **THEN** the connected agent rejects it as unavailable for that owner and does not change the local copy or dispatch a model request

### Requirement: Desktop menus combine title actions in one entry
For a local session whose agent advertises `querymt/session/setTitle`, QueryMT Desktop SHALL offer one **Edit title** entry in the sidebar, Sessions list and open-session header menus. The row opens the editor, and a trailing icon button with a **Regenerate title** tooltip regenerates immediately. Title surfaces SHALL show a spinner next to the unchanged title while regenerating and report failure as a notification.

#### Scenario: Supported desktop menus edit the same session
- **WHEN** the user invokes either part of the combined **Edit title** entry from the sidebar, Sessions list or session header
- **THEN** the row body opens an editor showing the effective title, with save, cancel and reset; saving an edit or clicking the inline regenerate button targets the same agent and session; a committed result updates the visible rows, header and session picker without reopening the session

#### Scenario: Desktop cancel and failed regeneration preserve the title
- **WHEN** the user cancels the editor or clicks the inline regenerate button and the agent rejects the request
- **THEN** cancelling sends no request; clicking the button closes the menu and starts regeneration without a dialog; while pending the button is disabled if the menu is reopened; failure clears the spinner and displays a notification with the reason; neither changes the displayed title

#### Scenario: Unsupported desktop session does not offer title mutations
- **WHEN** the session is a remote replica, or its agent advertises neither title method
- **THEN** the menus omit the title entry
- **WHEN** a local session's agent advertises only `querymt/session/setTitle`
- **THEN** the menus offer the editor but disable the inline regenerate button with a tooltip explaining why
