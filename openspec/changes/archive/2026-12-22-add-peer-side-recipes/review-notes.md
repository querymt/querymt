# Review notes

## 4.3 Design Guides review of the peer recipe rows (checklist of `gpui-kit-design-guides`)

Reviewed from the code and the gpui tests (`peer_recipes` in `model_picker/tests.rs`), not in a
real window. **Not done, needs a human:** look at the rows in a real window in a light and a
dark theme at 900 x 560 (the window's minimum, `ui/mod.rs`) and tick 4.3. The test
`peer_rows_render_in_both_themes_at_the_minimum_window_size` only draws the rows in both
`Appearance::builtin` themes at that size and checks that they are built; it does not measure.

| Checklist item | Result |
| --- | --- |
| 1 Task clear | A peer's recipe row reads like a local one; the node is a tag `on <node>` in words. |
| 2 Action keeps its promise | Action line: `Use` (ready), `Not downloaded on <node>` (not ready), `Not supported: <reason>`. Enter does what the line says; a not-ready row does nothing and starts no request (test: no download, cancel, trust, `recipes/get`). |
| 3 Hierarchy restrained | No new colour: the `on <node>` tag uses the existing dim tag; a blocked row's title is `dim`. No primary button, no new badge. |
| 4 Could do less | No details, link, TOML, download, cancel, trust or remove on a peer's row (the details button and the Cmd/Ctrl+I path are off). |
| 5 Structure exact | Same row component and spines as a local recipe row; with no file the mono line is dropped, the title/tag line and the state lane stay. Not measured. |
| 6 Component system | Same `recipe_row`, same tag and flat button helpers; cursor is the pointer only when Enter does something. |
| 7 Every state | Ready, not ready, does not fit (with the peer's reason), unsupported, same id on two nodes: tested. Longer node names truncate with the title line (`truncate`, `min_w_0`). Not checked at larger text zoom. |
| 8 Real window | Open. |

Accessibility: the state is in words (`Not downloaded on <node>`, `Does not fit: <reason>`), not
colour alone; a blocked row is dimmed *and* says why; every action is reachable by keyboard
(Enter, arrows); no hover-only action. Contrast of the dimmed title (`p.dim`) in the two themes
needs the human look.

## 5.2 Compatibility with a build from before this change

Not ticked: the full run of two real nodes is open. What was run (the tree of the baseline commit
`4848b86a1` in a separate worktree, its own target directory):

- **Old node reads a new node's catalog.** The new build encoded a `ProviderCatalogSnapshot` with
  a plain model and a recipe entry (`rmp_serde::to_vec_named`, as Kameo does); the baseline
  `querymt-remote` decoded it: both entries are there, the second is the plain model
  `recipe:r` (the unknown `recipe` key is ignored). Result: ok.
- **New node reads an old node's catalog.** The baseline encoded a snapshot of its own shape; the
  new build decoded it: every entry has `recipe: None`, so there is no recipe row. Result: ok.
- **Selecting `recipe:r` on an old node** is refused there: the old agent takes every `recipe:` id
  for a recipe of its own and rejects one on another node. The old node only keeps reading the
  catalog; selecting a peer's recipe needs an upgraded requesting agent. The chat request itself
  has no new field (D1), and its resolution on the new node is tested in
  `provider_routing_tests.rs` (`a_peers_recipe_runs_with_its_options_under_the_resolved_models_quota`).

The two cross-build tests were temporary files (not committed). To close 5.2 a human has to run
the baseline `qmtcode` and this build as two mesh nodes (one with a ready recipe), open the model
list on the old one, check that the `recipe:` row is listed as a plain model and that selecting it
is refused with the session's model unchanged, chat with an ordinary model of the new node, then
list the old node's models on the new one.
