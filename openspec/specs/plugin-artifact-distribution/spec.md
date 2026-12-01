# Plugin Artifact Distribution Specification

## Purpose

Defines which OCI tags and annotations release and development builds publish for provider plugins, and how the host rejects or replaces native artifacts built for another ABI, so that a release's artifacts are never overwritten and a mismatch is a clear error.

## Requirements

### Requirement: Release builds publish version tags and the stable aliases
A build triggered by a release git tag `v<version>` SHALL publish each plugin under these tags, all pointing at that release's artifacts:
- native plugins: `<version>`, `<version>-<feature>`, `<version>-<os>-<arch>-<feature>`, `stable` and `stable-<feature>`;
- Wasm plugins: `<version>` and `stable`.

The publish SHALL fail when `<version>` differs from the plugin crate's version.

#### Scenario: Native release build tags
- **WHEN** the release tag `v0.6.0` builds llama-cpp with feature tag `metal` for darwin/arm64
- **THEN** the registry has `llama-cpp:0.6.0-metal`, `llama-cpp:stable-metal` and `llama-cpp:0.6.0-darwin-arm64-metal`, all from that build.

#### Scenario: Wasm release build tags
- **WHEN** the release tag `v0.6.0` builds the anthropic Wasm plugin
- **THEN** the registry has `anthropic:0.6.0` and `anthropic:stable` pointing at that artifact.

#### Scenario: Release tag does not match the crate version
- **WHEN** the release tag `v0.6.1` builds a plugin whose crate version is `0.6.0`
- **THEN** the publish fails before pushing any tag.

### Requirement: Development builds never move release tags
A plugin build from the `main` branch SHALL publish only:
- the immutable tags `<version>-dev.<sha7>`, `<version>-dev.<sha7>-<feature>` and `<version>-dev.<sha7>-<os>-<arch>-<feature>`, where `<sha7>` is the first seven characters of the commit hash;
- the moving aliases `latest` and `latest-<feature>`.

It SHALL NOT write any `<version>`, `<version>-<feature>`, `<version>-<os>-<arch>-<feature>`, `stable` or `stable-<feature>` tag.

#### Scenario: Main build after a release
- **WHEN** commit `abc1234…` on `main` rebuilds llama-cpp, crate version `0.6.0`, after `v0.6.0` was released
- **THEN** the registry gains `llama-cpp:0.6.0-dev.abc1234-metal`, and `llama-cpp:latest-metal` points at this build
- **AND** `llama-cpp:0.6.0-metal` and `llama-cpp:stable-metal` still point at the release build.

#### Scenario: Main build before its version is released
- **WHEN** commit `abc1234…` on `main` builds llama-cpp, crate version `0.6.0`, and no `v0.6.0` release exists yet
- **THEN** the build writes `llama-cpp:0.6.0-dev.abc1234-metal` and `llama-cpp:latest-metal`
- **AND** it writes no `llama-cpp:0.6.0` or `llama-cpp:0.6.0-metal` tag.

#### Scenario: Wasm main build tags
- **WHEN** commit `abc1234…` on `main` rebuilds the anthropic Wasm plugin, crate version `0.6.0`
- **THEN** the registry gains `anthropic:0.6.0-dev.abc1234`, `anthropic:latest` points at this build, and `anthropic:0.6.0` and `anthropic:stable` are unchanged.

### Requirement: Published tags are signed
Every tag that a release or development build writes SHALL point at a cosign-signed manifest.

#### Scenario: Development tags are signed
- **WHEN** a `main` build publishes `llama-cpp:0.6.0-dev.abc1234-metal` and `llama-cpp:latest-metal`
- **THEN** the manifests those tags point at have a cosign signature from the publishing workflow.

### Requirement: Unversioned per-platform tags are retired
Builds SHALL no longer publish per-platform tags without a version (`<os>-<arch>-<feature>`). Release and development builds both wrote these, so they named neither channel.

#### Scenario: No unversioned per-platform tag
- **WHEN** a release build or a `main` build publishes llama-cpp with feature tag `metal` for darwin/arm64
- **THEN** it writes no `llama-cpp:darwin-arm64-metal` tag.

