---
name: querymt-demo-video
description: Make a demo video of QueryMT Desktop (the GPUI app) from real rendered app frames. Write a scene file, film it with the headless GPUI film harness, and compose the finished 1920x1080 MP4 with HyperFrames (window frame, cursor, zoom, captions, title cards). Use when the user wants a demo video, clip, screencast or film of a QueryMT feature, or wants an existing clip changed (story, timing, zoom, captions).
version: "0.1.0"
---

# QueryMT demo videos

A demo video is two layers, and they must stay separate:

1. **The app**: real `QmtApp` frames, rendered offscreen by GPUI (Metal on macOS) on a stepped
   fake clock. The film harness is `crates/querymt-gpui/src/film/`, driven by a scene file.
2. **The presentation**: a HyperFrames composition (`demos/shared/app-clip.html`) that puts the
   footage in a rounded macOS window and adds the cursor, click rings, zoom, captions and
   title/end cards. It reads the timing file the harness writes.

## Working contract

- **Every pixel of the app comes from GPUI.** Never mock app UI in HTML, CSS or images. If the
  feature can't be filmed yet, make it filmable (see [making-filmable.md](making-filmable.md)).
  HyperFrames only frames and annotates the footage.
- **Use the app's real path.** Clicks and typing go through real elements and handlers. Script
  only the far side of the boundary: the agent's answers (`stream`, `notify`, a scripted
  process). Never start a real `qmtcode`, a provider or the network. The clip must come out the
  same on every run.
- **Keep production code unchanged.** Test hooks (element ids, seams) go behind
  `#[cfg(test)]` or are inert (`test_support()`, an accessible name); never an extra element.
- **Look at the result before calling it done.** Check frames from the final MP4, not just
  the stills (see "Checking" below). A clip that rendered is not necessarily a clip that tells
  the story.

## Workflow

1. **Write the story as beats** before any TOML, for example: "a settled chat → open Mesh from the
   sidebar (wide) → zoom in on Turn mesh on + confirm → zoom out while it restarts → result".
   Decide which beat is *the* action; only that one gets zoom.
2. **Find out what the UI exposes.** Get the element ids of every target and the states the
   feature passes through, and work out what the agent must answer for each state. Read the
   feature's UI module and its tests (they usually already build the world you need).
3. **Make it filmable if needed** ([making-filmable.md](making-filmable.md)): `test_support`
   ids or accessible names (a role and an `aria_label` on a row), harness world options,
   scripted agent answers.
4. **Write the clip**: `demos/clips/<clip>/scene.toml` and `clip.json`. Copy the nearest
   existing clip (`switch-model` for a chat, `quick-status` for the quick panel, `mesh-enable`,
   `swarm` for sessions that come and go in the sidebar, `adhoc-agents` for an agent that acts on
   other apps). The scene's `name` must equal the folder name.
5. **Film and render**: `demos/film.sh <clip>` (film, assemble, lint, render, about a minute).
   Use `demos/film.sh --no-film <clip>` when only `clip.json` or the template changed.
6. **Check** (below), then adjust the timing and re-run. The scene file is read at run time,
   so editing it needs no recompile.
7. **Finish**: add the clip to the table in `demos/README.md`, and add its scene to the
   `the_demo_clip_scenes_parse` test in `crates/querymt-gpui/src/film/scene.rs`. If you changed
   the harness or the template, also run the tests:
   `cargo nextest run -p querymt-gpui --bins -E 'test(/film::/)'` and
   `node --test demos/build.test.mjs`.

Outputs: footage, stills and the timing file go to `target/film/<clip>/`, the HyperFrames
project to `target/demos/<clip>/`, and the video to `target/demos/<clip>.mp4`. Nothing under
`target/` is committed.

## Scene cheat sheet

The full format is in `crates/querymt-gpui/knowledge/development.md` ("Filming demo clips");
it is authoritative if anything here drifts.

