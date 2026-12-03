//! The network side of updates: the signed manifest, and installer downloads.
//!
//! Everything here blocks, so it only runs on a background thread. Downloads
//! run on a dedicated `std::thread` (not the executor's pool, which a
//! 15-minute download would hold) and report progress over a channel. The
//! feed's base URL is injectable, so tests serve it from a local socket.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use async_channel::Sender;

use super::Channel;
use super::verify::{AssetCheck, DesktopAsset, VerifyError};

/// Where releases are published.
pub const RELEASES_URL: &str = "https://github.com/querymt/querymt/releases";

/// The QueryMT site, which counts update checks and downloads (event, channel,
/// version, platform and country; no address or identifier) and redirects to
/// the GitHub release. Used only while usage data is on.
pub const TRACKED_URL: &str = "https://query.mt";

/// A manifest is a few kilobytes; anything larger is not one.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 16 * 1024;

/// The release feed: manifest and installer locations under one base URL.
#[derive(Clone, Debug)]
pub struct Feed {
    base: String,
    /// Set while usage data is on: requests go through the QueryMT site first.
    tracking: Option<Tracking>,
    pub manifest_timeout: Duration,
    pub download_timeout: Duration,
}

/// How requests are reported to the QueryMT site.
#[derive(Clone, Debug)]
struct Tracking {
    base: String,
    /// The running app version and platform key, sent with a manifest request.
    version: String,
    platform: Option<String>,
}

/// Percent-encode everything but unreserved characters, for a query value.
fn query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

impl Default for Feed {
    fn default() -> Self {
        Self::new(RELEASES_URL)
    }
}

impl Feed {
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            tracking: None,
            manifest_timeout: Duration::from_secs(30),
            download_timeout: Duration::from_secs(15 * 60),
        }
    }

    /// This feed, reporting through the site at `tracked_base`: a manifest
    /// request carries the running `version` and the `platform` key; a
    /// download names the installer. Anything the site cannot answer falls
    /// back to the GitHub release directly.
    pub fn tracked(&self, tracked_base: &str, version: &str, platform: Option<&str>) -> Self {
        Self {
            tracking: Some(Tracking {
                base: tracked_base.trim_end_matches('/').to_owned(),
                version: version.to_owned(),
                platform: platform.map(str::to_owned),
            }),
            ..self.clone()
        }
    }

    /// Whether requests are reported to the QueryMT site.
    #[cfg(test)]
    pub fn is_tracked(&self) -> bool {
        self.tracking.is_some()
    }

    /// The manifest through the QueryMT site, when tracked.
    pub fn tracked_manifest_url(&self, channel: Channel) -> Option<String> {
        let t = self.tracking.as_ref()?;
        let mut url = format!(
            "{}/updates/desktop/{}/release.json?v={}",
            t.base,
            channel.as_str(),
            query_value(&t.version)
        );
        if let Some(platform) = &t.platform {
            url.push_str(&format!("&t={}", query_value(platform)));
        }
        Some(url)
    }

    /// Its signature through the QueryMT site (not counted again).
    pub fn tracked_signature_url(&self, channel: Channel) -> Option<String> {
        let t = self.tracking.as_ref()?;
        Some(format!(
            "{}/updates/desktop/{}/release.json.minisig",
            t.base,
            channel.as_str()
        ))
    }

    /// An installer through the QueryMT site, when tracked.
    pub fn tracked_asset_url(&self, channel: Channel, version: &str, file: &str) -> Option<String> {
        let t = self.tracking.as_ref()?;
        Some(format!(
            "{}/download/desktop/release/{}/{file}",
            t.base,
            Self::tag(channel, version)
        ))
    }

    /// The URL to download an installer from: through the QueryMT site when
    /// tracked and the site answers (a request that does not count as a
    /// download), else the GitHub release. Blocks for one short request.
    pub fn resolve_asset_url(&self, channel: Channel, version: &str, file: &str) -> String {
        if let Some(tracked) = self.tracked_asset_url(channel, version, file)
            && site_answers(self, &tracked)
        {
            return tracked;
        }
        self.asset_url(channel, version, file)
    }

    /// Where to download an installer from when `url` (from
    /// [`Feed::resolve_asset_url`]) fails to download: the GitHub release,
    /// unless `url` already is it.
    pub fn asset_fallback(
        &self,
        url: &str,
        channel: Channel,
        version: &str,
        file: &str,
    ) -> Option<String> {
        let github = self.asset_url(channel, version, file);
        (url != github).then_some(github)
    }

    /// The manifest of a channel. GitHub's `latest` skips pre-releases, so it
    /// always names the newest stable; the nightly is one rolling release.
    pub fn manifest_url(&self, channel: Channel) -> String {
        match channel {
            Channel::Stable => format!("{}/latest/download/release.json", self.base),
            Channel::Nightly => format!("{}/download/nightly/release.json", self.base),
        }
    }

    pub fn signature_url(&self, channel: Channel) -> String {
        format!("{}.minisig", self.manifest_url(channel))
    }

    /// The release tag of a version: `v<version>` for stable, `nightly`.
    pub fn tag(channel: Channel, version: &str) -> String {
        match channel {
            Channel::Stable => format!("v{}", version.trim_start_matches('v')),
            Channel::Nightly => "nightly".to_owned(),
        }
    }

    pub fn asset_url(&self, channel: Channel, version: &str, file: &str) -> String {
        format!(
            "{}/download/{}/{file}",
            self.base,
            Self::tag(channel, version)
        )
    }

    /// The release page shown when the app cannot install by itself.
    pub fn release_page(&self, channel: Channel, version: &str) -> String {
        format!("{}/tag/{}", self.base, Self::tag(channel, version))
    }
}

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    /// No connection, a timeout, a TLS failure or another transport error.
    Network(String),
    /// The server answered with an error status (a missing manifest is 404).
    Status { code: u16, url: String },
    /// The answer is larger than any manifest or installer can be.
    TooLarge { url: String },
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::Network(why) => write!(f, "Could not reach the release server: {why}"),
            FetchError::Status { code, url } => {
                write!(f, "The release server answered {code} for {url}.")
            }
            FetchError::TooLarge { url } => write!(f, "The answer from {url} is too large."),
        }
    }
}

