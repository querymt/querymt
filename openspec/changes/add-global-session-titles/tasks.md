# Tasks

Run in the devShell with private state and no network except loopback. Results are of the last run.

## 1. Storage

- [x] 1.1 Add the generated title, its revision and the spent attempt; migration 0049; shown title in lists, search, load and references (D5). `session-titles / Manual titles always win`: `the_renamed_title_persists_and_is_searchable`, `legacy_baseline_upgrade_matches_fresh_install`. `cargo t-sqlite`: 387 passed, 1 skipped.

## 2. Service

- [x] 2.1 Register the service in `qmtcode` with strict settings and the providers of the process (D1). `One title model serves all profiles`: `profiles_share_one_title_model`, `chat_works_without_a_usable_title_configuration`.
- [x] 2.2 Start one attempt after the first completed turn (D2, D3). `A new session gets one automatic attempt`: `manual_titles_win_over_a_pending_one`, `failed_attempts_are_not_repeated`, `only_the_first_successful_turn_of_a_new_session_counts`, `only_new_sessions_get_the_automatic_attempt`, `steering_does_not_replace_the_opening_prompt`.
- [x] 2.3 Select text, make the request, check the answer and record the spend (D4). `Only bounded visible text is sent`, `Title spend belongs to the session`: `only_visible_recent_text_is_selected`, `stored_text_is_bounded`, `unusable_answers_keep_the_title_and_are_paid`, `compaction_hides_older_text_and_never_reveals_injected_text`, `sessions_older_than_prompt_parts_can_be_regenerated`, `one_deadline_covers_the_whole_request`, `usage_reported_late_or_before_a_failure_is_kept`, `effort_and_streaming_follow_the_title_provider`.
- [x] 2.4 Offer `regenerate` (D2, D5). `Clients regenerate through the service`: the tests above, and `failed_attempts_are_not_repeated` for a session that is not open.

- [x] 2.5 Keep title spend readable by earlier versions (D7). `Title spend belongs to the session / An earlier version opens a titled session`: `title_attempts_are_readable_without_the_service_field`. Also run with a build of `de75eaef4`: it loads and continues a titled session, hydrates its accounting and decodes its relayed events.

## 3. Desktop

- [x] 3.1 Add the button, the pending mark and the notices (D6). `Desktop offers regeneration in the title row`: `regenerating_acts_at_once_from_all_three_menus`, `a_failed_or_hidden_regeneration_is_reported`, `agents_without_a_title_service_keep_manual_editing`. `cargo t-gpui`: 2042 passed, 10 skipped.

## 4. Documentation and checks

- [x] 4.1 Document settings, data egress, the operation and the accounting purpose; CHANGELOG; desktop knowledge.
- [x] 4.2 `cargo t-agent`: 878 passed, 6 skipped. Kernel, core, services, protocol, ACP, mesh, delegation and scheduler suites pass. Clippy with the CI aliases, fmt, kernel boundary (unchanged at 49,655 lines), knowledge and `openspec validate add-global-session-titles --strict` are clean. The web, Python, mobile and reduced-feature builds compile.
- [x] 4.3 Run `qmtcode` with a stub model over stdio: background title, regeneration, manual title and reset, failures, restart, a second profile, and disabled, invalid, malformed and missing settings, also continuing those sessions after turning the service on. Press the button in the real desktop on a virtual display with a slow and a failing model.
