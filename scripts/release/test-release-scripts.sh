#!/usr/bin/env bash
# Tests for the release helper scripts (nightly version, stable gate,
# release.json, workspace version).
#
#   scripts/release/test-release-scripts.sh
#
# The nightly-version table is shared in spirit with querymt-desktop's
# scripts/release/nightly-version.mjs tests: both must produce the same output
# for the same (version, tags, timestamp) input.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failures=0
pass() { echo "ok   - $1"; }
fail() { echo "FAIL - $1" >&2; failures=$((failures + 1)); }

expect_eq() { # name expected actual
  if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: expected '$2', got '$3'"; fi
}

# --- nightly-version.sh ------------------------------------------------------
TS=20261105111147

nv() { # workspace-version tags...
  local v="$1"; shift
  printf '%s\n' "$@" | "$here/nightly-version.sh" "$v" "$TS"
}

expect_eq "nightly: unreleased workspace version" \
  "0.6.0-nightly.$TS" "$(nv 0.6.0 v0.5.1 v0.5.2)"
expect_eq "nightly: workspace version already tagged -> next patch" \
  "0.6.1-nightly.$TS" "$(nv 0.6.0 v0.5.2 v0.6.0)"
expect_eq "nightly: ls-remote output with peeled tags" \
  "0.6.1-nightly.$TS" \
  "$(printf '%s\n' $'aaaa\trefs/tags/v0.6.0' $'bbbb\trefs/tags/v0.6.0^{}' | "$here/nightly-version.sh" 0.6.0 "$TS")"
expect_eq "nightly: no tags at all" \
  "0.6.0-nightly.$TS" "$(printf '' | "$here/nightly-version.sh" 0.6.0 "$TS")"
expect_eq "nightly: v0.6.0 is not matched by v0.6.00 or v10.6.0" \
  "0.6.0-nightly.$TS" "$(nv 0.6.0 v0.6.00 v10.6.0 v0.6.0-rc1)"
expect_eq "nightly: later tag does not matter, only the workspace version" \
  "0.6.0-nightly.$TS" "$(nv 0.6.0 v0.7.0)"
expect_eq "nightly: two-digit patch bump" \
  "0.6.10-nightly.$TS" "$(nv 0.6.9 v0.6.9)"

if "$here/nightly-version.sh" 0.6 "$TS" </dev/null 2>/dev/null; then
  fail "nightly: rejects non X.Y.Z workspace version"
else pass "nightly: rejects non X.Y.Z workspace version"; fi
if "$here/nightly-version.sh" 0.6.0 2026 </dev/null 2>/dev/null; then
  fail "nightly: rejects short timestamp"
else pass "nightly: rejects short timestamp"; fi

# Later nightly sorts higher: same base, larger timestamp (numeric identifier).
a="$(nv 0.6.0)"
b="$(printf '' | "$here/nightly-version.sh" 0.6.0 20261105111148)"
sorted="$(printf '%s\n%s\n' "$b" "$a" | sort -t. -k4,4n | head -1)"
expect_eq "nightly: later timestamp sorts higher" "$a" "$sorted"

# --- workspace-version.sh ----------------------------------------------------
cat > "$tmp/Cargo.toml" <<'EOF'
[package]
version = "9.9.9"

[workspace.package]
version = "0.6.0"
edition = "2024"

[workspace.dependencies]
version = "1.2.3"
EOF
expect_eq "workspace-version: reads [workspace.package]" \
  "0.6.0" "$("$here/workspace-version.sh" "$tmp/Cargo.toml")"
expect_eq "workspace-version: matches the repo manifest" \
  "$(awk -F'"' '/^\[workspace.package\]/{f=1} f&&/^version/{print $2; exit}' "$here/../../Cargo.toml")" \
  "$("$here/workspace-version.sh" "$here/../../Cargo.toml")"

# --- write-release-json.sh ---------------------------------------------------
sha=0123456789abcdef0123456789abcdef01234567
"$here/write-release-json.sh" "0.6.0-nightly.$TS" nightly "$sha" "$tmp/release.json"
expect_eq "release.json: fields" \
  "0.6.0-nightly.$TS nightly $sha" \
  "$(jq -r '[.version,.channel,.commit]|join(" ")' "$tmp/release.json")"
expect_eq "release.json: published_at is UTC ISO-8601" "true" \
  "$(jq -r '.published_at | test("^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$")' "$tmp/release.json")"