### Requirement: Native artifacts declare their ABI and source revision
Every published native plugin manifest SHALL carry the annotation `mt.query.plugin.api`, set to the native plugin ABI version of the library in that manifest, and the annotation `mt.query.plugin.revision`, set to the full source commit hash it was built from. The ABI value SHALL come from the source being built; the publish SHALL fail if it cannot be determined.

#### Scenario: Annotations match the built library
- **WHEN** a native plugin is published from a commit whose native plugin ABI version is 3
- **THEN** its manifest has `mt.query.plugin.api=3` and `mt.query.plugin.revision` equal to that commit hash.

### Requirement: Native artifacts for another ABI are rejected before download
The host SHALL check the `mt.query.plugin.api` annotation of a native plugin manifest against its own native plugin ABI version before downloading the library. A missing or different value SHALL fail that provider with an error naming the reference, the artifact's ABI (or its absence) and the host's ABI. The library SHALL NOT be downloaded or loaded. Wasm artifacts are not subject to this check.

#### Scenario: Artifact built for another ABI
- **WHEN** a host with native ABI 3 resolves a native manifest annotated `mt.query.plugin.api=2`
- **THEN** loading fails with an error naming the reference, "2" and "3"
- **AND** no library layer is downloaded.

#### Scenario: Native artifact without an ABI annotation
- **WHEN** a host resolves a native manifest that has no `mt.query.plugin.api` annotation
- **THEN** loading fails with an error saying the artifact declares no native plugin ABI, and no library layer is downloaded.

### Requirement: ABI mismatch errors name the release tag to pin
When the host rejects a native artifact for its ABI, the error SHALL also name the release tag for the host's own version as the reference to pin: `<repository>:<version>-<feature>`. `<version>` is the `X.Y.Z` part of the host's version, and `<feature>` is the artifact's `mt.query.plugin.feature` annotation. Without that annotation the tag SHALL be `<repository>:<version>`. The error SHALL also say that updating the host is the alternative.

#### Scenario: Release host on the stable alias after an ABI bump
- **WHEN** a host with version `0.6.0` and native ABI 3 loads `oci://ghcr.io/querymt/llama-cpp:stable-metal`, and that manifest is annotated `mt.query.plugin.api=4` and `mt.query.plugin.feature=metal`
- **THEN** loading fails, and the error names `ghcr.io/querymt/llama-cpp:0.6.0-metal` as the reference to pin.

### Requirement: Cached native artifacts for another ABI are replaced
A cached native artifact whose `mt.query.plugin.api` annotation is missing or differs from the host's native plugin ABI version SHALL NOT be loaded. The host SHALL pull the reference again as if nothing were cached. When that pull fails, loading SHALL fail with an error naming the reference, the cached artifact's ABI (or its absence) and the host's ABI.

#### Scenario: Cached artifact from an older host
- **WHEN** the plugin cache holds a native artifact annotated `mt.query.plugin.api=2` and a host with ABI 3 loads the same reference while the registry is unreachable
- **THEN** loading fails with the ABI mismatch error instead of loading the cached library.

#### Scenario: Stale cached artifact is replaced when the registry is reachable
- **WHEN** the plugin cache holds a native artifact annotated `mt.query.plugin.api=2`, the registry serves the same reference annotated `mt.query.plugin.api=3`, and a host with ABI 3 loads that reference
- **THEN** the host downloads and loads the registry's artifact
- **AND** the cached ABI 2 library is not loaded.

### Requirement: A failed plugin update keeps the cached plugin
When updating a plugin fails, the host SHALL leave the cached artifact for that reference unchanged and loadable, and SHALL report the failure for that plugin. Other plugins in the same update SHALL still be updated.

#### Scenario: Failed update keeps the cached plugin
- **WHEN** the plugin cache holds `llama-cpp:stable-metal` annotated `mt.query.plugin.api=3`, the registry now serves that tag annotated `mt.query.plugin.api=4`, and a host with ABI 3 updates its plugins
- **THEN** the update reports the ABI mismatch for that plugin
- **AND** a following load of `llama-cpp:stable-metal` loads the cached ABI 3 library.

#### Scenario: Update whose download fails keeps the cached plugin
- **WHEN** the plugin cache holds an artifact for a reference and the download of its newer artifact fails part-way during an update
- **THEN** the update reports the failure for that plugin
- **AND** a following load of that reference loads the previously cached artifact.
