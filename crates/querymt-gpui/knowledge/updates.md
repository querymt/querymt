---
id: gpui-updates
title: Self-update and the bundled qmtcode
description: How QueryMT Desktop updates itself (build channel, schedule, signed release.json, install kinds, download, per-platform installers, restart) and which qmtcode a bare `qmtcode` process agent runs.
tags: usage data, telemetry, QMT_NO_TELEMETRY, otel.query.mt, update, self-update, updater, release, nightly, stable, channel, manifest, release.json, minisign, signature, verify, download, install, appimage, nsis, macos bundle, translocation, restart, skip version, bundled qmtcode, local agent
knowledge_paths: ["crates/querymt-gpui/src/update/**", "crates/querymt-gpui/src/store/updates.rs", "crates/querymt-gpui/src/ui/updates.rs", "crates/querymt-gpui/src/local_agent.rs", "crates/querymt-gpui/src/usage_data.rs", "crates/querymt-gpui/src/store/usage_data.rs", "crates/querymt-gpui/src/ui/usage_data.rs", "crates/querymt-gpui/src/telemetry.rs"]
knowledge_sources: ["crates/querymt-gpui/src/update/mod.rs", "crates/querymt-gpui/src/update/verify.rs", "crates/querymt-gpui/src/update/install_kind.rs", "crates/querymt-gpui/src/usage_data.rs", "crates/querymt-gpui/src/store/usage_data.rs", "crates/querymt-gpui/src/store/updates.rs#AgentsStore::check_updates", "crates/querymt-gpui/src/store/updates.rs#AgentsStore::install_update"]
---

# Self-update and the bundled qmtcode

Design: `openspec/changes/bundle-qmtcode-and-self-update/design.md` (bare `qmtcode`
resolution D4, build channel D6, signed manifest D7, update state machine D8, install kinds
D9, macOS/AppImage install D10, Windows install D11, UI D12). Everything below is native
only; the web build has no updater, only the preference types (`UpdatePrefs`, `Channel` in
`src/update/prefs.rs`) so saved preferences load the same everywhere.

## Layers

- **Policy** (`src/update/`): pure functions with unit tests, no GPUI. Which channel a
  build follows, whether a release is worth offering, whether a manifest is trusted, how
  the app was installed, when to check.
- **Store** (`src/store/updates.rs`): `impl AgentsStore` wiring the policy to the network,
  the file system and the UI; holds the `UpdateState` the UI shows.
- **UI** (`src/ui/updates.rs`): the Updates card in Settings > General and the sidebar's
  "Update available" item. Builds that cannot update themselves show one line, no controls.

## Channels and versions

- `build.rs` includes `src/update/channel.rs` by path and emits `QMT_UPDATE_CHANNEL` from
  `QMT_VERSION` (set by CI); `build_channel()` reads it back. `BuildChannel::Dev` (no
  release version: local, development or Nix builds) **makes no update request** and starts
  no scheduler, whatever was saved.
- `selected_channel(saved, build)`: the user's `Channel` choice, else the build's.
- `evaluate(running, release)` offers a release only when its semver is strictly greater.
  A nightly (`X.Y.Z-nightly.<ts>`) sorts above the stable it follows and below the next
  one, so switching from nightly to stable never downgrades.
- `is_suppressed`: an automatic check does not announce `UpdatePrefs::skipped_version`; a
  manual check shows everything.

## Checking

- `schedule.rs`: `Scheduler` holds no timers; it answers "is a check due?" for a time since
  start (`FIRST_CHECK_DELAY` 30 s, `CHECK_INTERVAL` 6 h, when `auto_check` is on). One
  check at a time; a manual check delays the next automatic one.