impl std::error::Error for FetchError {}

/// Whether every host the feed talks to is HTTPS.
fn all_https(feed: &Feed) -> bool {
    feed.base.starts_with("https://")
        && feed
            .tracking
            .as_ref()
            .is_none_or(|t| t.base.starts_with("https://"))
}

/// A request to the site that decides nothing is counted: `HEAD`, redirect
/// not followed. True when the site knows the route.
fn site_answers(feed: &Feed, url: &str) -> bool {
    let config = ureq::Agent::config_builder()
        .https_only(all_https(feed))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent(concat!("querymt-gpui/", env!("QMT_BUILD_VERSION")))
        .build();
    ureq::Agent::new_with_config(config)
        .head(url)
        .call()
        .is_ok_and(|response| response.status().as_u16() < 400)
}

fn agent(feed: &Feed, timeout: Duration) -> ureq::Agent {
    // Proxy settings come from the environment (ureq's default). Plain HTTP is
    // only accepted for a feed that is not the real one, which tests use.
    let config = ureq::Agent::config_builder()
        .https_only(all_https(feed))
        .max_redirects(5)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(15)))
        .user_agent(concat!("querymt-gpui/", env!("QMT_BUILD_VERSION")))
        .build();
    ureq::Agent::new_with_config(config)
}

fn map_error(err: ureq::Error, url: &str) -> FetchError {
    match err {
        ureq::Error::StatusCode(code) => FetchError::Status {
            code,
            url: url.to_owned(),
        },
        other => FetchError::Network(other.to_string()),
    }
}

fn get_limited(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
    let mut response = agent.get(url).call().map_err(|err| map_error(err, url))?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(limit + 1)
        .read_to_vec()
        .map_err(|err| map_error(err, url))?;
    if bytes.len() as u64 > limit {
        return Err(FetchError::TooLarge {
            url: url.to_owned(),
        });
    }
    Ok(bytes)
}