if "$here/write-release-json.sh" 0.6.0 stable abc "$tmp/x.json" 2>/dev/null; then
  fail "release.json: rejects short sha"
else pass "release.json: rejects short sha"; fi
if "$here/write-release-json.sh" 0.6.0 beta "$sha" "$tmp/x.json" 2>/dev/null; then
  fail "release.json: rejects unknown channel"
else pass "release.json: rejects unknown channel"; fi

# desktop_updates: the five self-updatable installers, with size and SHA-256.
dd="$tmp/desktop-assets"
mkdir -p "$dd"
desktop_files=(
  macos-aarch64.app.tar.gz macos-x86_64.app.tar.gz windows-x64-setup.exe
  linux-x86_64.AppImage linux-aarch64.AppImage
)
for f in "${desktop_files[@]}"; do printf 'installer %s\n' "$f" > "$dd/QueryMT-Desktop-nightly-$f"; done
# Files the manifest must not list.
echo dmg > "$dd/QueryMT-Desktop-nightly-macos-aarch64.dmg"
echo deb > "$dd/QueryMT-Desktop-nightly-linux-x86_64.deb"
"$here/write-release-json.sh" "0.6.0-nightly.$TS" nightly "$sha" "$tmp/release-desktop.json" \
  --desktop-dir "$dd" --version-name nightly
expect_eq "manifest lists every self-updatable platform: keys" \
  "darwin-aarch64 darwin-x86_64 linux-aarch64 linux-x86_64 windows-x86_64" \
  "$(jq -r '.desktop_updates | keys | join(" ")' "$tmp/release-desktop.json")"
expect_eq "manifest lists every self-updatable platform: files" \
  "QueryMT-Desktop-nightly-macos-aarch64.app.tar.gz QueryMT-Desktop-nightly-windows-x64-setup.exe QueryMT-Desktop-nightly-linux-x86_64.AppImage" \
  "$(jq -r '.desktop_updates | [."darwin-aarch64".file, ."windows-x86_64".file, ."linux-x86_64".file] | join(" ")' "$tmp/release-desktop.json")"
win="$dd/QueryMT-Desktop-nightly-windows-x64-setup.exe"
expect_eq "manifest lists every self-updatable platform: size and sha256" \
  "$(wc -c < "$win" | tr -d ' ') $(if command -v sha256sum >/dev/null; then sha256sum "$win"; else shasum -a 256 "$win"; fi | cut -d' ' -f1)" \
  "$(jq -r '.desktop_updates."windows-x86_64" | "\(.size) \(.sha256)"' "$tmp/release-desktop.json")"
expect_eq "manifest keeps the existing fields" \
  "$(jq -S 'del(.published_at)' "$tmp/release.json")" \
  "$(jq -S 'del(.published_at, .desktop_updates)' "$tmp/release-desktop.json")"
expect_eq "manifest keeps the existing fields: none added without the flags" "false" \
  "$(jq 'has("desktop_updates")' "$tmp/release.json")"
rm "$dd/QueryMT-Desktop-nightly-linux-aarch64.AppImage"
if "$here/write-release-json.sh" "0.6.0-nightly.$TS" nightly "$sha" "$tmp/x.json" \
  --desktop-dir "$dd" --version-name nightly 2>"$tmp/missing.err"; then
  fail "missing desktop asset fails (expected failure)"
elif grep -q "linux-aarch64" "$tmp/missing.err"; then pass "missing desktop asset fails"
else fail "missing desktop asset fails: error does not name the platform: $(cat "$tmp/missing.err")"; fi
if "$here/write-release-json.sh" "0.6.0-nightly.$TS" nightly "$sha" "$tmp/x.json" --desktop-dir "$dd" 2>/dev/null; then
  fail "desktop flags go together"
else pass "desktop flags go together"; fi

# --- sign-release-json.sh ----------------------------------------------------
# A throwaway key pair; the script verifies with it instead of the app's key.
if ! command -v minisign >/dev/null 2>&1; then
  fail "signature tests need minisign (brew install minisign, or apt-get install minisign)"