- `AgentsStore::check_updates(manual)` runs `check::run_check` on the background executor:
  fetch, verify, evaluate. `check::after_check` maps the result to an `UpdateState`: a
  failed **automatic** check changes nothing visible and is only logged; a failed
  **manual** one shows why. A check that ends after a channel switch or app-data reset is
  dropped (the store's update generation).
- `fetch.rs` (`Feed`, base `RELEASES_URL`, injectable for tests): stable reads
  `latest/download/release.json` (GitHub's `latest` skips pre-releases), nightly reads the
  rolling `download/nightly/release.json`; the signature is the same URL plus `.minisig`.
  Manifest and signature sizes are capped. Downloads run on a dedicated `std::thread`
  (15 min timeout) and report `Progress` over a channel.

## Usage data

One saved choice, `Prefs::telemetry` (`Option<bool>`), governs three things, opt-out
(`src/usage_data.rs` holds the pure rules, `src/store/usage_data.rs` the store side):

| What | On | Off or not asked yet |
|------|----|----------------------|
| Update checks and downloads | Through `query.mt` (`/updates/desktop/<channel>/release.json?v=&t=`, `/download/desktop/release/<tag>/<file>`), which counts event, channel, version, platform and country, then redirects to the GitHub release. | Straight to the GitHub release; `query.mt` is not asked. |
| Local agent processes | Started as they are. | Started with `QMT_NO_TELEMETRY=1`. |
| The app's own OpenTelemetry export | To `https://otel.query.mt` (the collector `qmtcode` uses), scrubbed. | Nowhere. |

- **Undecided is off.** A fresh install has `None` until the setup page (`Step::UsageData`, right
  after Welcome, native only) is passed; the switch there is preset on, and nothing is shared
  until Continue (or Skip, which keeps the preset). Skipping setup earlier, or an existing user
  upgrading (a saved state without the field), takes the default: on. Reset app data goes back
  to `None`. A first run whose readiness is already complete opens setup at this page instead
  of finishing silently. The Done step lists Usage data as "Shared" or "Not shared".
- **`QMT_NO_TELEMETRY` in the app's environment wins** over the saved value (`env_forbids`); the
  switch is then off and disabled.
- **Per request, not per start.** `request_feed()` decides tracked or not for every check and
  download, so a change applies at once. A tracked request falls back to GitHub when the site is
  unreachable or answers an error (`fetch_manifest`; for the installer a `HEAD` probe in
  `resolve_asset_url`, which the worker does not count), so the site is never a single point of
  failure. Trust never rests on the site: the manifest signature and the installer digest are
  checked as always.
- **Local agents keep what they were started with.** `set_telemetry` restarts them at once
  only during first-run setup (no session exists); later Settings shows "Local agents use the
  previous setting" with a Restart local agents button (`telemetry_restart_pending`).
- **The app's exporter** (`telemetry::init(usage_data)`) gets the choice in `main` before the
  store exists (`usage_data::persisted_effective`, over `store::persist::persisted_telemetry`). Turning it off later closes export at once (a dynamic per-layer
  filter and `enabled()`); turning it on later applies at the next start. A user-set
  `OTEL_EXPORTER_OTLP_ENDPOINT` replaces `otel.query.mt`, exports in full detail and ignores
  the switch (`telemetry::destination`), unless it is `otel.query.mt` itself (below).
- **Scrubbed per signal, by where it goes.** `telemetry::routes` resolves the collector of
  traces, logs and metrics with `querymt_telemetry_scrub::Routes::resolve` (shared with
  `querymt-utils`; a signal's own `OTEL_EXPORTER_OTLP_{TRACES,LOGS,METRICS}_ENDPOINT` before
  the general one, empty values unset, schemeless endpoints read as the exporter reads them)
  and marks each route `scrub` when it is `otel.query.mt`. `telemetry::build_providers(&routes)` passes every
  endpoint explicitly; for a scrubbed route it scrubs that signal's resource, wraps the span
  exporter in `ScrubbingSpanExporter` or adds `ScrubbingLogProcessor`, and the metrics route
  sets `querymt_telemetry_scrub::set_active` (allowlist, deny by default: no paths, host name,
  error text or log messages; shared crate `crates/telemetry-scrub`, policy in
  `docs/docs/telemetry.md`). Each signal routed to `otel.query.mt` is under the usage data
  switch (`HOSTED` bits, `gate_open(signal)`, set before the subscriber is installed); a signal
  routed to the user's own collector is not, and gets full detail and no scrubbing.
- **The UI copy still says "not anonymised".** The update counter keeps only coarse fields; the
  Settings and setup text (`ui/usage_data.rs`; one short line in the row, the details behind an
  (i) in Settings and always shown on the setup page) still warns that diagnostics can include
  file paths, commands and error messages. That predates the scrubbing above; reword it, and
  decide whether it may call the setting anonymous, when that copy is next changed.
- The worker side is in the website repository (`worker.js`, `src/data/landing.ts`:
  `parseDesktopAppFeed`, `parseDesktopAppDownloadPath`); the signature request is redirected but
  not counted.

## Trust

`verify.rs` accepts a `release.json` only when its minisign signature verifies over the
exact downloaded bytes with the key built into the app (`packaging/update-key.pub`,
`EMBEDDED_PUBLIC_KEY`), the signature's trusted comment (`version:<v> channel:<c>`) names
the version and channel the manifest claims, and that channel is the selected one. Only a
`Verified` value is passed on. An installer is accepted only when its size and SHA-256
equal the verified manifest's entry for `platform_key()` (`darwin-aarch64`,
`linux-x86_64`, ...). CI writes and signs the manifest
(`scripts/release/write-release-json.sh` and `scripts/release/sign-release-json.sh`, under the
repository root's `scripts/`; secret `QMT_UPDATE_SIGNING_KEY`; `.github/workflows/nightly.yml`, `release.yml`).

The same workflows also publish a GitHub build provenance attestation (`actions/attest`, keyless
Sigstore) over every release file. The app does **not** read it: trust in the app is the
minisign signature and the installer digest above. The attestation is for users and packagers
(`gh attestation verify <file> --repo querymt/querymt`).

## Installing

- `install_kind.rs`: `detect_install_kind(&InstallProbe)` is a pure function of facts read
  once from the system, so every platform's rule is tested on any host.
  `InstallKind::{MacApp, Nsis, AppImage, NotifyOnly(reason)}`; `NotifyReason::Translocated`
  (macOS App Translocation: move the app to Applications), `ReadOnly` (parent directory not
  writable), `Unmanaged` (deb, Nix, a bare binary, a Windows build not installed by the
  setup). Notify-only installs show the version and a release-page link only.
- **No download without consent**: nothing is downloaded before `install_update`. Any
  failure ends in `UpdateState::Failed` with the installed version untouched.
- Local process agents are stopped first (`AgentsStore::stop_local_agents` waits for each
  child, off the UI thread, `STOP_TIMEOUT` 20 s, through `wait_exits` on one shared
  deadline): a running `qmtcode` holds its executable open. It also waits on processes an
  earlier stop left in `AgentsStore::exiting` (for example a Mesh page switch still waiting
  for its old process), and an agent whose mesh switch was mid-restart counts as having been
  up, so it is started again with the others. An agent still running after the timeout stops
  the install. While the state is `Installing` (`AgentsStore::installing`) no local process
  agent is started (`connect` refuses) and the Mesh page's switch does not restart anything.
  The stopped agents are
  reconnected when the install fails and when it ends in `ReadyToRestart` (the user keeps
  working until they restart); `restart_to_update` stops them again before relaunching.
  `reconnect_stopped` also marks each of them in `Updates::reload`: the sessions open on it
  lost their live updates with the stop, so the first `initialize` after the reconnect
  reloads them (`take_install_reload`, consumed once; a disconnect does not clear it, and
  `reset_app_data` does, `forget_install_marks`).
- `install/macos.rs`: the `self_update` crate swaps the `.app` bundle (stash, rename,
  roll back); our hooks check size/SHA-256 and refuse archives that write outside the
  bundle, then check the staged bundle is complete and signed. `install/appimage.rs`:
  the download lands next to `$APPIMAGE` and is renamed over it (atomic; the running image
  stays mounted). Both end in `ReadyToRestart`; `restart_to_update` starts the new version.
- `install/windows.rs`: the running exe and `qmtcode.exe` are locked, so the downloaded
  NSIS setup does the replacing (`/UPDATE`: waits for the app to exit, installs silently,
  starts the new app). The offer says the app will close (`OfferAction::Install {
  closes_app: true }`). The setup waits up to 30 s for both files; a `qmtcode.exe` of the
  install still running 5 s after the app exited is an orphan and is stopped (again every
  5 s; each PowerShell stop is capped at 10 s). If the files stay locked, the setup changes
  nothing, starts the installed app again and exits. If a file cannot be written (10 tries
  a second apart per file, `SetOverwrite try` so a silent setup never "ignores" a failed write), the
  setup also starts the installed app again and exits. Known limitation: the replacement
  is not transactional. `qmtcode.exe` is written first, so when only the app exe then
  fails, the new qmtcode is left beside the old app until the update is run again. Every step goes to `%TEMP%\QueryMT-Desktop-update.log`
  (`install::windows::LOG_FILE`).
- Before quitting for the setup the app saves `prefs.updates.pending_install` (the offered
  version). The next start (`review_pending_install`) clears it, and when the running
  version is still older (`install_unfinished`) shows `Failed` naming both versions and the
  log, held against automatic checks (`hold_failure`) until a manual check or a channel
  switch, instead of silently offering the same update again.
- `install/restart.rs`: frees the single-instance socket **before** starting the new
  process (else the new process hands its request to the old one and exits, leaving
  nothing running), then flushes the saved state (`persist::flush_saves`: the new process
  reads it as it starts, the usage data choice first), starts the new version and quits.
  The effects are injected so the order (`drop_listener`, `flush_state`, `spawn`, quit) is
  tested.

## Bundled qmtcode

Local agents must not outlive the app (`src/agent_lifetime.rs`): on Windows each joins a
kill-on-close job object (with whatever it starts), on Linux it gets `PR_SET_PDEATHSIG`,
on Unix it leads its own process group, and `on_app_quit` kills every live agent. On its
side `qmtcode --acp` ends when stdin reaches EOF (`run_bridge_task` watches
`incoming_closed`), with bounded teardown and telemetry flush.

Known limitation (Windows): an agent joins the job right after `spawn()`, not at creation.
A bundled `qmtcode` starts nothing before then (the app writes its stdin only afterwards),
but a configured wrapper command that launches a descendant and exits within that window
leaves the descendant outside the job, so it can outlive the app.

`src/local_agent.rs` (design D4): a bare `qmtcode` command line runs the copy shipped with
the app (next to the executable, or in `../lib/querymt-gpui/`) first, then the first one on
PATH; a program given with a path, or any other program, is started as written. Functions
take the executable path, PATH value and suffix as inputs, so tests never touch the
process environment.

## Testing

Policy is unit-tested per module. `src/update/test_stub.rs` is a local HTTP server for the
fetch, check and store tests (fixed responses, request counts, a response replaced
mid-download). The store tests in `src/store/updates.rs` cover the schedule, consent,
channel switches, skipped versions and stopping local agents; `src/ui/updates.rs` tests the
card and the sidebar item.

## Files

| File | Purpose |
|------|---------|
| `../src/update/mod.rs` | Channel selection, version comparison, skip rule, platform key. |
| `../src/update/prefs.rs` | `UpdatePrefs` and `Channel` (in every build). |
| `../src/update/channel.rs` | Build channel from `QMT_VERSION`; included by `build.rs`. |
| `../src/update/schedule.rs` | When automatic checks are due. |
| `../src/update/check.rs` | One check and the `UpdateState` it leads to. |
| `../src/update/fetch.rs` | Release feed URLs (GitHub and the tracked `query.mt` routes), manifest fetch with fallback, installer download. |
| `../src/update/verify.rs` | Manifest signature and installer checks. |
| `../src/update/install_kind.rs` | How the app was installed; self-replace or notify only. |
| `../src/update/install/mod.rs` | Installers per install kind. |
| `../src/update/install/restart.rs` | Free the instance socket, flush saved state, start the new version, quit. |
| `../src/store/updates.rs` | Update state, scheduler, check/install/restart on `AgentsStore`. |
| `../src/ui/updates.rs` | Settings Updates card and sidebar item. |
| `../src/usage_data.rs` | The Usage data choice: upgrade default, effective value, environment override. |
| `../src/store/usage_data.rs` | Usage data on `AgentsStore`: `set_telemetry`, restarting local agents started under the other value. |
| `../src/ui/usage_data.rs` | The Usage data switch block of the setup page and Settings > General. |
| `../src/telemetry.rs` | The app's own OpenTelemetry export, where it goes, and the scrubbing (`querymt-telemetry-scrub`) applied when it goes to `otel.query.mt`. |
| `../src/local_agent.rs` | Which `qmtcode` a process agent runs. |

Related: [agent-connection.md](agent-connection.md) for process agents and the store,
[quick-panel.md](quick-panel.md) for the single-instance socket,
[development.md](development.md) for releases and packaging.