```toml
version = 1
name = "my-clip"                 # = folder name
fps = 30
size = [1280, 800]               # logical; captured at 2x
theme = "dark"
accent = "orange"
stills = [10, 120]               # frame numbers, each < the end frame

[world]
kind = "fixture"                 # scripted agent; "agent" = a real qmtcode (not reproducible)
agent_title = "qmtcode"
cwd = "/workspace/demo"
model = "anthropic:claude-sonnet-5-5"
models = [{ id = "anthropic:claude-sonnet-5-5", label = "Claude Sonnet 5.5", provider = "anthropic" }]
sessions = [{ id = "s-1", title = "Refactor the parser", cwd = "/workspace/demo", updated = "2026-11-20T10:00:00Z", phase = "idle" }]
session = { id = "film", title = "Refactor the parser" }   # open in the main pane
# page = "mesh"                  # open on a page instead (session stays open behind it)

[[step]]
at = 0.3                         # or `after = 0.5` (after the previous step ends)
click = "composer-input"         # element id, 'label:Save' (driver selector), or { at = [x, y] } in logical px
caption = "Shown until the next caption"
```

Step actions (one per step): `wait`, `type` (+`cps`), `press`, `click` (+`zoom = false`),
`hover`, `scroll`, `mark`, `quick_open`, `quick_close`, `stream` (+`wps`), `tool_call`,
`state`, `end_turn`, `notify`, `end` (required, last).

## House style

Every clip but the `readme-ask` family looks alike: `clip.json` has `frame` 0.9, `zoom` 1.0 and
`caption_position` `top`; the camera stays wide (a picker and the composer are further apart than
a 1.55x view holds); at most four captions; the chat starts settled (a scripted opener with
`runId = "r0"`, later notifies of turn 1 use `r1`); few transitions; the default model is Claude
Sonnet 5.5 (`claude-sonnet-5-5`), never 4.5, with `context = 1000000` (the picker shows `1M`; Haiku 5.5 too). Local models (llama.cpp) leave `context` out and show `UNK`. Keep the title and end cards. Mesh sharing lists
only local providers. A clip about the quick panel floats over another app: give it a
`backdrop.html` (see `demos/clips/quick-chat/`), never the QueryMT window.

## Directing: cursor, zoom, captions

- **What moves the cursor:** `hover`, `click`, `type` and `scroll` steps with a resolvable target.
  Put a `hover` about 0.8 s before a `click` so the cursor glides there before pressing.
- **What zooms:** `click` (unless `zoom = false`), `type` into a known field, and `mark`.
  Hover, stream and wait steps never zoom.
- **How zoom groups:** a trigger within 1.2 s of the last one and within 30% of the frame of
  it extends the same push. Otherwise the view returns and pushes again. A push starts 0.6 s
  before its first trigger, and the return starts 1.2 s after the last trigger and takes 0.6 s.
  - *Zoom in → act → zoom out* means keeping the triggers in a chain at most 1.2 s apart. A
    `mark` on the next target is a way to bridge a gap, such as a dialog appearing.
  - Plan the big result (the page filling in) for *after* the return ends, so it's seen wide.
- **Navigation clicks** (sidebar, tabs) should stay wide: `zoom = false`.
- **Directing the camera yourself:** `mark` steps named `cam@<zoom>[/<seconds>]` are shots (frame the
  target at that zoom; `cam@1` is wide). With them the zoom rules above are off. **Use few:** find one
  framing that holds every beat, move in once and out once (about 1 s each), and never move while the
  app changes its layout. Every extra move makes the viewer find their place again. Read "Effects" in
  `demos/README.md` first; `demos/clips/readme-ask/scene.toml` is the model.
- **Halo and spotlight:** a `mark` named `call:<label>` puts a halo on the target; `spot:<label>` dims
  everything else. Neither zooms. `call@0.3:` sets how long it stays (seconds). Clear a halo before a
  click that reflows the page.