else
  keys="$tmp/keys"; mkdir -p "$keys"
  minisign -G -W -f -p "$keys/test.pub" -s "$keys/test.key" >/dev/null
  minisign -G -W -f -p "$keys/other.pub" -s "$keys/other.key" >/dev/null
  cp "$tmp/release-desktop.json" "$tmp/signed.json"
  QMT_UPDATE_SIGNING_KEY="$(cat "$keys/test.key")" QMT_UPDATE_PUBLIC_KEY="$keys/test.pub" \
    "$here/sign-release-json.sh" "$tmp/signed.json" 0.6.0-nightly.$TS nightly >/dev/null
  if out="$(minisign -V -p "$keys/test.pub" -m "$tmp/signed.json" -x "$tmp/signed.json.minisig" 2>&1)" \
    && printf '%s\n' "$out" | grep -qF "Trusted comment: version:0.6.0-nightly.$TS channel:nightly"; then
    pass "signature covers the manifest"
  else fail "signature covers the manifest: $out"; fi
  echo '{"version":"9.9.9"}' > "$tmp/tampered.json"
  cp "$tmp/signed.json.minisig" "$tmp/tampered.json.minisig"
  if minisign -V -p "$keys/test.pub" -m "$tmp/tampered.json" -x "$tmp/tampered.json.minisig" >/dev/null 2>&1; then
    fail "signature covers the manifest: a changed manifest still verifies"
  else pass "signature covers the manifest: a changed manifest does not verify"; fi
  # No key: no signature file, and a failing exit.
  rm -f "$tmp/unsigned.json.minisig"; cp "$tmp/release-desktop.json" "$tmp/unsigned.json"
  if env -u QMT_UPDATE_SIGNING_KEY QMT_UPDATE_PUBLIC_KEY="$keys/test.pub" \
    "$here/sign-release-json.sh" "$tmp/unsigned.json" 0.6.0 stable 2>"$tmp/nokey.err"; then
    fail "missing signing key fails (expected failure)"
  elif [ ! -e "$tmp/unsigned.json.minisig" ] && grep -q QMT_UPDATE_SIGNING_KEY "$tmp/nokey.err"; then
    pass "missing signing key fails"
  else fail "missing signing key fails: $(cat "$tmp/nokey.err")"; fi
  # A secret that is not the pair of the embedded key must fail, not publish.
  if QMT_UPDATE_SIGNING_KEY="$(cat "$keys/other.key")" QMT_UPDATE_PUBLIC_KEY="$keys/test.pub" \
    "$here/sign-release-json.sh" "$tmp/unsigned.json" 0.6.0 stable >/dev/null 2>&1; then
    fail "signing with a key that is not the embedded key's pair fails (expected failure)"
  elif [ ! -e "$tmp/unsigned.json.minisig" ]; then pass "signing with a key that is not the embedded key's pair fails"
  else fail "signing with a key that is not the embedded key's pair leaves a signature"; fi
fi

# --- stable-gate.sh ----------------------------------------------------------
# History:  old --- nightly --- head
repo="$tmp/repo"
git init -q "$repo"
git -C "$repo" config user.email t@example.com
git -C "$repo" config user.name t
git -C "$repo" config commit.gpgsign false
commit() { git -C "$repo" commit -q --allow-empty -m "$1"; git -C "$repo" rev-parse HEAD; }
old="$(commit old)"
nightly="$(commit nightly)"
head="$(commit head)"
nightly_json="$tmp/nightly.json"
"$here/write-release-json.sh" "0.6.0-nightly.$TS" nightly "$nightly" "$nightly_json"

gate() { (cd "$repo" && "$here/stable-gate.sh" "$@" >/dev/null 2>&1); }

if gate v0.6.0 0.6.0 "$old" "$nightly_json"; then
  fail "gate: v0.6.0 on an old commit fails"; else pass "gate: v0.6.0 on an old commit fails"; fi
if gate v0.6.0 0.6.0 "$head" "$nightly_json"; then
  pass "gate: v0.6.0 on a descendant passes"; else fail "gate: v0.6.0 on a descendant passes"; fi
if gate v0.6.0 0.6.0 "$nightly" "$nightly_json"; then
  pass "gate: v0.6.0 on the nightly commit passes"; else fail "gate: v0.6.0 on the nightly commit passes"; fi
if gate v0.5.3 0.5.3 "$old" "$nightly_json"; then
  pass "gate: v0.5.3 (below nightly) passes"; else fail "gate: v0.5.3 (below nightly) passes"; fi
if gate v0.6.0 0.6.1 "$head" "$nightly_json"; then
  fail "gate: tag/workspace mismatch fails"; else pass "gate: tag/workspace mismatch fails"; fi