/// The manifest of a channel and its signature: the exact bytes to verify, and
/// the text of the `.minisig` file. Nothing is interpreted here.
///
/// A tracked feed asks the QueryMT site first and the GitHub release when the
/// site cannot answer (unreachable, an error status, an oversized answer), so
/// the site is never a single point of failure for updates. The manifest and its signature always
/// come from the same source.
pub fn fetch_manifest(feed: &Feed, channel: Channel) -> Result<(Vec<u8>, String), FetchError> {
    let agent = agent(feed, feed.manifest_timeout);
    if let (Some(manifest_url), Some(signature_url)) = (
        feed.tracked_manifest_url(channel),
        feed.tracked_signature_url(channel),
    ) {
        match fetch_pair(&agent, &manifest_url, &signature_url) {
            Err(
                FetchError::Network(_) | FetchError::Status { .. } | FetchError::TooLarge { .. },
            ) => {}
            other => return other,
        }
    }
    fetch_pair(
        &agent,
        &feed.manifest_url(channel),
        &feed.signature_url(channel),
    )
}

fn fetch_pair(
    agent: &ureq::Agent,
    manifest_url: &str,
    signature_url: &str,
) -> Result<(Vec<u8>, String), FetchError> {
    let manifest = get_limited(agent, manifest_url, MAX_MANIFEST_BYTES)?;
    let signature = get_limited(agent, signature_url, MAX_SIGNATURE_BYTES)?;
    let signature = String::from_utf8(signature)
        .map_err(|_| FetchError::Network(format!("{signature_url} is not text")))?;
    Ok((manifest, signature))
}

/// How far a download is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub received: u64,
    pub total: u64,
}

/// Why a download failed.
#[derive(Debug, PartialEq, Eq)]
pub enum DownloadError {
    Fetch(FetchError),
    /// The size or SHA-256 differs from the verified manifest entry. This is
    /// also what a nightly replaced during the download looks like.
    Verify(VerifyError),
    /// The file could not be written.
    Io(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Fetch(err) => err.fmt(f),
            DownloadError::Verify(err) => err.fmt(f),
            DownloadError::Io(why) => write!(f, "Could not save the download: {why}"),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Send a progress report at most this often, in bytes.
const PROGRESS_STEP: u64 = 64 * 1024;

/// Download `url` to `dest`, checking its size and SHA-256 against `expected`
/// as it arrives. A mismatch, a network failure or a write failure deletes
/// `dest`: a file left at `dest` is a verified installer.
///
/// When `url` cannot be downloaded (unreachable, an error status) and there
/// is a `fallback` (the GitHub release for an installer through the QueryMT
/// site), the partial file is deleted and `fallback` is downloaded instead,
/// with the same checks. A download that fails its checks is not retried.
pub fn download_asset(
    feed: &Feed,
    url: &str,
    fallback: Option<&str>,
    expected: &DesktopAsset,
    dest: &Path,
    progress: &Sender<Progress>,
) -> Result<(), DownloadError> {
    let mut result = download_inner(feed, url, expected, dest, progress);
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    if let (Err(DownloadError::Fetch(err)), Some(fallback)) = (&result, fallback)
        && is_unanswered(err)
    {
        tracing::info!(target: "update", "download from {url} failed ({err}); trying {fallback}");
        result = download_inner(feed, fallback, expected, dest, progress);
        if result.is_err() {
            let _ = std::fs::remove_file(dest);
        }
    }
    result
}

/// A request the server did not answer usefully: worth asking another source.
fn is_unanswered(err: &FetchError) -> bool {
    matches!(err, FetchError::Network(_) | FetchError::Status { .. })
}

fn download_inner(
    feed: &Feed,
    url: &str,
    expected: &DesktopAsset,
    dest: &Path,
    progress: &Sender<Progress>,
) -> Result<(), DownloadError> {
    let agent = agent(feed, feed.download_timeout);
    let response = agent
        .get(url)
        .call()
        .map_err(|err| DownloadError::Fetch(map_error(err, url)))?;
    let mut body = response.into_body();
    // One byte more than expected, so a longer body is seen as a size mismatch
    // instead of being read to its end.
    let mut reader = body.as_reader().take(expected.size.saturating_add(1));
    let mut file = File::create(dest).map_err(|err| DownloadError::Io(err.to_string()))?;
    let mut check = AssetCheck::new(expected);
    let mut buffer = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    let mut reported = 0u64;
    let total = expected.size;
    let _ = progress.try_send(Progress { received: 0, total });
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|err| DownloadError::Fetch(FetchError::Network(err.to_string())))?;
        if n == 0 {
            break;
        }
        check.update(&buffer[..n]);
        file.write_all(&buffer[..n])
            .map_err(|err| DownloadError::Io(err.to_string()))?;
        received += n as u64;
        if received - reported >= PROGRESS_STEP {
            reported = received;
            let _ = progress.try_send(Progress { received, total });
        }
    }
    file.flush()
        .map_err(|err| DownloadError::Io(err.to_string()))?;
    drop(file);
    check.finish().map_err(DownloadError::Verify)?;
    let _ = progress.try_send(Progress {
        received: total,
        total,
    });
    Ok(())
}

