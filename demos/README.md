# Demo videos

Finished 1920x1080 demo videos of QueryMT Desktop, made from scene files. A scene is filmed by the
real app, offscreen (the film harness, `crates/querymt-gpui/src/film/`). A shared
[HyperFrames](https://hyperframes.heygen.com) composition then adds a rounded window with the macOS buttons (drawn where the app leaves room for them), a cursor, zoom,
captions and title cards, driven by the timing file the harness writes next to the footage.

```mermaid
flowchart LR
    scene["demos/clips/&lt;clip&gt;/scene.toml"] -->|film test| film["target/film/&lt;clip&gt;/<br/>main.mp4, panel.webm?,<br/>&lt;clip&gt;.film.json, film.js"]
    film -->|build.mjs| project["target/demos/&lt;clip&gt;/<br/>HyperFrames project"]
    template["shared/app-clip.html"] --> project
    vars["clip.json"] -->|render --variables-file| mp4["target/demos/&lt;clip&gt;.mp4"]
    project -->|lint, render| mp4
```

## Prerequisites

- Node 22 or newer, with `npx`.
- `ffmpeg` and `ffprobe` with `libx264` and `libvpx-vp9` (the quick panel is filmed as a VP9 alpha track).
- `cargo-nextest` (`cargo install cargo-nextest --locked`).
- Chrome. HyperFrames uses the system one when it finds it. The first `npx` run downloads HyperFrames
  (and a headless Chrome if there is none), so start with `npx hyperframes@0.10.46 doctor`.
- Network access to jsDelivr: the composition loads GSAP 3 from there. If that ever causes failed
  renders, vendor GSAP into `demos/shared/`.

## Making a video

From the repository root:

```bash
demos/film.sh switch-model           # one clip
demos/film.sh --all                   # every clip under demos/clips/
demos/film.sh --no-film quick-chat    # re-render from the footage already in target/film/
```

`--no-film` is the fast path when only the composition (`shared/app-clip.html`) or a `clip.json`
changed: it skips the film test, about 25 to 45 seconds a clip.

Per clip, `film.sh`:

1. films `demos/clips/<clip>/scene.toml` with the `film::film_scene` test;
2. runs `node demos/build.mjs <clip>`, which writes the HyperFrames project to `target/demos/<clip>/`;
3. lints it (`hyperframes lint`; errors stop the clip);
4. renders it (`hyperframes render`, `--quality delivery --crf 12 --video-frame-format png`) to
   `target/demos/<clip>.mp4`.

That MP4 is the master: near-lossless (`MASTER_CRF`, default 12), for `web.sh` and `webp.sh` to start
from. It is not what a page serves; see "Serving on the web".

The scene's `name` must equal the clip's folder name.

## The clips

| Clip | Shows |
|---|---|
| `quick-chat` | the quick panel over another app (a browser on a pull request, `backdrop.html`): summon it, ask a question the agent answers with a command, a follow-up in the same conversation, Esc |
| `quick-status` | the quick panel as a status board over a notes app: Cmd+P lists the sessions, two running ones show their progress live, Cmd+1 and Cmd+2 open them |
| `switch-model` | mid-chat, the model picker (Cmd+M): from a cloud model to a local one, and the next turn runs on it |
| `mesh-model` | the mesh story's last step: pick a model that runs on another machine (odin-gpu) from the laptop's picker |
| `recipe-paste` | Cmd+M, paste a `qmt://recipe/...` link into the search field: the preview, then the recipe is chosen and downloaded |
| `recipe-pick` | Cmd+M, pick a local model from the picker's Recipes group |
| `mcp-attach` | attach a saved MCP server to the session from the composer, and its tools join the turn |
| `team` | the Coder Team profile: explorer, coder (in its own git worktree) and reviewer, each routed to a different model; the delegates run and the lead answers |
| `swarm` | one prompt, a swarm of agents: a lead session fans a triage out over the mesh with `qmacp` from its shell tool, 28 sessions on a second machine appear in the sidebar as they start (the camera goes in on the session list and the tool rows), finish in no particular order and are archived, and a writer turns their reports into one. The numbers are those of a real run; the sessions come and go through the scripted agent's `session/list` (`appears`, `done`, `archived`, `node`) |
| `adhoc-agents` | an agent that writes the agents it needs: for a request that is not about code (a venue for an offsite) the lead writes a profile (a small model, the Playwright MCP server, a `pre_tool_use` hook that allows three sites), the turn's diff shows it, and three sessions start on it with `qmacp prompt --new --profile`. The camera pulls back to the desktop (`"desktop": true`), where each session's browser window opens and loads (`backdrop.html`, `show:` marks), and returns for the lead's answer |
| `mesh-enable` | a chat, then Mesh from the sidebar (wide), a zoom in on "Start a mesh" and its restart confirmation, a zoom out while the agent restarts with `--mesh`, then this machine's mesh identity and its peers |
| `mesh-join` | an invite link on the clipboard: Join a mesh, the preview, the restart confirmation, the steps (turning mesh on, connecting), then the inviter's machine dialog |
| `mesh-invite` | Invite machine: create a single-use link, its QR code, Copy, and the pending invite |
| `mesh-share` | a machine opened in its dialog: Custom access, one local provider added (cloud providers cannot be shared), saved |
| `hero-dark`, `hero-light` | the landing page's hero: the `readme-ask` story at 16:9 with the camera still and a bare window (`chrome: false`, `frame: 1`), one cut per theme. The site plays it in place of its Start page screenshot, so its first frame is the screenshot. The page's hero stage is 16:9 as well, so the whole frame shows |
| `readme-ask` | the README clip: it opens on the Start page, a prompt is typed there and sent with the Start button, the session opens, four tool rows land (search, read, edit, `cargo test`), a short reply streams in, then the turn's diff opens beside the chat. The camera moves twice: in, and out again; one framing holds for everything between. A halo lights the two controls the cursor presses. No cards, no captions; made into an animated WebP with `demos/webp.sh` |

The mesh clips click through the app's real mesh code (`set_mesh_enabled`, the join flow, `createInvite`, `setPeerAccess`). Only the restarted `qmtcode` and the other machines are scripted
(`world.process` and `[world.mesh]` in its scene), so no process starts and the peers are the same on
every run; see "The bundled agent and the Mesh page" in `crates/querymt-gpui/knowledge/development.md`.

## Making an animated WebP

For the GitHub README, which cannot play a video from another host. Pages use `<video>` (see "Serving
on the web").

```bash
demos/film.sh readme-ask      # the project first
demos/webp.sh readme-ask      # target/demos/readme-ask.webp
demos/webp.sh --width 800 --fps 12 readme-ask   # smaller
demos/webp.sh --var cursor=false readme-ask     # with a composition variable changed
demos/webp.sh --from-master readme-ask          # frames from the master MP4: quicker, softer
```

`webp.sh` has HyperFrames render the footage (the title and end cards, or the frames held in their
place, are cut) as PNG frames at 15 fps, scales them to 960 px wide in RGB with a box filter, and
encodes **near-lossless** WebP. It does not go back through the master's H.264, which adds noise that
the WebP then has to store.

Why near-lossless and not lossy: lossy WebP (VP8) rings around small text, and each frame is blended
over the last, keeping pixels that are "close enough", which piles up as ghosts and blotches in the
dark UI. Near-lossless uses the lossless coder with slightly smoothed pixel values, so there is no VP8
and no ghosting. Measured on `readme-ask` at 960 px (lossy q75 was the old default):

| Encode | Size | PSNR |
| --- | --- | --- |
| lossy q75 (old) | 1.15 MB | 42.8 dB, visible ghosts and halos |
| lossy q90, exact | 1.5 MB | 46.6 dB, faint dirt around text |
| **near-lossless 40 (default)** | **1.7 to 1.9 MB** | **51 dB, clean** |
| near-lossless 60 | 2.1 MB | 58 dB |
| lossless | 2.7 MB | exact |

At 1280 px the default is 2.9 MB, which is too close to the GIF it replaced; stay at 960 for the
README.

Environment: `WEBP_MODE` (`near`, `lossless`, `lossy`, `mixed`), `WEBP_NEAR` (0 to 100; libwebp
acts on it in steps of 20, so 40 and 50 are the same), `WEBP_Q` (lossy and mixed, default 90),
`WEBP_KMAX` (default 30) and `WEBP_METHOD` (default 6).

`--var name=value` renders the clip with that composition variable changed on top of its `clip.json`;
the master is left as it is. Animated images pay for camera movement: WebP has no motion prediction,
so while the view moves most of every frame is stored again. `readme-ask` is about 1.7 MB with its
two moves (the GIF this replaced was 3.4 MB; H.264 at the same size and rate would be 0.35 MB).
`drift=false` skips a clip's `drift@` shots, if it has any. Aim for under 2 MB, and never near the\nGIF's 3 MB; if a clip is larger, lower `--width` or `--fps`, or `WEBP_NEAR`. For a README clip set `show_title_card` and `show_end_card` to `false` in
`clip.json` (nothing needs a title card there) and leave captions out of the scene, so the page text
explains the clip.

## Serving on the web

```bash
demos/web.sh readme-ask      # one clip
demos/web.sh --all           # every clip that has a master
```

encodes the master twice for streaming, into `target/demos/web/<clip>/`:

| File | What |
|---|---|
| `<clip>.av1.mp4` | AV1 (SVT-AV1, CRF 35, preset 4): about 20 to 45 % smaller than the H.264 at the same or better quality. Listed first; a browser that cannot decode it skips it |
| `<clip>.h264.mp4` | H.264 High, level 4.1 (CRF 23, `slow`): plays everywhere, the fallback |
| `<clip>.jpg` | the poster: the first frame, what the video opens on |
| `web.json` | size, duration, the RFC 6381 codec strings for `<source type>`, the master's hash |

Both are faststart MP4s (the index first, so playback starts before the download ends) with a keyframe
every 2 seconds, no audio. `H264_CRF`, `AV1_CRF` and `AV1_PRESET` change the settings. Measured on
`readme-ask` (20.9 s): H.264 1.4 MB at VMAF 96.5, AV1 1.1 MB at 97.2, against the master; UI text
looked the same in both. A plain MP4 suits clips this short; HLS or DASH would add nothing but files,
and WebM/VP9 reaches no browser that lacks both AV1 and H.264.

On a page:

```html
<video autoplay muted loop playsinline preload="metadata" width="1920" height="1080" poster="…jpg">
  <source src="…av1.mp4" type='video/mp4; codecs="av01.0.08M.08"'>
  <source src="…h264.mp4" type='video/mp4; codecs="avc1.640029"'>
</video>
```

The `codecs` part matters: without it a browser that plays MP4 but not AV1 picks the first source and
fails. A GitHub README cannot play a video from another host, so it gets the animated WebP instead.

## Publishing

The videos are served from Cloudflare R2 at `https://store.query.mt`, never from git.

```bash
demos/publish.sh readme-ask             # one clip
demos/publish.sh --all                  # every clip that has a master
demos/publish.sh --dry-run readme-ask   # show what would be uploaded
```

Per clip, `publish.sh`:

1. runs `web.sh` again if the encodes are missing or were made from another master;
2. uploads the AV1, the H.264, the poster and `target/demos/<clip>.webp` (if there is one; one older
   than the master stops the script) as `demos/<clip>/<clip>.<hash>.<ext>`, where `<hash>` is the start
   of the file's SHA-256. These are `Cache-Control: public, max-age=31536000, immutable`. A name that is
   already in the bucket is not uploaded again, and nothing is ever overwritten or deleted, so old
   links keep working;
3. replaces the clip's entry in `demos/manifest.json` (5 minutes' cache; a local copy is left in
   `target/demos/web/manifest.json`) and prints the `<video>` and Markdown snippets.

`manifest.json` lists, per clip: `title`, `width`, `height`, `duration`, `footage` (`start` and `end` in
seconds: the film between the 2.5 s cards, which pages play alone), `captions` (`text`, `from`, `to`, on the
master's timeline, from the scene's `caption` steps), `poster` (the first frame of the footage), `sources` (`src`,
`type`, `bytes`, AV1 first), `webp` (`src`, `bytes`, or `null`), the `commit` it was made from (`-dirty` when `demos/` or
`crates/querymt-gpui` had changes) and when it was `published`. The website reads it at build time.
Two publishes at once can lose one's manifest entries; run it again.

The bucket only grows: old hashes stay. The free tier holds 10 GB, several hundred clips at about
4 MB each (AV1, H.264, poster and WebP).

### One-time setup

The script holds no secrets; the credentials live in your rclone config, outside the repository.

1. Cloudflare dashboard (the account with the `query.mt` zone), R2: create the bucket `querymt`
   (Standard storage).
2. The bucket's Settings, Custom Domains: connect `store.query.mt`. Cloudflare adds the DNS record and
   certificate, and serves it through its cache. Leave the `r2.dev` URL off: it is rate limited and
   not cached.
3. R2, Manage API tokens: create a token with Object Read & Write on `querymt` only. Note the access
   key ID, the secret and the account's S3 endpoint.
4. Add the remote to `~/.config/rclone/rclone.conf`:

   ```ini
   [querymt]
   type = s3
   provider = Cloudflare
   access_key_id = <access key ID>
   secret_access_key = <secret>
   endpoint = https://<account ID>.r2.cloudflarestorage.com
   acl = private
   no_check_bucket = true
   ```

   `QMT_STORE_REMOTE` (default `querymt:querymt`, remote and bucket) and `QMT_STORE_URL` (default
   `https://store.query.mt`) point the script elsewhere.
5. Optional: Caching, Tiered Cache, Smart Tiered Caching (free) sends fewer cache misses to R2.

Check a published file:

```bash
url=https://store.query.mt/demos/<clip>/<file>
curl -sI "$url" | grep -iE 'content-type|cache-control|cf-cache-status'   # run twice: HIT
curl -s -o /dev/null -w '%{http_code}\n' -r 0-1023 "$url"                  # 206: seeking works
```

## Where things go

| Path | What |
|---|---|
| `demos/clips/<clip>/scene.toml` | the scene (format: "Filming demo clips" in `crates/querymt-gpui/knowledge/development.md`) |
| `demos/clips/<clip>/clip.json` | the clip's composition variables |
| `demos/shared/app-clip.html` | the composition template |
| `demos/shared/hyperframes.json` | project settings, copied into every generated project |
| `target/film/<clip>/` | footage and timing file from the film harness (`QMT_FILM_OUT` changes the base) |
| `target/demos/<clip>/` | the generated HyperFrames project |
| `target/demos/<clip>.mp4` | the master, from `demos/film.sh` |
| `target/demos/<clip>.webp` | the animated WebP, from `demos/webp.sh` |
| `target/demos/web/<clip>/` | the streaming encodes and poster, from `demos/web.sh` |
| `target/demos/web/manifest.json` | the last manifest `demos/publish.sh` uploaded |
| `https://store.query.mt/demos/` | the published files and `manifest.json` |

Everything generated is under `target/` or in the store; nothing is committed except the sources in `demos/`.

## Adding a clip

1. Copy a clip folder: `cp -r demos/clips/quick-chat demos/clips/my-clip`.
2. Edit `my-clip/scene.toml`. Set `name = "my-clip"`.
3. Edit `my-clip/clip.json` (see the variables below).
4. Run `demos/film.sh my-clip` and open `target/demos/my-clip.mp4`.

For a click that gets a cursor, a click ring and a zoom, give the step a target (`click = "composer-input"`).
Typing, hovering and scrolling get a cursor move; only clicks, typing with a known field and `mark` steps zoom.
A click that only navigates can say `zoom = false` to keep the view wide.

A clip about something that floats over other apps (the quick panel) puts a `backdrop.html` next to its scene: `build.mjs` inlines it as the desktop, and the main window's footage is hidden, so only the panel track is shown over it. See `demos/clips/quick-chat/backdrop.html`; the backdrop is neutral presentation, not QueryMT's UI.

A clip in which the agent acts on other apps (it opens browser windows) keeps the app window too: `"desktop": true` in `clip.json`. See "A desktop around the window" below and `demos/clips/adhoc-agents/`.

### House style

Clips that follow `readme-ask`: `frame` 0.9 on the `dark` background, `zoom` 1.0 with a wide camera (the picker and the composer are further apart than a 1.55x view holds), `caption_position` `top`, at most four captions, a settled chat to start from (`runId = "r0"` for the scripted opener), and as few transitions as will do. Keep the title and end cards. Mesh sharing lists only local providers.
Typing in the quick panel has no known position yet, so it moves no cursor.

## Composition variables

Set in `clip.json`; any left out use the default.

| Variable | Type | Default | Meaning |
|---|---|---|---|
| `title` | string | empty | title card (and end card) heading |
| `subtitle` | string | empty | title card (and end card) second line |
| `show_title_card` | boolean | `true` | show the title card; if false, the first frame is held instead |
| `show_end_card` | boolean | `true` | show the end card; if false, the last frame is held instead |
| `cursor` | boolean | `true` | draw the cursor and click rings |
| `zoom` | number, 1.0 to 2.0 | `1.35` | zoom strength on clicks and marks; 1.0 turns zoom off |
| `background` | `dark`, `light` or `accent` | `dark` | stage background |
| `accent` | color | `#f97316` | click ring, card rule, callout outline and label, and the `accent` background |
| `motion` | `spring` or `classic` | `spring` | `spring`: the camera trails its target on a critically damped spring, the cursor follows arcs that slow into the target, and the `cam@` shots are played. `classic`: the older eased tweens |
| `frame` | number | `0.8` | the window's size as a fraction of the stage (0.5 to 1) |
| `drift` | boolean | `true` | play the `drift@` camera shots; `false` holds the view instead (for an animated image) |
| `keycaps` | boolean | `true` | show the keys of a `press` step as key caps (`cmd-enter` is ⌘ ↵) in a tray at the bottom of the frame |
| `annotations` | boolean | `true` | draw `spot` and `call` marks (below) |
| `caption_position` | `bottom` or `top` | `bottom` | where captions sit; the house style is `top`, so a caption never covers the composer or the picker |
| `chrome` | boolean | `true` | the window's rounded corners, shadow and macOS buttons; `false` draws a bare window (the hero clips, with `frame` 1) |
| `desktop` | boolean | `false` | with a `backdrop.html`: keep the app window, as one window of that desktop (below). Needs `motion` `spring` |
| `window_x`, `window_y` | number, 0 to 1 | `0.5` | with `desktop`: where the centre of the window sits across and down the stage |

The title and end cards are 2.5 seconds each (`TITLE_S` and `END_S` in `build.mjs`), so the video is
the footage plus 5 seconds.

## Effects

All of these are drawn by the composition from the timing file, so they need no change to the app or the
harness. A `mark` step's name says what it is: `mark = { name = "<name>", target = <id or { at = [x, y] }> }`.

### Directing the camera

Without camera marks the view follows the zoom rules (`zoomPlan`): it pushes in on clicks, typing and plain
marks, and returns. With them, the scene directs every shot, and `zoom` and the zoom rules are not used:

| Mark name | What it does |
|---|---|
| `cam@1.6` | frame the target at 1.6x, starting at the step's time and taking 1 s |
| `cam@1.6/2.5` | the same, taking 2.5 s |
| `cam@1` | back to the whole window |
| `drift@1.7/5` | a slow `cam` shot that the clip can do without: `drift: false` skips it. Use sparingly |
| `cam@1.6:the prompt` | text after a colon is a note for the author |

A shot eases from wherever the view was aimed when it began, so a shot may interrupt the one before, and
a spring rounds the corners. The view never leaves the window: once the window is larger than the frame,
no stage shows beside it.

Use few shots. Each camera move makes the viewer find their place again, and the app's own changes (a page
opening, rows collapsing, a panel sliding in) already ask that of them; an earlier cut of `readme-ask` with
six moves lost its viewers. What works, as in `readme-ask`:

- Find one framing that holds every beat, and stay in it: there, 1.55x on the top of the main column shows
  the Start page's prompt, the session's turn and the diff panel alike. The page then changes under a
  camera that is still, and it reads as the app changing.
- Two moves are enough for most clips: in almost at once (the whole window needs only an instant, and a
  wait before anything happens loses the viewer), and out at the end, where the clip began, so an animated
  image loops without a jump.
- Never move the camera while the app is changing its layout.
- Keep moves short: about 1 s in and under 1 s out. A slow pull back reads as the clip stalling.
- Let the cursor point. Send with the button rather than Enter, so the cause of a page change is seen.
- A frame that cuts through the sidebar looks like a mistake. The frame is `1920 / (s * zoom)` logical
  pixels wide, where `s` is the stage pixels per logical pixel (1.215 for a 1280x800 scene at `frame` 0.9).
  With the 254 px sidebar that means 1.55x or closer, or wide.

### The cursor

It glides in from nearby, moves on arcs that slow into the target, hides while text is typed (as on a
Mac) and fades out when it has nothing to do. When it comes back it comes in from close to its target.

### Halo, spotlight and key caps

- **Halo.** A `mark` named `call:` puts a soft outline on the element and a ring that widens out of it;
  text after the colon becomes a label. `call@0.3:` keeps it for 0.3 s (default 2.2 s). Clear it before a
  click that reflows the page, or it is left behind where the element was. It suits the control the
  cursor is about to press.