if gate v0.7.0 0.7.0 "$old" "$nightly_json"; then
  fail "gate: v0.7.0 on an old commit fails"; else pass "gate: v0.7.0 on an old commit fails"; fi
if gate v0.6.0 0.6.0 "$old" none; then
  pass "gate: no published nightly passes"; else fail "gate: no published nightly passes"; fi
if gate v0.6.0 0.6.0 "$old" "$tmp/missing.json"; then
  fail "gate: missing release.json path fails"; else pass "gate: missing release.json path fails"; fi

# --- plugin-tags.sh -----------------------------------------------------------
SHA=abc1234def5678abc1234def5678abc1234def56
pt() { "$here/plugin-tags.sh" "$@"; }
has_tag() { # list tag
  printf '%s\n' "$1" | grep -qxF -- "$2"
}

# plugin-artifact-distribution / Native release build tags
rel_index="$(pt release 0.6.0 "$SHA" native metal)"
rel_platform="$(pt release 0.6.0 "$SHA" native metal darwin arm64)"
rel_all="$(printf '%s\n%s\n' "$rel_index" "$rel_platform")"
if has_tag "$rel_all" 0.6.0-metal && has_tag "$rel_all" stable-metal \
  && has_tag "$rel_all" 0.6.0-darwin-arm64-metal; then
  pass "native_release_build_tags"
else fail "native_release_build_tags: $rel_all"; fi
expect_eq "native_release_build_tags: default feature adds the plain tags" \
  "0.6.0-default stable-default 0.6.0 stable" \
  "$(pt release 0.6.0 "$SHA" native default | paste -sd' ' -)"

# plugin-artifact-distribution / Wasm release build tags
expect_eq "wasm_release_build_tags" "0.6.0 stable" \
  "$(pt release 0.6.0 "$SHA" wasm | paste -sd' ' -)"

# plugin-artifact-distribution / Release tag does not match the crate version
if "$here/plugin-tags.sh" --check-release-ref v0.6.1 0.6.0 2>"$tmp/ref.err"; then
  fail "release_tag_does_not_match_the_crate_version (expected failure)"
elif grep -q "v0.6.1" "$tmp/ref.err" && grep -q "0.6.0" "$tmp/ref.err"; then
  pass "release_tag_does_not_match_the_crate_version"
else fail "release_tag_does_not_match_the_crate_version: $(cat "$tmp/ref.err")"; fi
if "$here/plugin-tags.sh" --check-release-ref v0.6.0 0.6.0 2>/dev/null; then
  pass "release tag equal to the crate version passes"
else fail "release tag equal to the crate version passes"; fi
if "$here/plugin-tags.sh" --check-release-ref 0.6.0 0.6.0 2>/dev/null; then
  fail "ref without the v prefix fails (expected failure)"
else pass "ref without the v prefix fails"; fi

# plugin-artifact-distribution / Main build after a release (and before it):
# the main channel never depends on whether a release exists.
main_index="$(pt main 0.6.0 "$SHA" native metal)"
main_platform="$(pt main 0.6.0 "$SHA" native metal darwin arm64)"
main_all="$(printf '%s\n%s\n' "$main_index" "$main_platform")"
if has_tag "$main_all" 0.6.0-dev.abc1234-metal && has_tag "$main_all" latest-metal \
  && has_tag "$main_all" 0.6.0-dev.abc1234-darwin-arm64-metal \
  && ! has_tag "$main_all" 0.6.0 && ! has_tag "$main_all" 0.6.0-metal \
  && ! has_tag "$main_all" 0.6.0-darwin-arm64-metal \
  && ! has_tag "$main_all" stable-metal && ! has_tag "$main_all" stable; then
  pass "main_build_after_a_release"
else fail "main_build_after_a_release: $main_all"; fi
main_default="$(pt main 0.6.0 "$SHA" native default)"
if has_tag "$main_default" latest && has_tag "$main_default" 0.6.0-dev.abc1234 \
  && ! has_tag "$main_default" 0.6.0 && ! has_tag "$main_default" stable; then
  pass "main_build_after_a_release: default feature keeps release tags out"
else fail "main_build_after_a_release: default feature: $main_default"; fi
# The script has no release-exists input, so the output is a function of
# (channel, version, sha, kind, feature) alone.
expect_eq "main_build_before_its_version_is_released" "$main_all" \
  "$(printf '%s\n%s\n' "$(pt main 0.6.0 "$SHA" native metal)" "$(pt main 0.6.0 "$SHA" native metal darwin arm64)")"