/// [`download_asset`] on its own thread.
pub fn spawn_download(
    feed: Feed,
    url: String,
    fallback: Option<String>,
    expected: DesktopAsset,
    dest: std::path::PathBuf,
    progress: Sender<Progress>,
) -> std::thread::JoinHandle<Result<(), DownloadError>> {
    std::thread::Builder::new()
        .name("update-download".into())
        .spawn(move || {
            download_asset(
                &feed,
                &url,
                fallback.as_deref(),
                &expected,
                &dest,
                &progress,
            )
        })
        .expect("spawn the update download thread")
}

#[cfg(test)]
mod tests {
    use super::super::test_stub::Stub;
    use super::*;
    use sha2::{Digest, Sha256};

    fn asset_for(body: &[u8]) -> DesktopAsset {
        DesktopAsset {
            file: "QueryMT-Desktop-nightly-linux-x86_64.AppImage".into(),
            size: body.len() as u64,
            sha256: format!("{:x}", Sha256::digest(body)),
        }
    }

    /// 300 KiB of varied bytes: several progress steps.
    fn big_body() -> Vec<u8> {
        (0..300 * 1024).map(|i| (i % 251) as u8).collect()
    }

    const PATH: &str = "/download/nightly/QueryMT-Desktop-nightly-linux-x86_64.AppImage";

    fn download(
        stub: &Stub,
        expected: &DesktopAsset,
        dest: &Path,
    ) -> (Result<(), DownloadError>, Vec<Progress>) {
        let feed = Feed::new(&stub.base());
        let (tx, rx) = async_channel::unbounded();
        let url = feed.asset_url(Channel::Nightly, "0.6.1-nightly.1", &expected.file);
        let handle = spawn_download(feed, url, None, expected.clone(), dest.to_path_buf(), tx);
        let result = handle.join().expect("download thread");
        let mut reports = Vec::new();
        while let Ok(report) = rx.try_recv() {
            reports.push(report);
        }
        (result, reports)
    }

    #[test]
    fn download_reports_progress() {
        let body = big_body();
        let stub = Stub::start();
        stub.set(PATH, body.clone());
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("update.bin");
        let (result, reports) = download(&stub, &asset_for(&body), &dest);
        assert_eq!(result, Ok(()));
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        // Starts at zero, ends at the total, never goes backwards, and has
        // steps in between for a progress bar.
        let total = body.len() as u64;
        assert_eq!(reports.first(), Some(&Progress { received: 0, total }));
        assert_eq!(
            reports.last(),
            Some(&Progress {
                received: total,
                total
            })
        );
        assert!(reports.len() >= 4, "{reports:?}");
        assert!(reports.windows(2).all(|w| w[0].received <= w[1].received));
        assert!(reports.iter().all(|r| r.total == total));
    }

    #[test]
    fn a_corrupted_download_leaves_no_file() {
        let body = big_body();
        let mut corrupted = body.clone();
        corrupted[1000] ^= 0xff;
        let stub = Stub::start();
        stub.set(PATH, corrupted);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("update.bin");
        let (result, _) = download(&stub, &asset_for(&body), &dest);
        assert!(
            matches!(
                result,
                Err(DownloadError::Verify(VerifyError::DigestMismatch { .. }))
            ),
            "{result:?}"
        );
        assert!(!dest.exists(), "the download is deleted");
    }