- **Spotlight.** A `mark` named `spot:` dims the window around the element (`spot@1.6:label`).
- **Key caps.** A `press` step shows its keys in a small glass tray; they dip as the key is pressed
  (`"keycaps": false` turns them off).

Neither a halo nor a spotlight zooms. The target must be an element the harness can find; a point target
gets a box of 120 by 44 logical pixels. Examples: `readme-ask` (camera shots and halos), `mesh-enable` (spotlight
and a labelled halo), `quick-chat` (key caps).

### A desktop around the window

With `"desktop": true` and a `backdrop.html`, the app window is one window of that desktop: the backdrop
sits behind it, inside the camera's view, and the window is placed by `window_x` and `window_y` at the size
`frame` gives it. The camera then works on the desktop:

- The clip opens framed on the app window, as any other clip (the window at 0.9 of the frame), with no
  camera mark. That zoom is `0.9 / frame` for a 1280x800 scene (1.5 at `frame` 0.6).
- `cam@1` shows the whole desktop; `cam@1.5` on the window's centre (`{ at = [640, 400] }`) returns to it.
  A zoomed view stays on the desktop, so put the window where its home framing fits: with `frame` 0.6,
  `window_x` 0.3333 centres it in the left two thirds, and the right third is free for other windows.
- A `mark` named `show:<id>` brings in every element of the backdrop that has `data-show="<id>"`; they are
  hidden until then. Use it for a window another app opens, a page that loads, a result that is found.
  Nested elements work (a page inside its window). The mark needs a target like any other; a point will do.