expect_eq "main_build_before_its_version_is_released: only the commit changes the tags" \
  "0.6.0-dev.1111111-metal latest-metal" \
  "$(pt main 0.6.0 1111111aaaa native metal | paste -sd' ' -)"

# plugin-artifact-distribution / Wasm main build tags
wasm_main="$(pt main 0.6.0 "$SHA" wasm)"
if [ "$(printf '%s\n' "$wasm_main" | paste -sd' ' -)" = "0.6.0-dev.abc1234 latest" ]; then
  pass "wasm_main_build_tags"
else fail "wasm_main_build_tags: $wasm_main"; fi

# plugin-artifact-distribution / No unversioned per-platform tag
bad=""
for channel in release main; do
  for feature in metal default cuda12.9-sm80; do
    for platform in "darwin arm64" "linux amd64" "windows amd64"; do
      # shellcheck disable=SC2086
      tags="$(pt "$channel" 0.6.0 "$SHA" native "$feature" $platform)"
      os_arch="${platform// /-}-$feature"
      if has_tag "$tags" "$os_arch"; then bad="$bad $channel/$feature/$platform"; fi
    done
    tags="$(pt "$channel" 0.6.0 "$SHA" native "$feature")"
    for platform in darwin-arm64 linux-amd64 windows-amd64; do
      if has_tag "$tags" "$platform-$feature"; then bad="$bad index:$channel/$feature/$platform"; fi
    done
  done
done
expect_eq "no_unversioned_per_platform_tag" "" "$bad"

# Argument validation: a build never guesses a tag.
if "$here/plugin-tags.sh" nightly 0.6.0 "$SHA" native metal 2>/dev/null; then
  fail "plugin-tags rejects an unknown channel"; else pass "plugin-tags rejects an unknown channel"; fi
if "$here/plugin-tags.sh" main 0.6 "$SHA" wasm 2>/dev/null; then
  fail "plugin-tags rejects a non X.Y.Z version"; else pass "plugin-tags rejects a non X.Y.Z version"; fi
if "$here/plugin-tags.sh" main 0.6.0 abc wasm 2>/dev/null; then
  fail "plugin-tags rejects a short sha"; else pass "plugin-tags rejects a short sha"; fi
if "$here/plugin-tags.sh" main 0.6.0 "$SHA" native 2>/dev/null; then
  fail "plugin-tags: a native plugin needs a feature"; else pass "plugin-tags: a native plugin needs a feature"; fi

# --- native-plugin-abi.sh -----------------------------------------------------
# plugin-artifact-distribution / Annotations match the built library
expect_eq "annotations_match_the_built_library: real plugin/mod.rs" \
  "$(sed -n -E 's/^pub const NATIVE_PLUGIN_ABI: u32 = ([0-9]+);.*/\1/p' "$here/../../crates/querymt/src/plugin/mod.rs")" \
  "$("$here/native-plugin-abi.sh")"
expect_eq "annotations_match_the_built_library: value is 3" "3" "$("$here/native-plugin-abi.sh")"
printf 'pub const OTHER: u32 = 9;\n' > "$tmp/mod_without_abi.rs"
if "$here/native-plugin-abi.sh" "$tmp/mod_without_abi.rs" 2>/dev/null; then
  fail "annotations_match_the_built_library: fails without the constant (expected failure)"
else pass "annotations_match_the_built_library: fails without the constant"; fi
printf 'pub const NATIVE_PLUGIN_ABI: u32 = 7;\n' > "$tmp/mod_abi7.rs"
expect_eq "annotations_match_the_built_library: reads another value" "7" \
  "$("$here/native-plugin-abi.sh" "$tmp/mod_abi7.rs")"

# --- workflows take their tags from the script ---------------------------------
# The three publishing files must call plugin-tags.sh and must not build a tag
# from the crate version themselves or push the unversioned per-platform tag.
repo_root="$here/../.."
wf_files=(
  ".github/actions/native-publish/action.yml"
  ".github/workflows/native-create-manifests.yml"
  ".github/workflows/publish-providers.yml"
)
wf_bad=""
for f in "${wf_files[@]}"; do
  grep -q 'plugin-tags.sh' "$repo_root/$f" || wf_bad="$wf_bad $f:no-plugin-tags.sh"
  # <version> tags built by hand: ${VERSION}- / ${version}- / env.VERSION in a tag position
  # The version name must end there, so ${VERSION_TAG} (taken from the script) is fine.
  if grep -nE '(IMAGE_BASE|base)\}?:\$\{?(\{ env\.VERSION|VERSION|version)([^A-Za-z0-9_]|$)' "$repo_root/$f" >/dev/null; then
    wf_bad="$wf_bad $f:version-tag"
  fi
  if grep -nE 'VERSIONED=|ALIAS=|ALIAS_TAG=|IMAGE_BASE\}?:[^ ]*(inputs\.os|PLUGIN_OS)' "$repo_root/$f" >/dev/null; then
    wf_bad="$wf_bad $f:hand-built-tag"
  fi