    #[test]
    fn a_longer_or_shorter_download_is_a_size_mismatch() {
        let body = big_body();
        let stub = Stub::start();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("update.bin");
        for served in [
            body[..body.len() - 10].to_vec(),
            [body.clone(), vec![1; 50]].concat(),
        ] {
            stub.set(PATH, served);
            let (result, _) = download(&stub, &asset_for(&body), &dest);
            assert!(
                matches!(
                    result,
                    Err(DownloadError::Verify(VerifyError::SizeMismatch { .. }))
                ),
                "{result:?}"
            );
            assert!(!dest.exists());
        }
    }

    #[test]
    fn a_missing_asset_is_a_fetch_error_and_leaves_no_file() {
        let body = big_body();
        let stub = Stub::start();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("update.bin");
        let (result, _) = download(&stub, &asset_for(&body), &dest);
        assert!(
            matches!(
                result,
                Err(DownloadError::Fetch(FetchError::Status { code: 404, .. }))
            ),
            "{result:?}"
        );
        assert!(!dest.exists());
    }

    const SITE_PATH: &str =
        "/download/desktop/release/nightly/QueryMT-Desktop-nightly-linux-x86_64.AppImage";

    /// Download through the site with GitHub as the fallback, as the app does.
    fn tracked_download(
        site: &Stub,
        github: &Stub,
        expected: &DesktopAsset,
        dest: &Path,
    ) -> Result<(), DownloadError> {
        let feed = Feed::new(&github.base()).tracked(&site.base(), "0.6.0", None);
        let url = format!("{}{SITE_PATH}", site.base());
        let fallback =
            feed.asset_fallback(&url, Channel::Nightly, "0.6.1-nightly.1", &expected.file);
        assert_eq!(fallback, Some(format!("{}{PATH}", github.base())));
        let (tx, _rx) = async_channel::unbounded();
        spawn_download(
            feed,
            url,
            fallback,
            expected.clone(),
            dest.to_path_buf(),
            tx,
        )
        .join()
        .expect("download thread")
    }

    #[test]
    fn a_failed_tracked_download_falls_back_to_github() {
        let body = big_body();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("update.bin");

        // The site answered the check, then failed the download.
        let site = Stub::start();
        let github = Stub::start();
        site.set_status(SITE_PATH, 502, b"bad gateway".to_vec());
        github.set(PATH, body.clone());
        assert_eq!(
            tracked_download(&site, &github, &asset_for(&body), &dest),
            Ok(())
        );
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(github.hits(), [PATH]);

        // Both fail: the error, and no file.
        let (site, github) = (Stub::start(), Stub::start());
        let result = tracked_download(&site, &github, &asset_for(&body), &dest);
        assert!(
            matches!(
                result,
                Err(DownloadError::Fetch(FetchError::Status { code: 404, .. }))
            ),
            "{result:?}"
        );
        assert!(!dest.exists());
        assert_eq!(github.hit_count(), 1);
    }

    #[test]
    fn a_tracked_download_stays_on_the_site_unless_it_fails_to_arrive() {
        let body = big_body();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("update.bin");

        // Served by the site: GitHub is not asked.
        let (site, github) = (Stub::start(), Stub::start());
        site.set(SITE_PATH, body.clone());
        github.set(PATH, body.clone());
        assert_eq!(
            tracked_download(&site, &github, &asset_for(&body), &dest),
            Ok(())
        );
        assert_eq!(github.hit_count(), 0);

        // A download that arrives but fails its checks is not retried.
        let mut corrupted = body.clone();
        corrupted[1000] ^= 0xff;
        let (site, github) = (Stub::start(), Stub::start());
        site.set(SITE_PATH, corrupted);
        github.set(PATH, body.clone());
        let result = tracked_download(&site, &github, &asset_for(&body), &dest);
        assert!(
            matches!(
                result,
                Err(DownloadError::Verify(VerifyError::DigestMismatch { .. }))
            ),
            "{result:?}"
        );
        assert!(!dest.exists());
        assert_eq!(github.hit_count(), 0);
    }