- **Sessions other clients start:** give a listed session `appears`, `done` and `archived` (seconds)
  and `node = { id, label }` for a mesh peer's; the scripted agent then lists them as a real one does
  and the sidebar fills and empties through the app's own refresh, in batches about 1.2 s apart. The
  list keeps its place when rows arrive above it, so scroll it after each batch (`demos/clips/swarm`).
- **The agent acts on other apps** (it opens a browser window): the windows are a `backdrop.html`, and
  `"desktop": true` in `clip.json` keeps the app window in front of that desktop. The clip opens framed
  on the app, `cam@1` shows the desktop, and a `mark` named `show:<id>` brings in the backdrop's
  `data-show="<id>"` elements. Put each `show:` where the app shows the work that causes it, never
  before. Read "A desktop around the window" in `demos/README.md`; `demos/clips/adhoc-agents` is the model.
- **Key caps** appear by themselves on `press` steps (`"keycaps": false` in `clip.json` turns them off).
- **The cursor** hides while text is typed and when idle, by itself.
- **Opening on the Start page:** leave `session` out of `[world]`, click `start-prompt`, type, then
  click `start-launch`. `notify` steps for the new session use `sessionId = "q1"`.
- **Captions:** one short sentence per beat, set on the step that starts the beat. Each lasts
  until the next caption.
- **Opening shot:** open wide on a believable, settled state, not on the feature's page. For a
  finished chat in frame 0, use `notify` (a `user_message_chunk`), `state = "running"`, a
  `stream` with `wps = 5000` all at `at = 0.0`, then `end_turn` at `0.04` (see
  `demos/clips/mesh-enable/scene.toml`).
- **Length:** aim for 10–15 s of footage. The cards add 5 s.

## Checking

Run these from the repository root after a render:

```bash
skills/querymt-demo-video/scripts/zoom-plan.mjs <clip>      # the zoom pushes, from the timing file
skills/querymt-demo-video/scripts/contact-sheet.sh <clip> 3 6.5 9 12   # 2x2 grid of MP4 frames
```

Then view the contact sheet image. Times passed to `contact-sheet.sh` are **video** time:
footage time + 2.5 s for the title card. Check that:

- the opening is wide (scale 1) and shows the intended state;
- each zoom lands on the right control, and the result screen is wide;
- the cursor is on its target when the click ring fires;
- captions match what is on screen.

Look at the stills in `target/film/<clip>/still-*.png` to check the app frames alone.
`jq '.events' target/film/<clip>/<clip>.film.json` shows every input with its resolved
rectangle, which helps when a target was not found or the cursor lands in the wrong place.

## Pitfalls

- *"no element … found"* or *"target label:…: no element matches"*: the id isn't registered for
  `find`, or the selector names nothing. A plain `.id()` and `debug_selector` are invisible to
  it; a label must match the accessible name exactly. See [making-filmable.md](making-filmable.md).
- **Validation errors name the step and key.** Times must not go back, `end` must be last, and
  every still must be < the end frame.
- **A change to a harness or UI `cfg(test)` file seems ignored:** `cargo check` may be cached.
  `touch` the file and check again with `--tests`.
- **A dialog that depends on state:** an example is the mesh restart confirmation, which needs
  an open `session`. Set up the world so that the state exists.
- **Waiting for the agent:** the harness answers requests every frame. A step that expects a
  result needs enough time after the trigger (`restart_delay` and similar knobs).
- **HyperFrames lint:** 4 structural warnings (file size, nested cards) are expected and
  predate this skill. Lint errors stop the render.
- **Template edits** apply to every clip. After changing `app-clip.html`, re-render each clip
  with `--no-film` and look at them, and run `node --test demos/build.test.mjs`.
- **Speed:** filming takes about 130 ms per frame (unoptimized build), so 300 frames is about
  40 s, plus about 10 s to render.