done
case "$(grep -c 'mt.query.plugin.api=${ABI}' "$repo_root/.github/actions/native-publish/action.yml")" in
  0) wf_bad="$wf_bad native-publish:no-abi-annotation" ;;
esac
expect_eq "workflows_take_tags_from_the_script" "" "$wf_bad"

# --- write-release-notes.sh ----------------------------------------------------
notes_dir="$tmp/notes-artifacts"
mkdir -p "$notes_dir"
for f in \
  qmt-1.2.3-x86_64-apple-darwin.tar.gz \
  qmtcode-1.2.3-aarch64-unknown-linux-musl.tar.gz \
  qmacp-1.2.3-x86_64-pc-windows-msvc.zip \
  qmcp-1.2.3-x86_64-unknown-freebsd.tar.gz \
  QueryMT-Desktop-1.2.3-macos-aarch64.app.tar.gz \
  QueryMT-Desktop-1.2.3-macos-aarch64.dmg \
  QueryMT-Desktop-1.2.3-linux-x86_64.AppImage \
  querymt-desktop-web-1.2.3.tar.gz \
  release.json release.json.minisig mystery.bin; do : > "$notes_dir/$f"; done
head -c 5000000 /dev/zero > "$notes_dir/QueryMT-Desktop-1.2.3-macos-aarch64.dmg"
head -c 2048 /dev/zero > "$notes_dir/qmcp-1.2.3-x86_64-unknown-freebsd.tar.gz"
"$here/write-release-notes.sh" querymt/querymt v1.2.3 1.2.3 "$notes_dir" "$tmp/notes.md"

# Heading of the platform section a file is listed under.
notes_section_of() { # file notes-file
  awk -v f="$1" '/^### /{h=$0} index($0,f){print h; exit}' "$2"
}
notes_url="https://github.com/querymt/querymt/releases/download/v1.2.3"
expect_eq "notes: qmt row (label, link, size)" \
  "- [qmt]($notes_url/qmt-1.2.3-x86_64-apple-darwin.tar.gz) - 0 B" \
  "$(grep -F 'qmt-1.2.3-x86_64-apple-darwin.tar.gz' "$tmp/notes.md")"
expect_eq "notes: qmtcode static label" \
  "- [qmtcode (static)]($notes_url/qmtcode-1.2.3-aarch64-unknown-linux-musl.tar.gz) - 0 B" \
  "$(grep -F 'qmtcode-1.2.3' "$tmp/notes.md")"
expect_eq "notes: desktop DMG row with MB size" \
  "- [QueryMT Desktop (DMG)]($notes_url/QueryMT-Desktop-1.2.3-macos-aarch64.dmg) - 4.8 MB" \
  "$(grep -F 'macos-aarch64.dmg' "$tmp/notes.md")"
expect_eq "notes: KB size" "2 KB" \
  "$(grep -F 'qmcp-1.2.3' "$tmp/notes.md" | sed 's/.* - //')"
# Grouped by platform.
expect_eq "notes: qmt under macOS Intel" "### macOS - Intel" \
  "$(notes_section_of qmt-1.2.3-x86_64-apple-darwin "$tmp/notes.md")"
expect_eq "notes: desktop dmg under macOS Apple Silicon" "### macOS - Apple Silicon" \
  "$(notes_section_of macos-aarch64.dmg "$tmp/notes.md")"
expect_eq "notes: desktop app bundle under macOS Apple Silicon" "### macOS - Apple Silicon" \
  "$(notes_section_of macos-aarch64.app.tar.gz "$tmp/notes.md")"
expect_eq "notes: qmtcode under Linux ARM64" "### Linux - ARM64" \
  "$(notes_section_of qmtcode-1.2.3 "$tmp/notes.md")"