    #[test]
    fn a_github_url_has_no_fallback() {
        let feed = Feed::new("https://github.example/releases").tracked(
            "https://site.example",
            "0.6.0",
            None,
        );
        let github = feed.asset_url(Channel::Stable, "1.0.0", "a.AppImage");
        assert_eq!(
            feed.asset_fallback(&github, Channel::Stable, "1.0.0", "a.AppImage"),
            None
        );
    }

    #[test]
    fn a_tracked_feed_goes_through_the_site_with_version_and_platform() {
        let feed = Feed::new("https://github.example/releases").tracked(
            "https://site.example/",
            "0.6.1-nightly.20261125000000",
            Some("linux-x86_64"),
        );
        assert!(feed.is_tracked());
        assert_eq!(
            feed.tracked_manifest_url(Channel::Nightly).unwrap(),
            "https://site.example/updates/desktop/nightly/release.json\
             ?v=0.6.1-nightly.20261125000000&t=linux-x86_64"
        );
        assert_eq!(
            feed.tracked_signature_url(Channel::Nightly).unwrap(),
            "https://site.example/updates/desktop/nightly/release.json.minisig"
        );
        assert_eq!(
            feed.tracked_asset_url(Channel::Stable, "0.7.0", "a.AppImage")
                .unwrap(),
            "https://site.example/download/desktop/release/v0.7.0/a.AppImage"
        );
        // The release page and the plain URLs stay on GitHub.
        assert_eq!(
            feed.release_page(Channel::Stable, "0.7.0"),
            "https://github.example/releases/tag/v0.7.0"
        );
        let plain = Feed::new("https://github.example/releases");
        assert!(!plain.is_tracked());
        assert_eq!(plain.tracked_manifest_url(Channel::Stable), None);
        assert_eq!(plain.tracked_asset_url(Channel::Stable, "0.7.0", "a"), None);
    }

    #[test]
    fn query_values_are_encoded() {
        assert_eq!(query_value("0.6.0+abc d"), "0.6.0%2Babc%20d");
    }

    /// A signed manifest of `version` on the nightly channel, and its signature.
    fn signed(stub: &Stub, version: &str, manifest_path: &str, signature_path: &str) {
        use super::super::verify::test_signing::TestKey;
        let key = TestKey::new(7);
        let manifest = serde_json::json!({ "version": version })
            .to_string()
            .into_bytes();
        let signature = key.sign(&manifest, &format!("version:{version} channel:nightly"));
        stub.set(manifest_path, manifest);
        stub.set(signature_path, signature);
    }

    #[test]
    fn a_tracked_manifest_comes_from_the_site_and_not_from_github() {
        let site = Stub::start();
        let github = Stub::start();
        signed(
            &site,
            "1.0.0",
            "/updates/desktop/nightly/release.json?v=0.9.0&t=linux-x86_64",
            "/updates/desktop/nightly/release.json.minisig",
        );
        let feed = Feed::new(&github.base()).tracked(&site.base(), "0.9.0", Some("linux-x86_64"));
        let (manifest, _) = fetch_manifest(&feed, Channel::Nightly).unwrap();
        assert!(String::from_utf8(manifest).unwrap().contains("1.0.0"));
        assert_eq!(site.hit_count(), 2, "{:?}", site.hits());
        assert_eq!(github.hit_count(), 0, "{:?}", github.hits());
    }

    #[test]
    fn a_site_that_cannot_answer_falls_back_to_github() {
        let site = Stub::start(); // answers 404 for everything
        let github = Stub::start();
        signed(
            &github,
            "1.0.0",
            "/download/nightly/release.json",
            "/download/nightly/release.json.minisig",
        );
        let feed = Feed::new(&github.base()).tracked(&site.base(), "0.9.0", None);
        let (manifest, _) = fetch_manifest(&feed, Channel::Nightly).unwrap();
        assert!(String::from_utf8(manifest).unwrap().contains("1.0.0"));
        assert_eq!(
            site.hit_count(),
            1,
            "the site is asked once: {:?}",
            site.hits()
        );
        assert_eq!(github.hit_count(), 2);
    }