The rule that keeps it honest: a `show:` mark stands for something an agent in the scene does, so it goes
where the app shows that work (a running session, a tool row), never before it. The backdrop shows other
apps only, with no brand marks and nothing of QueryMT, and its sites and names are invented (`.example`).
Leave room for the caption: at `caption_position` `top` it covers stage y 54 to 115 across the middle.

Tried and left out: HyperFrames motion blur (`data-motion-blur="on"`). With 0.10.46 it breaks the spotlight's
dim and smears the labels (the filter tier blurs the moving world and everything inside it), so it is not
wired in.

## Looking around

```bash
npx hyperframes@0.10.46 preview target/demos/<clip>
```

shows the generated project in the HyperFrames studio. Edits made there are not written back to
`demos/`; change the template or the clip files and re-run `film.sh --no-film`.
`npx hyperframes@0.10.46 snapshot target/demos/<clip> --at 3,5.5` writes PNGs of single moments (with
the default variables: it has no `--variables-file`). `check target/demos/<clip>` runs the layout,
motion and contrast checks.

## Tests

```bash
node --test demos/build.test.mjs
```

covers `build.mjs` and the zoom rules (`zoomPlan`, cut out of the template).

## The pinned version

`film.sh` runs `npx hyperframes@$HYPERFRAMES`, with `HYPERFRAMES=0.10.46` at the top of the script. To
bump it: change that line, run `HYPERFRAMES=<new> demos/film.sh --all`, check the output, and update
the version in this README. Transitive npm dependencies are not locked; renders on one machine stay
consistent while npm's cache holds.

Pixel-identical output across machines is not a goal (no `--docker`).