expect_eq "notes: AppImage under Linux x86_64" "### Linux - x86_64" \
  "$(notes_section_of linux-x86_64.AppImage "$tmp/notes.md")"
expect_eq "notes: qmacp under Windows x64" "### Windows - x64" \
  "$(notes_section_of qmacp-1.2.3 "$tmp/notes.md")"
expect_eq "notes: qmcp under FreeBSD" "### FreeBSD - x86_64" \
  "$(notes_section_of qmcp-1.2.3 "$tmp/notes.md")"
for f in querymt-desktop-web-1.2.3.tar.gz release.json release.json.minisig mystery.bin; do
  expect_eq "notes: $f under web/other" "### Web build & other files" \
    "$(notes_section_of "$f" "$tmp/notes.md")"
done
# Desktop leads its platform section.
expect_eq "notes: desktop listed before tools" "- [QueryMT Desktop" \
  "$(awk '/^### /{s=($0 ~ /macOS - Apple Silicon/)} s && /^- /{print substr($0,1,18); exit}' "$tmp/notes.md")"
if grep -q '^|' "$tmp/notes.md"; then
  fail "notes: no tables, link list only"; else pass "notes: no tables, link list only"; fi
if grep -q 'gh attestation verify <file> --repo querymt/querymt' "$tmp/notes.md"; then
  pass "notes: verification note"; else fail "notes: verification note missing"; fi
if grep -q '^## Downloads' "$tmp/notes.md" && grep -q 'Pick your platform' "$tmp/notes.md"; then
  pass "notes: intro"; else fail "notes: intro missing"; fi

# Empty platforms are omitted; the nightly tag is what URLs must use.
small="$tmp/notes-small"; mkdir -p "$small"; : > "$small/qmt-nightly-x86_64-apple-darwin.tar.gz"
"$here/write-release-notes.sh" querymt/querymt nightly nightly "$small" "$tmp/notes-small.md"
if grep -q '### Windows' "$tmp/notes-small.md"; then
  fail "notes: empty platform omitted"; else pass "notes: empty platform omitted"; fi
expect_eq "notes: nightly tag in URLs" "1" \
  "$(grep -c 'releases/download/nightly/qmt-nightly-x86_64-apple-darwin.tar.gz' "$tmp/notes-small.md")"

# Regression: populated first and last sections around empty ones must keep
# every row under its own heading.
gap="$tmp/notes-gap"; mkdir -p "$gap"
: > "$gap/qmt-1.2.3-x86_64-apple-darwin.tar.gz"
: > "$gap/qmt-1.2.3-x86_64-pc-windows-msvc.zip"
: > "$gap/release.json"
"$here/write-release-notes.sh" querymt/querymt v1.2.3 1.2.3 "$gap" "$tmp/notes-gap.md"
expect_eq "notes: gap - macOS row" "### macOS - Intel" \
  "$(notes_section_of qmt-1.2.3-x86_64-apple-darwin "$tmp/notes-gap.md")"
expect_eq "notes: gap - Windows row" "### Windows - x64" \
  "$(notes_section_of qmt-1.2.3-x86_64-pc-windows-msvc "$tmp/notes-gap.md")"
expect_eq "notes: gap - manifest row" "### Web build & other files" \
  "$(notes_section_of release.json "$tmp/notes-gap.md")"
expect_eq "notes: gap - exactly three sections" "3" \
  "$(grep -c '^### ' "$tmp/notes-gap.md")"

empty="$tmp/notes-empty"; mkdir -p "$empty"
if "$here/write-release-notes.sh" querymt/querymt v1.2.3 1.2.3 "$empty" "$tmp/x.md" 2>/dev/null; then
  fail "notes: empty artifacts dir fails"; else pass "notes: empty artifacts dir fails"; fi
if "$here/write-release-notes.sh" querymt v1.2.3 1.2.3 "$notes_dir" "$tmp/x.md" 2>/dev/null; then
  fail "notes: repo without owner/name fails"; else pass "notes: repo without owner/name fails"; fi

# --- QueryMT Desktop (crates/querymt-gpui) bundle collection -----------------
if bash "$here/../../crates/querymt-gpui/scripts/release/test-release-scripts.sh"; then
  pass "desktop: release script tests"; else fail "desktop: release script tests"; fi

if [ "$failures" -gt 0 ]; then
  echo "$failures test(s) failed" >&2
  exit 1
fi
echo "all release script tests passed"