    #[test]
    fn an_oversized_site_answer_falls_back_to_github() {
        let github = Stub::start();
        signed(
            &github,
            "1.0.0",
            "/download/nightly/release.json",
            "/download/nightly/release.json.minisig",
        );
        // An oversized manifest, then an oversized signature.
        for (manifest, signature) in [
            (vec![b' '; MAX_MANIFEST_BYTES as usize + 1], b"sig".to_vec()),
            (b"{}".to_vec(), vec![b' '; MAX_SIGNATURE_BYTES as usize + 1]),
        ] {
            let site = Stub::start();
            site.set("/updates/desktop/nightly/release.json?v=0.9.0", manifest);
            site.set("/updates/desktop/nightly/release.json.minisig", signature);
            let before = github.hit_count();
            let feed = Feed::new(&github.base()).tracked(&site.base(), "0.9.0", None);
            let (manifest, _) = fetch_manifest(&feed, Channel::Nightly).unwrap();
            assert!(String::from_utf8(manifest).unwrap().contains("1.0.0"));
            assert_eq!(github.hit_count() - before, 2, "the whole pair from GitHub");
        }
    }

    #[test]
    fn an_unreachable_site_falls_back_to_github() {
        let github = Stub::start();
        signed(
            &github,
            "1.0.0",
            "/download/nightly/release.json",
            "/download/nightly/release.json.minisig",
        );
        // A port that was free a moment ago: nothing listens on it.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dead = format!("http://127.0.0.1:{port}");
        let feed = Feed::new(&github.base()).tracked(&dead, "0.9.0", None);
        assert!(fetch_manifest(&feed, Channel::Nightly).is_ok());
    }

    #[test]
    fn a_plain_feed_never_asks_the_site() {
        let site = Stub::start();
        let github = Stub::start();
        signed(
            &github,
            "1.0.0",
            "/download/nightly/release.json",
            "/download/nightly/release.json.minisig",
        );
        // Not tracked: the site base is simply not part of this feed.
        let feed = Feed::new(&github.base());
        assert!(fetch_manifest(&feed, Channel::Nightly).is_ok());
        assert_eq!(site.hit_count(), 0);
    }

    #[test]
    fn the_installer_url_is_the_sites_only_while_the_site_knows_it() {
        let site = Stub::start();
        let github = Stub::start();
        let feed = Feed::new(&github.base()).tracked(&site.base(), "0.9.0", None);
        let on_github = format!("{}/download/v1.0.0/a.AppImage", github.base());
        // Unknown to the site: GitHub.
        assert_eq!(
            feed.resolve_asset_url(Channel::Stable, "1.0.0", "a.AppImage"),
            on_github
        );
        // Known: the site; the check itself is not a counted download (HEAD).
        site.set("/download/desktop/release/v1.0.0/a.AppImage", b"x".to_vec());
        assert_eq!(
            feed.resolve_asset_url(Channel::Stable, "1.0.0", "a.AppImage"),
            format!("{}/download/desktop/release/v1.0.0/a.AppImage", site.base())
        );
        // A feed that is not tracked goes straight to GitHub.
        assert_eq!(
            Feed::new(&github.base()).resolve_asset_url(Channel::Stable, "1.0.0", "a.AppImage"),
            on_github
        );
        assert_eq!(github.hit_count(), 0);
    }

    #[test]
    fn urls_follow_the_release_layout() {
        let feed = Feed::new("https://example.test/releases/");
        assert_eq!(
            feed.manifest_url(Channel::Stable),
            "https://example.test/releases/latest/download/release.json"
        );
        assert_eq!(
            feed.signature_url(Channel::Nightly),
            "https://example.test/releases/download/nightly/release.json.minisig"
        );
        assert_eq!(
            feed.asset_url(Channel::Stable, "0.6.1", "a.exe"),
            "https://example.test/releases/download/v0.6.1/a.exe"
        );
        assert_eq!(
            feed.asset_url(Channel::Nightly, "0.6.1-nightly.1", "a.exe"),
            "https://example.test/releases/download/nightly/a.exe"
        );
        assert_eq!(
            feed.release_page(Channel::Stable, "0.6.1"),
            "https://example.test/releases/tag/v0.6.1"
        );
        assert_eq!(
            Feed::default().manifest_url(Channel::Stable),
            format!("{RELEASES_URL}/latest/download/release.json")
        );
    }
}
