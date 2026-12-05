# Project skills

## QueryMT

[querymt](querymt/SKILL.md) supports read-only session-history inspection and
failed-delegation recovery. It brings the local `session-db` and
`delegation-recovery` workflows together under one entry point, with separate
references loaded only when needed. It does not require those local skills.

Use it for explicit history requests or targeted delegation-failure recovery,
not for browsing unrelated sessions or modifying the session database.

## QueryMT development

[querymt-dev](querymt-dev/SKILL.md) supports autonomous QueryMT backend development
and validation on Linux and macOS. UI work belongs to its separate repository/workflow:
report needed UI follow-up, do not execute it here.
Load the [qmacp](#qmacp) skill for client operation. This skill supplies only the
availability checks and acceptance focus, not another client manual.

## QueryMT demo videos

[querymt-demo-video](querymt-demo-video/SKILL.md) makes demo videos of QueryMT Desktop from
real GPUI frames: a scene file filmed by the headless film harness
(`crates/querymt-gpui/src/film/`), composed into a 1920x1080 MP4 with HyperFrames
(`demos/film.sh`). It covers directing (cursor, zoom, captions), making a feature filmable
with test-only hooks, and checking the result (`scripts/zoom-plan.mjs`,
`scripts/contact-sheet.sh`). App UI is never mocked in HTML.

## qmacp

[qmacp](qmacp/SKILL.md) operates a running QueryMT ACP WebSocket server
(`qmtcode --acp-ws`) through the `qmacp` JSON CLI built from `crates/qmacp`:
find/create sessions, prompt, follow, steer, queue, configure, cancel, and set up
agent callbacks. It requires the `qmacp` binary on `PATH`.

Read only task-relevant references. This is a local development workflow, not a
mandatory full-suite pipeline.
