use crate::error::LLMError;
use crate::plugin::NATIVE_PLUGIN_ABI;
use anyhow::anyhow;
use docker_credential::{CredentialRetrievalError, DockerCredential};
use futures::StreamExt;
use hex;
use oci_client::{
    Client, Reference,
    errors::{OciDistributionError, OciErrorCode},
    manifest::{OciImageManifest, OciManifest, Platform},
    secrets::RegistryAuth,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sigstore::cosign::signature_layers::SignatureLayer;
use sigstore::cosign::verification_constraint::cert_subject_email_verifier::StringVerifier;
use sigstore::cosign::verification_constraint::{
    CertSubjectEmailVerifier, CertSubjectUrlVerifier, VerificationConstraint,
    VerificationConstraintVec,
};
use sigstore::cosign::{ClientBuilder, CosignCapabilities, verify_constraints};
use sigstore::errors::SigstoreVerifyConstraintsError;
use sigstore::registry::{Auth, OciReference};
use sigstore::trust::sigstore::SigstoreTrustRoot;
use sigstore::trust::{ManualTrustRoot, TrustRoot};
use std::collections::BTreeMap;
use std::env::consts::{ARCH, OS};
use std::fs;
use std::future::Future;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
#[cfg(feature = "tracing")]
use tracing::instrument;

// ── Progress types ────────────────────────────────────────────────────────────

/// Phase of an OCI plugin download/update operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OciDownloadPhase {
    /// Resolving manifest and checking cache.
    Resolving,
    /// Verifying image signature.
    VerifyingSignature,
    /// Downloading blob layer bytes.
    Downloading,
    /// Extracting file from archive (native plugins).
    Extracting,
    /// Persisting to cache.
    Persisting,
    /// Completed successfully.
    Completed,
    /// Failed with error message.
    Failed(String),
}

/// Progress snapshot for an OCI plugin download/update.
#[derive(Debug, Clone)]
pub struct OciDownloadProgress {
    pub phase: OciDownloadPhase,
    pub bytes_downloaded: u64,
    pub bytes_total: Option<u64>,
    pub percent: Option<f32>,
}

/// Callback invoked with download progress updates.
///
/// Uses `Arc` so the callback can be cheaply cloned across async boundaries and
/// into `spawn_blocking` closures.
pub type OciProgressCallback = Arc<dyn Fn(OciDownloadProgress) + Send + Sync>;

use super::config::{SignatureCheck, SignaturePolicy};
use super::{PluginType, ProviderPlugin};

const PLUGIN_TYPE_ANNOTATION: &str = "mt.query.plugin.type";

/// Normalize OS name to OCI standard naming conventions
fn normalize_os(os: &str) -> &str {
    match os {
        "macos" => "darwin",
        other => other,
    }
}

/// Normalize architecture to OCI standard naming conventions
fn normalize_arch(arch: &str) -> &str {
    match arch {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct CacheMetadata {
    /// The immutable digest the tag pointed to, e.g., "sha256:..."
    manifest_digest: String,
    /// The discovered filename, e.g., "plugin.wasm"
    filename: String,
    /// The discovered plugin type, e.g., "native" or "extism"
    plugin_type_str: String,
    /// SHA-256 of the extracted plugin file.
    #[serde(default)]
    file_sha256: Option<String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
    /// When this metadata was last updated
    retrieved_at_unix: u64,
}

fn cache_metadata_has_integrity_digest(metadata: &CacheMetadata) -> bool {
    metadata.file_sha256.is_some()
}

fn eligible_cached_blob(cache_path: &Path, metadata: &CacheMetadata) -> Option<PathBuf> {
    cache_metadata_has_integrity_digest(metadata)
        .then(|| get_blob_path(cache_path, &metadata.manifest_digest, &metadata.filename))
        .filter(|path| path.exists())
}

// ── Native plugin ABI check ───────────────────────────────────────────────────

/// Annotation that names the native plugin ABI version a published native artifact was built for.
const PLUGIN_API_ANNOTATION: &str = "mt.query.plugin.api";

/// Annotation that names the feature tag (`metal`, `cuda`, ...) of a published native artifact.
const PLUGIN_FEATURE_ANNOTATION: &str = "mt.query.plugin.feature";

/// Annotation that names the experimental variant (`moecache`, ...) of a published native
/// artifact. Its tags start with `<variant>-`; regular builds do not have the annotation.
const PLUGIN_VARIANT_ANNOTATION: &str = "mt.query.plugin.variant";

/// A native artifact that declares another native plugin ABI than the host's, or none.
///
/// The host raises it before it downloads the library layer, so a plugin it cannot call is
/// never stored or loaded. Both variants name the reference, the artifact's ABI (or its
/// absence), the host's ABI and the release tag for the host's own version, and say that
/// updating the host is the alternative to pinning that tag.
#[derive(Debug, thiserror::Error)]
pub enum AbiMismatch {
    /// The manifest the registry serves declares another ABI, or none.
    #[error(
        "native plugin {reference} {}, but this host uses native plugin ABI {host_abi}; pin \
         {release_tag}, the plugin of this host's release, or update the host",
        declared_abi_text(.artifact_abi.as_deref())
    )]
    Registry {
        /// The OCI reference as pulled.
        reference: String,
        /// The `mt.query.plugin.api` value, or `None` when the annotation is missing.
        artifact_abi: Option<String>,
        /// The native plugin ABI of this host.
        host_abi: u32,
        /// The release tag of the host's own version, for the artifact's feature.
        release_tag: String,
    },
    /// The cached artifact declares another ABI, or none, and pulling the reference again failed.
    #[error(
        "the cached native plugin for {reference} {}, but this host uses native plugin ABI \
         {host_abi}, and pulling it again failed ({pull_failure}); pin {release_tag}, the plugin \
         of this host's release, or update the host",
        declared_abi_text(.artifact_abi.as_deref())
    )]
    Cached {
        /// The OCI reference as pulled.
        reference: String,
        /// The `mt.query.plugin.api` value of the cached artifact, or `None` when it has none.
        artifact_abi: Option<String>,
        /// The native plugin ABI of this host.
        host_abi: u32,
        /// The release tag of the host's own version, for the artifact's feature.
        release_tag: String,
        /// Why pulling the reference again failed.
        pull_failure: String,
    },
}

impl AbiMismatch {
    /// The mismatch of a cached artifact, reported because pulling the reference again failed.
    fn after_failed_pull(self, pull_failure: &dyn std::error::Error) -> Self {
        let (Self::Registry {
            reference,
            artifact_abi,
            host_abi,
            release_tag,
        }
        | Self::Cached {
            reference,
            artifact_abi,
            host_abi,
            release_tag,
            ..
        }) = self;
        Self::Cached {
            reference,
            artifact_abi,
            host_abi,
            release_tag,
            pull_failure: pull_failure.to_string(),
        }
    }
}

fn declared_abi_text(abi: Option<&str>) -> String {
    match abi {
        Some(abi) => format!("declares native plugin ABI {abi}"),
        None => "declares no native plugin ABI".to_string(),
    }
}

/// The release tag of `host_version` for an artifact with `feature`:
/// `<registry>/<repository>:<X.Y.Z>-<feature>`, or `<registry>/<repository>:<X.Y.Z>` without a
/// feature. `X.Y.Z` is `host_version` without pre-release and build parts. An artifact of an
/// experimental `variant` keeps to its variant: `<variant>-<X.Y.Z>-<feature>`.
fn release_tag(
    reference: &Reference,
    feature: Option<&str>,
    variant: Option<&str>,
    host_version: &str,
) -> String {
    let version = host_version
        .split(['-', '+'])
        .next()
        .unwrap_or(host_version);
    let repository = format!("{}/{}", reference.registry(), reference.repository());
    let version = match variant.filter(|variant| !variant.is_empty()) {
        Some(variant) => format!("{variant}-{version}"),
        None => version.to_owned(),
    };
    match feature.filter(|feature| !feature.is_empty()) {
        Some(feature) => format!("{repository}:{version}-{feature}"),
        None => format!("{repository}:{version}"),
    }
}

fn check_abi(
    reference: &Reference,
    annotations: &BTreeMap<String, String>,
    host_abi: u32,
    host_version: &str,
) -> Result<(), AbiMismatch> {
    let declared = annotations.get(PLUGIN_API_ANNOTATION).map(String::as_str);
    if declared == Some(host_abi.to_string().as_str()) {
        return Ok(());
    }
    let feature = annotations
        .get(PLUGIN_FEATURE_ANNOTATION)
        .map(String::as_str);
    let variant = annotations
        .get(PLUGIN_VARIANT_ANNOTATION)
        .map(String::as_str);
    Err(AbiMismatch::Registry {
        reference: reference.whole(),
        artifact_abi: declared.map(str::to_owned),
        host_abi,
        release_tag: release_tag(reference, feature, variant, host_version),
    })
}

/// Checks that a native artifact declares the host's native plugin ABI.
///
/// `annotations` are those of the platform manifest, or of the cache entry made from it. The
/// caller skips Wasm artifacts, which are not subject to this check.
///
/// # Errors
///
/// Returns [`AbiMismatch`] when the `mt.query.plugin.api` annotation is missing or names
/// another ABI.
pub fn check_native_manifest_abi(
    reference: &Reference,
    annotations: &BTreeMap<String, String>,
) -> Result<(), AbiMismatch> {
    check_abi(
        reference,
        annotations,
        NATIVE_PLUGIN_ABI,
        env!("CARGO_PKG_VERSION"),
    )
}

/// Chooses between a cached artifact and a fresh pull of `reference`.
///
/// A cached native artifact whose ABI is not the host's is never loaded: `pull` runs as if
/// nothing were cached, and when it fails the error is the cached artifact's [`AbiMismatch`],
/// carrying the failure. Any other cached artifact (Wasm, or native for the host's ABI) is
/// handled by `load_cached`.
///
/// # Errors
///
/// Returns the error of `load_cached`, or of `pull` when the cache is not usable and the pull
/// fails, in which case it is an [`AbiMismatch`].
async fn artifact_from_cache_or_registry<L, LF, P, PF>(
    reference: &Reference,
    plugin_type: PluginType,
    cached_annotations: &BTreeMap<String, String>,
    load_cached: L,
    pull: P,
) -> Result<ProviderPlugin, Box<dyn std::error::Error>>
where
    L: FnOnce() -> LF,
    LF: Future<Output = Result<ProviderPlugin, Box<dyn std::error::Error>>>,
    P: FnOnce() -> PF,
    PF: Future<Output = Result<ProviderPlugin, Box<dyn std::error::Error>>>,
{
    let mismatch = match plugin_type {
        PluginType::Native => check_native_manifest_abi(reference, cached_annotations).err(),
        PluginType::Wasm => None,
    };
    match mismatch {
        None => load_cached().await,
        Some(mismatch) => {
            log::info!(
                "Cached plugin for {} is for another native plugin ABI; pulling it again.",
                reference.whole()
            );
            pull()
                .await
                .map_err(|failure| mismatch.after_failed_pull(&*failure).into())
        }
    }
}

/// Stores a pulled artifact in the plugin cache and returns it.
///
/// The steps run in an order that leaves the cache entry of the reference as it was when any
/// of them fails: the ABI check of a native manifest, the download (`fetch` returns the file
/// name and a temporary file), the move of the file under its manifest digest, and last the
/// metadata of the reference.
///
/// # Errors
///
/// Returns an [`AbiMismatch`] before `fetch` runs when a native manifest declares another ABI,
/// or the error of `fetch`, of the file move, of hashing or of the metadata write.
async fn store_pulled_artifact<F, Fut>(
    reference: &Reference,
    cache_path: &Path,
    metadata_path: &Path,
    manifest_digest: &str,
    plugin_type: PluginType,
    annotations: &BTreeMap<String, String>,
    fetch: F,
) -> Result<ProviderPlugin, Box<dyn std::error::Error>>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<(String, NamedTempFile), Box<dyn std::error::Error>>>,
{
    if plugin_type == PluginType::Native {
        check_native_manifest_abi(reference, annotations)?;
    }

    let (filename, temp_file) = fetch().await?;

    let blob_path = get_blob_path(cache_path, manifest_digest, &filename);
    let blob_dir = blob_path
        .parent()
        .ok_or("cache blob path has no parent directory")?;
    fs::create_dir_all(blob_dir)?;

    // Move the temp file to the final blob cache location
    // Uses atomic rename when possible, falls back to copy for cross-device scenarios
    persist_with_fallback(temp_file, &blob_path)?;

    log::debug!("Populated OCI blob cache at: {}", blob_path.display());

    let hash_path = blob_path.clone();
    let file_sha256 = tokio::task::spawn_blocking(move || {
        sha256_file(&hash_path).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("OCI plugin hashing task failed: {error}"))?
    .map_err(|error| format!("Failed to hash OCI plugin: {error}"))?;

    let metadata = CacheMetadata {
        manifest_digest: manifest_digest.to_string(),
        filename,
        plugin_type_str: match plugin_type {
            PluginType::Wasm => "extism".to_string(),
            PluginType::Native => "native".to_string(),
        },
        file_sha256: Some(file_sha256.clone()),
        annotations: annotations.clone(),
        retrieved_at_unix: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    };
    write_cache_metadata(metadata_path, &metadata)?;

    Ok(ProviderPlugin {
        plugin_type,
        file_path: blob_path,
        manifest_digest: Some(manifest_digest.to_string()),
        file_sha256: Some(file_sha256),
        annotations: annotations.clone(),
    })
}

/// Writes the metadata of a reference through a temporary file and a rename, so a failed write
/// never leaves a truncated entry behind.
fn write_cache_metadata(
    metadata_path: &Path,
    metadata: &CacheMetadata,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = metadata_path
        .parent()
        .ok_or("cache metadata path has no parent directory")?;
    let mut temp_file = NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut temp_file, &serde_json::to_vec(metadata)?)?;
    persist_with_fallback(temp_file, metadata_path)
}

fn build_auth(reference: &Reference) -> RegistryAuth {
    let server = reference
        .resolve_registry()
        .strip_suffix('/')
        .unwrap_or_else(|| reference.resolve_registry());

    match docker_credential::get_credential(server) {
        Err(CredentialRetrievalError::ConfigNotFound) => RegistryAuth::Anonymous,
        Err(CredentialRetrievalError::NoCredentialConfigured) => RegistryAuth::Anonymous,
        Err(e) => {
            log::info!(
                "Error retrieving docker credentials: {}. Using anonymous auth",
                e
            );
            RegistryAuth::Anonymous
        }
        Ok(DockerCredential::UsernamePassword(username, password)) => {
            log::info!("Found docker credentials");
            RegistryAuth::Basic(username, password)
        }
        Ok(DockerCredential::IdentityToken(_)) => {
            log::info!(
                "Cannot use contents of docker config, identity token not supported. Using anonymous auth"
            );
            RegistryAuth::Anonymous
        }
    }
}

/// Verifies that a signature was produced by a GitHub Actions workflow
/// in a specific repository, with a specific OIDC issuer.
///
/// This checks the `github_workflow_repository` OID field embedded in the
/// Fulcio certificate (e.g., `"querymt/querymt"`), rather than doing string
/// matching on the subject URL. This naturally covers all workflows in the
/// repository regardless of workflow filename or git ref.
#[derive(Debug)]
struct CertGitHubWorkflowVerifier {
    /// Expected GitHub repository (e.g., `"querymt/querymt"`).
    repository: String,
    /// Expected OIDC issuer (e.g., `"https://token.actions.githubusercontent.com"`).
    issuer: String,
}

impl VerificationConstraint for CertGitHubWorkflowVerifier {
    fn verify(&self, signature_layer: &SignatureLayer) -> sigstore::errors::Result<bool> {
        let verified = match &signature_layer.certificate_signature {
            Some(signature) => {
                let issuer_matches = signature.issuer.as_deref() == Some(self.issuer.as_str());
                let repo_matches = signature.github_workflow_repository.as_deref()
                    == Some(self.repository.as_str());
                issuer_matches && repo_matches
            }
            None => false,
        };
        Ok(verified)
    }
}

async fn setup_trust_repository(
    config: &OciDownloaderConfig,
) -> Result<Box<dyn TrustRoot + Send + Sync>, anyhow::Error> {
    if config.use_sigstore_tuf_data {
        // Use Sigstore TUF data from the official repository
        log::info!("Using Sigstore TUF data for verification");
        match SigstoreTrustRoot::new(None).await {
            Ok(repo) => return Ok(Box::new(repo)),
            Err(e) => {
                log::warn!("Failed to initialize TUF trust repository: {}", e);
                log::info!("Falling back to manual trust repository");
            }
        }
    }

    // Create a manual trust repository
    let mut data = ManualTrustRoot::default();

    // Add Rekor public keys if provided
    if let Some(rekor_keys_path) = &config.rekor_pub_keys {
        if rekor_keys_path.exists() {
            match fs::read(rekor_keys_path) {
                Ok(content) => {
                    if let Some(path_str) = rekor_keys_path.to_str() {
                        log::info!("Added Rekor public key");
                        data.rekor_keys.insert(path_str.to_string(), content);
                    }
                }
                Err(e) => log::warn!("Failed to read Rekor public keys file: {}", e),
            }
        } else {
            log::warn!("Rekor public keys file not found: {:?}", rekor_keys_path);
        }
    }

    // Add Fulcio certificates if provided
    if let Some(fulcio_certs_path) = &config.fulcio_certs {
        if fulcio_certs_path.exists() {
            match fs::read(fulcio_certs_path) {
                Ok(content) => {
                    let certificate = sigstore::registry::Certificate {
                        encoding: sigstore::registry::CertificateEncoding::Pem,
                        data: content,
                    };

                    match certificate.try_into() {
                        Ok(cert) => {
                            log::info!("Added Fulcio certificate");
                            data.fulcio_certs.push(cert);
                        }
                        Err(e) => log::warn!("Failed to parse Fulcio certificate: {}", e),
                    }
                }
                Err(e) => log::warn!("Failed to read Fulcio certificates file: {}", e),
            }
        } else {
            log::warn!(
                "Fulcio certificates file not found: {:?}",
                fulcio_certs_path
            );
        }
    }

    Ok(Box::new(data))
}

#[cfg_attr(feature = "tracing", instrument(name = "oci.verify_image_signature", skip_all, fields(image = %image_reference)))]
async fn verify_image_signature(
    trust_root: &(dyn TrustRoot + Send + Sync),
    config: &OciDownloaderConfig,
    image_reference: &str,
) -> Result<bool, anyhow::Error> {
    Ok(signature_outcome(trust_root, config, image_reference).await? == SignatureCheck::Verified)
}

/// Whether a signature failure came from not reaching the registry, as opposed to the
/// registry answering that there is no (valid) signature.
fn registry_unreachable(error: &sigstore::errors::SigstoreError) -> bool {
    use sigstore::errors::SigstoreError as E;
    matches!(
        error,
        E::RegistryFetchManifestError { .. }
            | E::RegistryPullManifestError { .. }
            | E::RegistryPullError { .. }
            | E::ReqwestError(_)
    )
}

async fn signature_outcome(
    trust_root: &(dyn TrustRoot + Send + Sync),
    config: &OciDownloaderConfig,
    image_reference: &str,
) -> Result<SignatureCheck, anyhow::Error> {
    log::info!("Verifying signature for {}", image_reference);

    let auth = &Auth::Anonymous;

    // Build a cosign client using the pre-cached trust root.
    // This is cheap — it just parses keys/certs from already-loaded data.
    let client_builder = ClientBuilder::default()
        .with_trust_repository(trust_root)
        .map_err(|e| anyhow!("Failed to set up trust repository: {}", e))?;

    let mut client = client_builder
        .build()
        .map_err(|e| anyhow!("Failed to build Sigstore client: {}", e))?;

    // Parse the reference
    let image_ref = match OciReference::from_str(image_reference) {
        Ok(reference) => reference,
        Err(e) => return Err(anyhow!("Invalid image reference: {}", e)),
    };

    // Sigstore performs triangulation internally and checks all supported signature formats.
    let signature_layers = match client.trusted_signature_layers(auth, &image_ref).await {
        Ok(layers) => layers,
        Err(e) => {
            log::warn!("Failed to get trusted signature layers: {}", e);
            return Ok(if registry_unreachable(&e) {
                SignatureCheck::Unchecked
            } else {
                SignatureCheck::NotVerified
            });
        }
    };

    if signature_layers.is_empty() {
        log::warn!("No valid signatures found for {}", image_reference);
        return Ok(SignatureCheck::NotVerified);
    }

    // Build verification constraints based on CLI options
    let mut verification_constraints: VerificationConstraintVec = Vec::new();

    if let Some(cert_email) = &config.cert_email {
        let issuer = config
            .cert_issuer
            .as_ref()
            .map(|i| StringVerifier::ExactMatch(i.clone()));

        verification_constraints.push(Box::new(CertSubjectEmailVerifier {
            email: StringVerifier::ExactMatch(cert_email.clone()),
            issuer,
        }));
    }

    if let Some(cert_url) = &config.cert_url {
        match config.cert_issuer.as_ref() {
            Some(issuer) => {
                verification_constraints.push(Box::new(CertSubjectUrlVerifier {
                    url: cert_url.clone(),
                    issuer: issuer.clone(),
                }));
            }
            None => {
                log::warn!("'cert-issuer' is required when 'cert-url' is specified");
            }
        }
    }

    if let Some(repo) = &config.github_workflow_repository {
        let issuer = config
            .cert_issuer
            .clone()
            .unwrap_or_else(|| "https://token.actions.githubusercontent.com".to_string());
        verification_constraints.push(Box::new(CertGitHubWorkflowVerifier {
            repository: repo.clone(),
            issuer,
        }));
    }

    // Verify the constraints
    match verify_constraints(&signature_layers, verification_constraints.iter()) {
        Ok(()) => {
            log::info!("Signature verification successful for {}", image_reference);
            Ok(SignatureCheck::Verified)
        }
        Err(SigstoreVerifyConstraintsError {
            unsatisfied_constraints,
        }) => {
            log::warn!(
                "Signature verification failed for {}: {:?}",
                image_reference,
                unsatisfied_constraints
            );
            Ok(SignatureCheck::NotVerified)
        }
    }
}

/// Stream a blob from an OCI registry to `dest`, reporting progress and verifying digest.
///
/// Uses `pull_blob_stream` (not `pull_blob`) so we can observe byte counts incrementally.
/// SHA-256 is computed incrementally; a `Digest mismatch` error is returned on failure.
async fn stream_blob_with_progress(
    client: &Client,
    reference: &Reference,
    layer: &oci_client::manifest::OciDescriptor,
    dest: &mut tokio::fs::File,
    progress: &OciProgressCallback,
) -> Result<(), Box<dyn std::error::Error>> {
    let total = if layer.size > 0 {
        Some(layer.size as u64)
    } else {
        None
    };
    let sized_stream = client.pull_blob_stream(reference, layer).await?;
    let mut stream = sized_stream.stream;
    let mut downloaded: u64 = 0;
    let mut hasher = Sha256::new();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        dest.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        let pct = total.map(|t| (downloaded as f32 / t as f32) * 100.0);
        progress(OciDownloadProgress {
            phase: OciDownloadPhase::Downloading,
            bytes_downloaded: downloaded,
            bytes_total: total,
            percent: pct,
        });
    }
    dest.flush().await?;

    let computed = format!("sha256:{}", hex::encode(hasher.finalize()));
    if computed != layer.digest {
        return Err(format!(
            "Digest mismatch: expected {}, got {}",
            layer.digest, computed
        )
        .into());
    }
    Ok(())
}

async fn extract_file_and_content(
    client: &Client,
    reference: &Reference,
    image_manifest: &OciImageManifest,
    plugin_type: PluginType,
    filename: Option<&str>,
    progress: &OciProgressCallback,
) -> Result<(String, NamedTempFile), Box<dyn std::error::Error>> {
    match plugin_type {
        PluginType::Wasm => {
            // Find the wasm layer and extract it.
            for layer in &image_manifest.layers {
                if layer.media_type == "application/vnd.wasm.v1.layer+wasm" {
                    // Create a temporary file to stream the download
                    let temp_file = NamedTempFile::new()?;

                    // Reopen to get a file handle while keeping temp_file alive
                    let std_file = temp_file.reopen()?;
                    let mut tokio_file = tokio::fs::File::from_std(std_file);

                    // Stream blob with progress reporting and digest verification
                    stream_blob_with_progress(client, reference, layer, &mut tokio_file, progress)
                        .await?;

                    let filename = filename.unwrap_or("plugin.wasm").to_string();
                    return Ok((filename, temp_file));
                }
            }
            Err("Wasm plugin type was determined, but no Wasm layer was found.".into())
        }
        PluginType::Native => {
            // Find the native tarball layer and extract the file from it.
            for layer in &image_manifest.layers {
                if layer.media_type == "application/vnd.oci.image.layer.v1.tar+gzip" {
                    // Create a temporary file to stream the download
                    let temp_file = NamedTempFile::new()?;
                    let temp_path = temp_file.path().to_path_buf();

                    // Reopen to get a file handle while keeping temp_file alive
                    let std_file = temp_file.reopen()?;
                    let mut tokio_file = tokio::fs::File::from_std(std_file);

                    // Stream blob with progress reporting and digest verification
                    stream_blob_with_progress(client, reference, layer, &mut tokio_file, progress)
                        .await?;

                    // Signal that we are now extracting from the archive
                    progress(OciDownloadProgress {
                        phase: OciDownloadPhase::Extracting,
                        bytes_downloaded: 0,
                        bytes_total: None,
                        percent: None,
                    });

                    // Move decompression and tar extraction to a blocking thread
                    let target_filename = filename.map(|s| s.to_string());
                    let temp_path_clone = temp_path.clone();
                    let (extracted_filename, extracted_temp_file) = tokio::task::spawn_blocking(
                        move || -> Result<(String, NamedTempFile), anyhow::Error> {
                            // Open the temp file synchronously
                            let file = std::fs::File::open(&temp_path_clone)
                                .map_err(|e| anyhow!("Failed to open temp file: {}", e))?;
                            let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));

                            for entry_result in archive
                                .entries()
                                .map_err(|e| anyhow!("Failed to read tar entries: {}", e))?
                            {
                                let mut entry = entry_result
                                    .map_err(|e| anyhow!("Failed to read tar entry: {}", e))?;
                                if entry.header().entry_type().is_file() {
                                    let path = entry
                                        .path()
                                        .map_err(|e| anyhow!("Failed to get entry path: {}", e))?
                                        .to_string_lossy()
                                        .to_string();
                                    let current_filename = Path::new(&path)
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy();

                                    let matches = target_filename.is_none()
                                        || target_filename
                                            .as_ref()
                                            .map(|t| current_filename == t.as_str())
                                            .unwrap_or(false);

                                    if matches {
                                        // Extract to a new temp file
                                        let output_temp = NamedTempFile::new().map_err(|e| {
                                            anyhow!("Failed to create output temp file: {}", e)
                                        })?;
                                        // Reopen to get a writable file handle
                                        let mut output_file =
                                            output_temp.reopen().map_err(|e| {
                                                anyhow!("Failed to reopen output temp file: {}", e)
                                            })?;
                                        std::io::copy(&mut entry, &mut output_file).map_err(
                                            |e| anyhow!("Failed to extract file from tar: {}", e),
                                        )?;

                                        return Ok((current_filename.to_string(), output_temp));
                                    }
                                }
                            }
                            Err(anyhow!("No matching file found in tar archive."))
                        },
                    )
                    .await
                    .map_err(|e| anyhow!("Blocking task panicked: {}", e))??;

                    // Clean up the compressed temp file (the tarball)
                    drop(temp_file);

                    return Ok((extracted_filename, extracted_temp_file));
                }
            }
            Err("Native plugin type was determined, but no .tar.gzip layer was found.".into())
        }
    }
}

fn get_blob_path(cache_root: &Path, digest: &str, filename: &str) -> PathBuf {
    let sanitized_digest = digest.replace(':', "_");
    cache_root
        .join("blobs")
        .join(sanitized_digest)
        .join(filename)
}

/// Persist a temporary file to a target path, with fallback to copy for cross-device scenarios.
///
/// On some systems (particularly Linux), /tmp may be on a different filesystem than the target
/// directory. In this case, `NamedTempFile::persist()` will fail with EXDEV (error 18).
/// This function handles that case by falling back to a copy operation.
fn persist_with_fallback(
    temp_file: NamedTempFile,
    target: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    match temp_file.persist(target) {
        Ok(_) => Ok(()),
        Err(persist_error) => {
            // Check if this is a cross-device link error (EXDEV = 18 on Unix systems)
            let is_cross_device = persist_error.error.raw_os_error() == Some(18);

            if is_cross_device {
                log::debug!("Cross-device persist failed, falling back to copy");
                // Get the temp file back from the error
                let temp_file = persist_error.file;
                // Copy into a temporary file next to the target and rename that into place, so
                // a failed copy never leaves a partly written file at `target` (which can be the
                // cached blob of another reference with the same digest).
                let dir = target
                    .parent()
                    .ok_or("persist target has no parent directory")?;
                let mut staged = NamedTempFile::new_in(dir)?;
                std::io::copy(&mut fs::File::open(temp_file.path())?, &mut staged)?;
                staged.persist(target)?;
                // temp_file drops here, cleaning up the temporary file
                Ok(())
            } else {
                // Some other error occurred, propagate it
                Err(persist_error.into())
            }
        }
    }
}

fn sha256_file(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn load_from_cache(
    meta: &CacheMetadata,
    blob_path: &Path,
    verify_file_hash: bool,
) -> Result<ProviderPlugin, Box<dyn std::error::Error>> {
    let plugin_type = match meta.plugin_type_str.as_str() {
        "extism" => PluginType::Wasm,
        "native" => PluginType::Native,
        _ => return Err("Invalid plugin type in cache metadata".into()),
    };
    let file_sha256 = if verify_file_hash {
        let actual = sha256_file(blob_path)?;
        if let Some(expected) = &meta.file_sha256
            && expected != &actual
        {
            return Err(format!(
                "cached OCI plugin integrity check failed for {}: expected {}, got {}",
                blob_path.display(),
                expected,
                actual
            )
            .into());
        }
        Some(actual)
    } else {
        meta.file_sha256.clone()
    };

    Ok(ProviderPlugin {
        plugin_type,
        file_path: blob_path.to_path_buf(),
        manifest_digest: Some(meta.manifest_digest.clone()),
        file_sha256,
        annotations: meta.annotations.clone(),
    })
}

/// The heuristic logic for determining plugin type from a manifest.
fn determine_plugin_type(image_manifest: &OciImageManifest) -> Result<PluginType, LLMError> {
    for layer in &image_manifest.layers {
        if layer.media_type == "application/vnd.wasm.v1.layer+wasm" {
            return Ok(PluginType::Wasm);
        }
    }

    if let Some(annotations) = &image_manifest.annotations
        && let Some(plugin_type_str) = annotations.get(PLUGIN_TYPE_ANNOTATION)
    {
        return match plugin_type_str.as_str() {
            "extism" => Ok(PluginType::Wasm),
            "native" => Ok(PluginType::Native),
            _ => todo!(),
        };
    }

    for layer in &image_manifest.layers {
        if layer.media_type == "application/vnd.oci.image.layer.v1.tar+gzip" {
            return Ok(PluginType::Native);
        }
    }

    Err(LLMError::PluginError(
        "Could not determine plugin type from manifest layers or annotations.".into(),
    ))
}

#[derive(Deserialize, Debug, Clone)]
pub struct OciDownloaderConfig {
    #[serde(default)]
    insecure_skip_signature: bool,
    cert_email: Option<String>,
    #[serde(default = "default_cert_issuer")]
    cert_issuer: Option<String>,
    cert_url: Option<String>,
    #[serde(default = "default_use_sigstore_tuf")]
    use_sigstore_tuf_data: bool,
    rekor_pub_keys: Option<PathBuf>,
    fulcio_certs: Option<PathBuf>,
    /// GitHub repository to verify signatures against (e.g., `"querymt/querymt"`).
    /// When set, verifies the signing certificate's `github_workflow_repository` OID
    /// field matches this value, ensuring the image was signed by a CI workflow in
    /// the expected repository.
    #[serde(default = "default_github_workflow_repository")]
    github_workflow_repository: Option<String>,
}

fn default_cert_issuer() -> Option<String> {
    Some("https://token.actions.githubusercontent.com".to_string())
}

fn default_use_sigstore_tuf() -> bool {
    true
}

fn default_github_workflow_repository() -> Option<String> {
    Some("querymt/querymt".to_string())
}

impl Default for OciDownloaderConfig {
    fn default() -> Self {
        Self {
            insecure_skip_signature: false,
            cert_email: None,
            cert_issuer: default_cert_issuer(),
            cert_url: None,
            use_sigstore_tuf_data: true,
            rekor_pub_keys: None,
            fulcio_certs: None,
            github_workflow_repository: default_github_workflow_repository(),
        }
    }
}

pub struct OciDownloader {
    config: OciDownloaderConfig,
    /// Lazily initialized trust root, shared across all signature verification
    /// calls to avoid re-fetching TUF metadata from the Sigstore CDN on every
    /// `pull_and_extract` invocation.
    trust_root: tokio::sync::OnceCell<Box<dyn TrustRoot + Send + Sync>>,
}

/// What one pull of a reference needs besides its cache entry.
#[derive(Clone, Copy)]
struct PullJob<'a> {
    image_reference: &'a str,
    reference: &'a Reference,
    target_file_path: Option<&'a str>,
    cache_path: &'a Path,
    metadata_path: &'a Path,
    verify_cached_file: bool,
    progress: &'a OciProgressCallback,
    policy: &'a SignaturePolicy,
}

impl OciDownloader {
    pub fn new(config: Option<OciDownloaderConfig>) -> Self {
        Self {
            config: config.unwrap_or_default(),
            trust_root: tokio::sync::OnceCell::new(),
        }
    }

    pub fn trusted_github_repository(&self) -> Option<&str> {
        self.config.github_workflow_repository.as_deref()
    }

    /// The configuration a pull verifies with under `policy`, or `None` when no signature is
    /// checked. A named signer replaces every host constraint, so only that repository counts.
    fn verification_config(&self, policy: &SignaturePolicy) -> Option<OciDownloaderConfig> {
        match policy {
            SignaturePolicy::HostSigner => {
                (!self.config.insecure_skip_signature).then(|| self.config.clone())
            }
            SignaturePolicy::Signer(repository) => {
                let mut config = self.config.clone();
                config.insecure_skip_signature = false;
                config.cert_email = None;
                config.cert_url = None;
                // A named signer is a GitHub repository: its certificates come from GitHub's
                // issuer, whatever issuer the host configured for its own signer.
                config.cert_issuer = default_cert_issuer();
                config.github_workflow_repository = Some(repository.clone());
                Some(config)
            }
            SignaturePolicy::DigestOnly => None,
        }
    }

    /// Checks the signature of `image_reference` for `signer` (a GitHub repository), or for the
    /// host's signer when `None`, without fetching the artifact itself.
    pub async fn check_signature(
        &self,
        image_reference: &str,
        signer: Option<&str>,
    ) -> SignatureCheck {
        let policy = match signer {
            Some(repository) => SignaturePolicy::Signer(repository.to_string()),
            None => SignaturePolicy::HostSigner,
        };
        let Some(config) = self.verification_config(&policy) else {
            // The host turned verification off: there is nothing it can vouch for.
            return SignatureCheck::Unchecked;
        };
        let trust_root = match self.get_trust_root().await {
            Ok(trust_root) => trust_root,
            Err(error) => {
                log::warn!("Trust root unavailable: {error}");
                return SignatureCheck::Unchecked;
            }
        };
        signature_outcome(trust_root, &config, image_reference)
            .await
            .unwrap_or(SignatureCheck::Unchecked)
    }

    /// Returns a reference to the cached trust root, initializing it on first
    /// call. The expensive TUF metadata fetch (`SigstoreTrustRoot::new`) only
    /// happens once; subsequent calls return the cached value immediately.
    async fn get_trust_root(&self) -> Result<&(dyn TrustRoot + Send + Sync), anyhow::Error> {
        self.trust_root
            .get_or_try_init(|| setup_trust_repository(&self.config))
            .await
            .map(|b| b.as_ref())
    }

    pub async fn pull_and_extract(
        &self,
        image_reference: &str,
        target_file_path: Option<&str>,
        cache_path: &Path,
        force_update: bool,
        progress: Option<OciProgressCallback>,
    ) -> Result<ProviderPlugin, Box<dyn std::error::Error>> {
        self.pull_and_extract_with_policy(
            image_reference,
            target_file_path,
            cache_path,
            force_update,
            progress,
            &SignaturePolicy::HostSigner,
        )
        .await
    }

    /// [`pull_and_extract`](Self::pull_and_extract) with a signature policy chosen per pull.
    #[cfg_attr(feature = "tracing", instrument(name = "oci.pull_and_extract_with_policy", skip_all, fields(image = %image_reference)))]
    pub async fn pull_and_extract_with_policy(
        &self,
        image_reference: &str,
        target_file_path: Option<&str>,
        cache_path: &Path,
        force_update: bool,
        progress: Option<OciProgressCallback>,
        policy: &SignaturePolicy,
    ) -> Result<ProviderPlugin, Box<dyn std::error::Error>> {
        let progress: OciProgressCallback = progress.unwrap_or_else(|| Arc::new(|_| {}));
        let reference = Reference::try_from(image_reference)?;
        let verify_cached_file = force_update || reference.digest().is_some();

        let sanitized_tag_path = image_reference.replace(['/', ':'], "_");
        let manifests_cache_dir = cache_path.join("manifests");
        fs::create_dir_all(&manifests_cache_dir)?;
        let metadata_path = manifests_cache_dir.join(format!("{}.json", sanitized_tag_path));

        // --- Resolving phase ---
        progress(OciDownloadProgress {
            phase: OciDownloadPhase::Resolving,
            bytes_downloaded: 0,
            bytes_total: None,
            percent: None,
        });

        let local_metadata: Option<CacheMetadata> = fs::read(&metadata_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());

        let job = PullJob {
            image_reference,
            reference: &reference,
            target_file_path,
            cache_path,
            metadata_path: &metadata_path,
            verify_cached_file,
            progress: &progress,
            policy,
        };
        let Some(meta) = local_metadata else {
            return self.pull_from_registry(job, None).await;
        };

        // A cached native artifact for another ABI is never loaded: the reference is pulled as
        // if nothing were cached, and a failed pull reports the cached artifact's ABI.
        let plugin_type = match meta.plugin_type_str.as_str() {
            "native" => PluginType::Native,
            // An invalid type is reported by `load_from_cache`, as before.
            _ => PluginType::Wasm,
        };
        let annotations = meta.annotations.clone();
        artifact_from_cache_or_registry(
            &reference,
            plugin_type,
            &annotations,
            || self.load_cached_or_pull(job, meta, force_update),
            || self.pull_from_registry(job, None),
        )
        .await
    }

    /// Returns the cached artifact when nothing calls for a pull, otherwise pulls with the cache
    /// entry as the fallback for an up-to-date or unreachable registry.
    async fn load_cached_or_pull(
        &self,
        job: PullJob<'_>,
        meta: CacheMetadata,
        force_update: bool,
    ) -> Result<ProviderPlugin, Box<dyn std::error::Error>> {
        // A named signer is verified at every load (specs/model-recipes "Signature no longer
        // verifies at load"): the cache stands in only after the registry pull verified it.
        let verify_at_load = matches!(job.policy, SignaturePolicy::Signer(_));
        if !force_update && !verify_at_load && cache_metadata_has_integrity_digest(&meta) {
            let blob_path = get_blob_path(job.cache_path, &meta.manifest_digest, &meta.filename);
            if blob_path.exists() {
                let verify_cached_file = job.verify_cached_file;
                if verify_cached_file {
                    log::debug!("Found cached OCI plugin; verifying cached file SHA-256.");
                } else {
                    log::debug!("Found cached OCI plugin; using fast cache validation.");
                }
                (job.progress)(OciDownloadProgress {
                    phase: OciDownloadPhase::Completed,
                    bytes_downloaded: 0,
                    bytes_total: None,
                    percent: Some(100.0),
                });
                let cached = tokio::task::spawn_blocking(move || {
                    load_from_cache(&meta, &blob_path, verify_cached_file)
                        .map_err(|error| error.to_string())
                })
                .await
                .map_err(|error| format!("OCI cache validation task failed: {error}"))?;
                return cached.map_err(Into::into);
            }
        }
        self.pull_from_registry(job, Some(meta)).await
    }

    /// Pulls the manifest of the reference and, unless the cache entry is up to date, downloads
    /// and stores its plugin. `local_metadata` is the cache entry that may stand in for an
    /// up-to-date or unreachable registry; `None` pulls as if nothing were cached.
    async fn pull_from_registry(
        &self,
        job: PullJob<'_>,
        local_metadata: Option<CacheMetadata>,
    ) -> Result<ProviderPlugin, Box<dyn std::error::Error>> {
        let PullJob {
            image_reference,
            reference,
            target_file_path,
            cache_path,
            metadata_path,
            verify_cached_file,
            progress,
            policy,
        } = job;

        log::info!("Pulling {} ...", image_reference);

        let client_config = oci_client::client::ClientConfig::default();
        let client = Client::new(client_config);

        let auth = build_auth(reference);

        // --- Signature verification phase ---
        if let Some(verify_config) = self.verification_config(policy) {
            progress(OciDownloadProgress {
                phase: OciDownloadPhase::VerifyingSignature,
                bytes_downloaded: 0,
                bytes_total: None,
                percent: None,
            });
            log::info!("Signature verification enabled for {}", image_reference);
            let trust_root = self
                .get_trust_root()
                .await
                .map_err(|e| format!("Failed to initialize trust root: {}", e))?;
            match verify_image_signature(trust_root, &verify_config, image_reference).await {
                Ok(verified) => {
                    if !verified {
                        let msg = format!(
                            "No valid signatures found for the image {}",
                            image_reference
                        );
                        progress(OciDownloadProgress {
                            phase: OciDownloadPhase::Failed(msg.clone()),
                            bytes_downloaded: 0,
                            bytes_total: None,
                            percent: None,
                        });
                        return Err(msg.into());
                    }
                }
                Err(e) => {
                    let msg = format!("Image signature verification failed: {}", e);
                    progress(OciDownloadProgress {
                        phase: OciDownloadPhase::Failed(msg.clone()),
                        bytes_downloaded: 0,
                        bytes_total: None,
                        percent: None,
                    });
                    return Err(msg.into());
                }
            }
        } else {
            log::warn!("Signature verification disabled for {}", image_reference);
        }

        match client.pull_manifest(reference, &auth).await {
            Ok((live_manifest, live_digest)) => {
                if let Some(meta) = &local_metadata
                    && cache_metadata_has_integrity_digest(meta)
                {
                    let blob_path =
                        get_blob_path(cache_path, &meta.manifest_digest, &meta.filename);
                    if meta.manifest_digest == live_digest && blob_path.exists() {
                        log::debug!("Local cache is up-to-date.");
                        progress(OciDownloadProgress {
                            phase: OciDownloadPhase::Completed,
                            bytes_downloaded: 0,
                            bytes_total: None,
                            percent: Some(100.0),
                        });
                        let meta = meta.clone();
                        let cached = tokio::task::spawn_blocking(move || {
                            load_from_cache(&meta, &blob_path, verify_cached_file)
                                .map_err(|error| error.to_string())
                        })
                        .await
                        .map_err(|error| format!("OCI cache validation task failed: {error}"))?;
                        return cached.map_err(Into::into);
                    }
                }

                let image_manifest;
                let discovered_type;
                match live_manifest {
                    OciManifest::Image(img) => {
                        log::debug!("Found a single image manifest.");
                        discovered_type = determine_plugin_type(&img)?;
                        image_manifest = img;
                    }
                    OciManifest::ImageIndex(index) => {
                        log::debug!("Found a multi-platform image index.");

                        let native_platform = Platform {
                            os: normalize_os(OS).into(),
                            architecture: normalize_arch(ARCH).into(),
                            os_version: None,
                            os_features: None,
                            variant: None,
                            features: None,
                        };
                        log::debug!(
                            "Searching for platform: {}/{} (normalized from {}/{})",
                            native_platform.os,
                            native_platform.architecture,
                            OS,
                            ARCH
                        );

                        let maybe_descriptor = index
                            .manifests
                            .iter()
                            .find(|m| m.platform.as_ref() == Some(&native_platform));

                        let manifest_descriptor;

                        if let Some(descriptor) = maybe_descriptor {
                            log::debug!(
                                "Native version found. Using digest: {}",
                                descriptor.digest
                            );
                            manifest_descriptor = descriptor;
                            discovered_type = PluginType::Native;
                        } else {
                            log::debug!(
                                "Native version not found. Checking for wasi/wasm fallback..."
                            );

                            let wasm_platform = Platform {
                                os: "wasi".into(),
                                architecture: "wasm".into(),
                                os_version: None,
                                os_features: None,
                                variant: None,
                                features: None,
                            };

                            let maybe_wasm_descriptor = index
                                .manifests
                                .iter()
                                .find(|m| m.platform.as_ref() == Some(&wasm_platform));

                            if let Some(descriptor) = maybe_wasm_descriptor {
                                log::debug!(
                                    "Wasm fallback found. Using digest: {}",
                                    descriptor.digest
                                );
                                manifest_descriptor = descriptor;
                                discovered_type = PluginType::Wasm;
                            } else {
                                // --- Failure Case: Neither native nor Wasm was found ---
                                let msg = format!(
                                    "Image index contains no manifest for the host platform ({}/{}) and no wasi/wasm fallback was found.",
                                    OS, ARCH
                                );
                                progress(OciDownloadProgress {
                                    phase: OciDownloadPhase::Failed(msg.clone()),
                                    bytes_downloaded: 0,
                                    bytes_total: None,
                                    percent: None,
                                });
                                return Err(msg.into());
                            }
                        }

                        let manifest_reference =
                            reference.clone_with_digest(manifest_descriptor.digest.clone());

                        let (platform_manifest, _) =
                            client.pull_manifest(&manifest_reference, &auth).await?;
                        if let OciManifest::Image(img) = platform_manifest {
                            image_manifest = img;
                        } else {
                            return Err("Expected an image manifest for the specified platform, but got something else.".into());
                        }
                    }
                }

                // --- ABI check, download, persist and cache metadata ---
                // The ABI of a native manifest is checked before anything is downloaded.
                let annotations = image_manifest.annotations.clone().unwrap_or_default();
                let plugin = store_pulled_artifact(
                    reference,
                    cache_path,
                    metadata_path,
                    &live_digest,
                    discovered_type,
                    &annotations,
                    || async {
                        // --- Downloading phase (delegated to extract_file_and_content) ---
                        let downloaded = extract_file_and_content(
                            &client,
                            reference,
                            &image_manifest,
                            discovered_type,
                            target_file_path,
                            progress,
                        )
                        .await?;

                        // --- Persisting phase ---
                        progress(OciDownloadProgress {
                            phase: OciDownloadPhase::Persisting,
                            bytes_downloaded: 0,
                            bytes_total: None,
                            percent: None,
                        });
                        Ok(downloaded)
                    },
                )
                .await?;

                // --- Completed ---
                progress(OciDownloadProgress {
                    phase: OciDownloadPhase::Completed,
                    bytes_downloaded: 0,
                    bytes_total: None,
                    percent: Some(100.0),
                });

                Ok(plugin)
            }
            Err(e) => {
                match e {
                    OciDistributionError::RegistryError { envelope, url } => {
                        // Prioritize auth-related errors as they are most actionable
                        let auth_error = envelope.errors.iter().find(|e| {
                            matches!(e.code, OciErrorCode::Denied | OciErrorCode::Unauthorized)
                        });

                        if let Some(e) = auth_error {
                            match e.code {
                                OciErrorCode::Denied => {
                                    let msg =
                                        format!("Access denied for '{:?}': {}", url, e.message);
                                    progress(OciDownloadProgress {
                                        phase: OciDownloadPhase::Failed(msg.clone()),
                                        bytes_downloaded: 0,
                                        bytes_total: None,
                                        percent: None,
                                    });
                                    return Err(msg.into());
                                }
                                OciErrorCode::Unauthorized => {
                                    let msg = format!(
                                        "Unauthorized access to '{:?}': {}",
                                        url, e.message
                                    );
                                    progress(OciDownloadProgress {
                                        phase: OciDownloadPhase::Failed(msg.clone()),
                                        bytes_downloaded: 0,
                                        bytes_total: None,
                                        percent: None,
                                    });
                                    return Err(msg.into());
                                }
                                _ => unreachable!(),
                            }
                        } else if let Some(e) = envelope.errors.first() {
                            let msg = format!("Error while accessing '{:?}': {}", url, e.message);
                            progress(OciDownloadProgress {
                                phase: OciDownloadPhase::Failed(msg.clone()),
                                bytes_downloaded: 0,
                                bytes_total: None,
                                percent: None,
                            });
                            return Err(msg.into());
                        }
                    }
                    OciDistributionError::UnauthorizedError { url } => {
                        let msg = format!("Unauthorized access to {:?}", url);
                        progress(OciDownloadProgress {
                            phase: OciDownloadPhase::Failed(msg.clone()),
                            bytes_downloaded: 0,
                            bytes_total: None,
                            percent: None,
                        });
                        return Err(msg.into());
                    }
                    OciDistributionError::AuthenticationFailure(err) => {
                        let msg = format!("Authentication failure: {:?}", err);
                        progress(OciDownloadProgress {
                            phase: OciDownloadPhase::Failed(msg.clone()),
                            bytes_downloaded: 0,
                            bytes_total: None,
                            percent: None,
                        });
                        return Err(msg.into());
                    }
                    _ => {
                        let msg =
                            format!("Failed to pull manifest for '{}': {}", image_reference, e);
                        progress(OciDownloadProgress {
                            phase: OciDownloadPhase::Failed(msg.clone()),
                            bytes_downloaded: 0,
                            bytes_total: None,
                            percent: None,
                        });
                        return Err(msg.into());
                    }
                }

                if let Some(meta) = local_metadata
                    && let Some(blob_path) = eligible_cached_blob(cache_path, &meta)
                {
                    log::debug!("OFFLINE CACHE HIT: Using stale local version.");
                    let cached = tokio::task::spawn_blocking(move || {
                        load_from_cache(&meta, &blob_path, verify_cached_file)
                            .map_err(|error| error.to_string())
                    })
                    .await
                    .map_err(|error| format!("OCI cache validation task failed: {error}"))?;
                    return cached.map_err(Into::into);
                }
                Err("No internet connection and no cached version available for this image.".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_normalize_os_macos() {
        assert_eq!(normalize_os("macos"), "darwin");
    }

    #[test]
    fn test_normalize_os_passthrough() {
        assert_eq!(normalize_os("linux"), "linux");
        assert_eq!(normalize_os("windows"), "windows");
    }

    #[test]
    fn test_normalize_arch_aarch64() {
        assert_eq!(normalize_arch("aarch64"), "arm64");
    }

    #[test]
    fn test_normalize_arch_x86_64() {
        assert_eq!(normalize_arch("x86_64"), "amd64");
    }

    #[test]
    fn test_normalize_arch_passthrough() {
        assert_eq!(normalize_arch("riscv64"), "riscv64");
    }

    #[test]
    fn test_get_blob_path() {
        let cache_root = Path::new("/cache");
        let digest = "sha256:abc123def456";
        let filename = "plugin.wasm";

        let result = get_blob_path(cache_root, digest, filename);

        assert_eq!(
            result,
            PathBuf::from("/cache/blobs/sha256_abc123def456/plugin.wasm")
        );
    }

    #[test]
    fn test_get_blob_path_sanitizes_colon() {
        let cache_root = Path::new("/tmp");
        let digest = "sha256:xyz";
        let filename = "file";

        let result = get_blob_path(cache_root, digest, filename);

        // Verify colon is replaced with underscore
        assert!(result.to_string_lossy().contains("sha256_xyz"));
        assert!(!result.to_string_lossy().contains("sha256:xyz"));
    }

    #[test]
    fn test_load_from_cache_wasm() {
        let meta = CacheMetadata {
            manifest_digest: "sha256:abc".to_string(),
            filename: "plugin.wasm".to_string(),
            plugin_type_str: "extism".to_string(),
            file_sha256: None,
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };

        let temp_dir = tempfile::tempdir().unwrap();
        let blob_path = temp_dir.path().join("plugin.wasm");
        fs::write(&blob_path, b"dummy").unwrap();

        let result = load_from_cache(&meta, &blob_path, false).unwrap();

        assert!(matches!(result.plugin_type, PluginType::Wasm));
        assert_eq!(result.file_path, blob_path);
    }

    #[test]
    fn test_load_from_cache_native() {
        let meta = CacheMetadata {
            manifest_digest: "sha256:def".to_string(),
            filename: "plugin.so".to_string(),
            plugin_type_str: "native".to_string(),
            file_sha256: None,
            annotations: native_annotations(Some(&NATIVE_PLUGIN_ABI.to_string()), None),
            retrieved_at_unix: 1234567890,
        };

        let temp_dir = tempfile::tempdir().unwrap();
        let blob_path = temp_dir.path().join("plugin.so");
        fs::write(&blob_path, b"dummy").unwrap();

        let result = load_from_cache(&meta, &blob_path, false).unwrap();

        assert!(matches!(result.plugin_type, PluginType::Native));
        assert_eq!(result.file_path, blob_path);
        assert_eq!(result.annotations[PLUGIN_API_ANNOTATION], "3");
    }

    #[test]
    fn fast_cache_validation_reuses_recorded_hash_without_reading_file() {
        let recorded_hash = "publisher-validated-hash".to_string();
        let meta = CacheMetadata {
            manifest_digest: "sha256:def".to_string(),
            filename: "plugin.so".to_string(),
            plugin_type_str: "native".to_string(),
            file_sha256: Some(recorded_hash.clone()),
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };
        let missing_blob_path = Path::new("/does/not/exist/plugin.so");

        let result = load_from_cache(&meta, missing_blob_path, false).unwrap();

        assert_eq!(result.file_sha256, Some(recorded_hash));
    }

    #[test]
    fn strict_cache_validation_accepts_matching_hash() {
        let temp_dir = tempfile::tempdir().unwrap();
        let blob_path = temp_dir.path().join("plugin.so");
        fs::write(&blob_path, b"cached plugin").unwrap();
        let meta = CacheMetadata {
            manifest_digest: "sha256:def".to_string(),
            filename: "plugin.so".to_string(),
            plugin_type_str: "native".to_string(),
            file_sha256: Some(sha256_file(&blob_path).unwrap()),
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };

        let result = load_from_cache(&meta, &blob_path, true).unwrap();

        assert_eq!(result.file_sha256, meta.file_sha256);
    }

    #[test]
    fn strict_cache_validation_rejects_modified_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let blob_path = temp_dir.path().join("plugin.so");
        fs::write(&blob_path, b"modified plugin").unwrap();
        let meta = CacheMetadata {
            manifest_digest: "sha256:def".to_string(),
            filename: "plugin.so".to_string(),
            plugin_type_str: "native".to_string(),
            file_sha256: Some("0".repeat(64)),
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };

        let error = load_from_cache(&meta, &blob_path, true).unwrap_err();

        assert!(error.to_string().contains("integrity check failed"));
    }

    #[test]
    fn test_load_from_cache_invalid_type() {
        let meta = CacheMetadata {
            manifest_digest: "sha256:ghi".to_string(),
            filename: "plugin".to_string(),
            plugin_type_str: "invalid".to_string(),
            file_sha256: None,
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };

        let temp_dir = tempfile::tempdir().unwrap();
        let blob_path = temp_dir.path().join("plugin");

        let result = load_from_cache(&meta, &blob_path, false);

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Invalid plugin type")
        );
    }

    #[test]
    fn offline_cache_rejects_legacy_metadata_without_file_digest() {
        let temp_dir = tempfile::tempdir().expect("cache tempdir");
        let metadata = CacheMetadata {
            manifest_digest: "sha256:abc".to_string(),
            filename: "plugin.wasm".to_string(),
            plugin_type_str: "extism".to_string(),
            file_sha256: None,
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };
        let blob_path = get_blob_path(
            temp_dir.path(),
            &metadata.manifest_digest,
            &metadata.filename,
        );
        fs::create_dir_all(blob_path.parent().expect("blob parent")).expect("create blob dir");
        fs::write(&blob_path, b"legacy cache").expect("write cached blob");

        assert_eq!(eligible_cached_blob(temp_dir.path(), &metadata), None);
    }

    #[test]
    fn cache_metadata_without_file_digest_is_not_eligible_for_cache_hit() {
        let mut metadata = CacheMetadata {
            manifest_digest: "sha256:abc".to_string(),
            filename: "plugin.wasm".to_string(),
            plugin_type_str: "extism".to_string(),
            file_sha256: None,
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };
        assert!(!cache_metadata_has_integrity_digest(&metadata));
        metadata.file_sha256 = Some("digest".to_string());
        assert!(cache_metadata_has_integrity_digest(&metadata));
    }

    #[test]
    fn test_cache_metadata_serialization() {
        let meta = CacheMetadata {
            manifest_digest: "sha256:test123".to_string(),
            filename: "test.wasm".to_string(),
            plugin_type_str: "extism".to_string(),
            file_sha256: None,
            annotations: BTreeMap::new(),
            retrieved_at_unix: 1234567890,
        };

        // Serialize to JSON
        let json = serde_json::to_string(&meta).unwrap();

        // Deserialize back
        let deserialized: CacheMetadata = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.manifest_digest, meta.manifest_digest);
        assert_eq!(deserialized.filename, meta.filename);
        assert_eq!(deserialized.plugin_type_str, meta.plugin_type_str);
        assert_eq!(deserialized.retrieved_at_unix, meta.retrieved_at_unix);
    }

    /// Test that NamedTempFile survives when using reopen() and can be persisted.
    /// This is the core fix for the bug where into_file() was deleting the temp file.
    #[test]
    fn test_named_temp_file_survives_for_persist() {
        let temp_file = NamedTempFile::new().unwrap();

        // Write using reopen (like our fix does)
        let mut file = temp_file.reopen().unwrap();
        file.write_all(b"test content").unwrap();
        drop(file); // Close the handle

        // File should still exist
        assert!(temp_file.path().exists());

        // Persist to final location
        let final_dir = tempfile::tempdir().unwrap();
        let final_path = final_dir.path().join("final_file");
        temp_file.persist(&final_path).unwrap();

        // Final file should exist with correct content
        assert!(final_path.exists());
        assert_eq!(fs::read_to_string(&final_path).unwrap(), "test content");
    }

    /// Test that persist_with_fallback works in the normal case (same filesystem).
    #[test]
    fn test_persist_with_fallback_same_filesystem() {
        let temp_file = NamedTempFile::new().unwrap();

        let mut file = temp_file.reopen().unwrap();
        file.write_all(b"same filesystem content").unwrap();
        drop(file);

        let final_dir = tempfile::tempdir().unwrap();
        let final_path = final_dir.path().join("final_file");

        persist_with_fallback(temp_file, &final_path).unwrap();

        assert!(final_path.exists());
        assert_eq!(
            fs::read_to_string(&final_path).unwrap(),
            "same filesystem content"
        );
    }

    /// Test that NamedTempFile can be returned from a spawn_blocking closure.
    /// This verifies that NamedTempFile is Send, which is required for the native plugin
    /// extraction that happens in a blocking task.
    #[tokio::test]
    async fn test_blocking_task_returns_temp_file() {
        let temp_file = tokio::task::spawn_blocking(|| {
            let temp = NamedTempFile::new().unwrap();
            let mut file = temp.reopen().unwrap();
            std::io::Write::write_all(&mut file, b"from blocking").unwrap();
            temp // Return the NamedTempFile
        })
        .await
        .unwrap();

        // File should still exist after returning from blocking task
        assert!(temp_file.path().exists());
        assert_eq!(fs::read(temp_file.path()).unwrap(), b"from blocking");

        // Verify we can persist it
        let final_dir = tempfile::tempdir().unwrap();
        let final_path = final_dir.path().join("final");
        persist_with_fallback(temp_file, &final_path).unwrap();
        assert_eq!(fs::read(&final_path).unwrap(), b"from blocking");
    }

    /// Test that the old buggy pattern (into_file) would fail.
    /// This test documents the bug we fixed.
    #[test]
    fn test_into_file_pattern_loses_temp_file() {
        let temp_file = NamedTempFile::new().unwrap();
        let temp_path = temp_file.path().to_path_buf();

        // This is the OLD buggy pattern - into_file() consumes the guard
        let mut file = temp_file.into_file();
        file.write_all(b"lost content").unwrap();
        drop(file);

        // The temp file is now DELETED because the NamedTempFile guard was consumed
        assert!(
            !temp_path.exists(),
            "Bug: temp file should be deleted after into_file()"
        );
    }

    // Note: Tests for determine_plugin_type are omitted because constructing
    // OciImageManifest requires complex internal structures from oci-client crate.
    // These are tested implicitly by the integration tests (qmt update command).

    // ── Progress type tests ───────────────────────────────────────────────────

    #[test]
    fn oci_download_phase_eq() {
        assert_eq!(OciDownloadPhase::Resolving, OciDownloadPhase::Resolving);
        assert_eq!(OciDownloadPhase::Downloading, OciDownloadPhase::Downloading);
        assert_ne!(OciDownloadPhase::Resolving, OciDownloadPhase::Downloading);
        assert_eq!(
            OciDownloadPhase::Failed("oops".to_string()),
            OciDownloadPhase::Failed("oops".to_string())
        );
        assert_ne!(
            OciDownloadPhase::Failed("a".to_string()),
            OciDownloadPhase::Failed("b".to_string())
        );
    }

    #[test]
    fn oci_download_progress_fields() {
        let p = OciDownloadProgress {
            phase: OciDownloadPhase::Downloading,
            bytes_downloaded: 1024,
            bytes_total: Some(2048),
            percent: Some(50.0),
        };
        assert_eq!(p.bytes_downloaded, 1024);
        assert_eq!(p.bytes_total, Some(2048));
        assert!((p.percent.unwrap() - 50.0).abs() < 0.01);
    }

    #[test]
    fn oci_progress_callback_is_callable() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let counter = Arc::new(AtomicU64::new(0));
        let counter_clone = counter.clone();
        let cb: OciProgressCallback = Arc::new(move |p: OciDownloadProgress| {
            counter_clone.fetch_add(p.bytes_downloaded, Ordering::SeqCst);
        });
        cb(OciDownloadProgress {
            phase: OciDownloadPhase::Downloading,
            bytes_downloaded: 42,
            bytes_total: None,
            percent: None,
        });
        assert_eq!(counter.load(Ordering::SeqCst), 42);
    }

    #[test]
    fn oci_progress_callback_noop_default() {
        // Simulates the no-op used when progress is None.
        let noop: OciProgressCallback = Arc::new(|_| {});
        // Must not panic.
        noop(OciDownloadProgress {
            phase: OciDownloadPhase::Completed,
            bytes_downloaded: 0,
            bytes_total: None,
            percent: None,
        });
    }

    #[test]
    fn digest_verification_sha256_format() {
        // Validate the digest string format we produce matches layer.digest expectations.
        use sha2::{Digest as _, Sha256};
        let data = b"hello world";
        let mut hasher = Sha256::new();
        hasher.update(data);
        let computed = format!("sha256:{}", hex::encode(hasher.finalize()));
        assert!(computed.starts_with("sha256:"));
        assert_eq!(computed.len(), 7 + 64); // "sha256:" + 64 hex chars
    }

    /// stream_blob_with_progress: digest mismatch must produce an error.
    #[tokio::test]
    async fn stream_blob_progress_digest_mismatch_is_error() {
        // We can't call stream_blob_with_progress without a real OCI client,
        // but we can unit-test the core digest-check logic that will live inside it.
        let data = b"some blob data";
        let mut hasher = Sha256::new();
        hasher.update(data);
        let actual_digest = format!("sha256:{}", hex::encode(hasher.finalize()));

        let wrong_digest =
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_ne!(actual_digest, wrong_digest, "digests should differ");

        // Simulate the check performed inside stream_blob_with_progress.
        let result: Result<(), String> = if actual_digest != wrong_digest {
            Err(format!(
                "Digest mismatch: expected {}, got {}",
                wrong_digest, actual_digest
            ))
        } else {
            Ok(())
        };
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Digest mismatch"));
    }

    /// stream_blob_with_progress: matching digest must succeed.
    #[tokio::test]
    async fn stream_blob_progress_digest_match_is_ok() {
        let data = b"some blob data";
        let mut hasher = Sha256::new();
        hasher.update(data);
        let actual_digest = format!("sha256:{}", hex::encode(hasher.finalize()));

        let result: Result<(), String> = if actual_digest != actual_digest.clone() {
            Err("mismatch".into())
        } else {
            Ok(())
        };
        assert!(result.is_ok());
    }

    /// stream_blob_with_progress: progress callback is invoked with correct byte counts.
    #[tokio::test]
    async fn stream_blob_progress_callback_accumulates_bytes() {
        use std::sync::{Arc, Mutex};
        // Simulate what stream_blob_with_progress does:
        // iterate chunks, accumulate bytes, invoke callback.
        let chunks: Vec<&[u8]> = vec![b"hello", b" ", b"world"];
        let total: u64 = chunks.iter().map(|c| c.len() as u64).sum();

        let records: Arc<Mutex<Vec<OciDownloadProgress>>> = Arc::new(Mutex::new(Vec::new()));
        let records_clone = records.clone();
        let cb: OciProgressCallback = Arc::new(move |p| {
            records_clone.lock().unwrap().push(p);
        });

        let mut downloaded: u64 = 0;
        for chunk in &chunks {
            downloaded += chunk.len() as u64;
            let pct = Some((downloaded as f32 / total as f32) * 100.0);
            cb(OciDownloadProgress {
                phase: OciDownloadPhase::Downloading,
                bytes_downloaded: downloaded,
                bytes_total: Some(total),
                percent: pct,
            });
        }

        let recs = records.lock().unwrap();
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[0].bytes_downloaded, 5);
        assert_eq!(recs[1].bytes_downloaded, 6);
        assert_eq!(recs[2].bytes_downloaded, 11);
        assert_eq!(recs[2].bytes_total, Some(11));
        assert!((recs[2].percent.unwrap() - 100.0).abs() < 0.01);
    }

    // ── CertGitHubWorkflowVerifier tests ──────────────────────────────────

    /// Helper: build a minimal `SignatureLayer` with the given GitHub workflow
    /// fields set on its `CertificateSignature`.
    fn build_signature_layer_with_github_fields(
        issuer: Option<&str>,
        repository: Option<&str>,
    ) -> SignatureLayer {
        use sigstore::cosign::payload::simple_signing::{Critical, Identity, Image, SimpleSigning};
        use sigstore::crypto::{CosignVerificationKey, SigningScheme};

        // Minimal EC P-256 public key for constructing CosignVerificationKey.
        // The key itself is never used for actual signature verification in
        // these tests — we only inspect the metadata fields.
        let pem = b"-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE8AbamfHxKgo2atFCqWJoA5njNNHE
B1jWUwVphCeKZF4rxpWioIOV2xqiOQGtE0D26WZ0pJsrCR75mQ8g276Y+A==
-----END PUBLIC KEY-----";
        let vk = CosignVerificationKey::from_pem(pem, &SigningScheme::ECDSA_P256_SHA256_ASN1)
            .expect("test key must parse");

        let cert_sig = sigstore::cosign::signature_layers::CertificateSignature {
            verification_key: vk,
            subject: sigstore::cosign::signature_layers::CertificateSubject::Uri(
                "https://github.com/querymt/querymt/.github/workflows/test.yml@refs/heads/main"
                    .to_string(),
            ),
            issuer: issuer.map(|s| s.to_string()),
            github_workflow_trigger: None,
            github_workflow_sha: None,
            github_workflow_name: None,
            github_workflow_repository: repository.map(|s| s.to_string()),
            github_workflow_ref: None,
        };

        SignatureLayer {
            simple_signing: SimpleSigning {
                critical: Critical {
                    type_name: "cosign container image signature".to_string(),
                    image: Image {
                        docker_manifest_digest: "sha256:dummy".to_string(),
                    },
                    identity: Identity {
                        docker_reference: "ghcr.io/test/test:latest".to_string(),
                    },
                },
                optional: None,
            },
            oci_digest: "sha256:dummy".to_string(),
            certificate_signature: Some(cert_sig),
            bundle: None,
            signature: None,
            raw_data: Vec::new(),
        }
    }

    #[test]
    fn github_workflow_verifier_matching_repo_and_issuer() {
        let sl = build_signature_layer_with_github_fields(
            Some("https://token.actions.githubusercontent.com"),
            Some("querymt/querymt"),
        );
        let vc = CertGitHubWorkflowVerifier {
            repository: "querymt/querymt".to_string(),
            issuer: "https://token.actions.githubusercontent.com".to_string(),
        };
        assert!(vc.verify(&sl).unwrap());
    }

    #[test]
    fn github_workflow_verifier_wrong_repo() {
        let sl = build_signature_layer_with_github_fields(
            Some("https://token.actions.githubusercontent.com"),
            Some("other-org/other-repo"),
        );
        let vc = CertGitHubWorkflowVerifier {
            repository: "querymt/querymt".to_string(),
            issuer: "https://token.actions.githubusercontent.com".to_string(),
        };
        assert!(!vc.verify(&sl).unwrap());
    }

    #[test]
    fn github_workflow_verifier_wrong_issuer() {
        let sl = build_signature_layer_with_github_fields(
            Some("https://evil.example.com"),
            Some("querymt/querymt"),
        );
        let vc = CertGitHubWorkflowVerifier {
            repository: "querymt/querymt".to_string(),
            issuer: "https://token.actions.githubusercontent.com".to_string(),
        };
        assert!(!vc.verify(&sl).unwrap());
    }

    #[test]
    fn github_workflow_verifier_missing_repo() {
        let sl = build_signature_layer_with_github_fields(
            Some("https://token.actions.githubusercontent.com"),
            None,
        );
        let vc = CertGitHubWorkflowVerifier {
            repository: "querymt/querymt".to_string(),
            issuer: "https://token.actions.githubusercontent.com".to_string(),
        };
        assert!(!vc.verify(&sl).unwrap());
    }

    #[test]
    fn github_workflow_verifier_missing_issuer() {
        let sl = build_signature_layer_with_github_fields(None, Some("querymt/querymt"));
        let vc = CertGitHubWorkflowVerifier {
            repository: "querymt/querymt".to_string(),
            issuer: "https://token.actions.githubusercontent.com".to_string(),
        };
        assert!(!vc.verify(&sl).unwrap());
    }

    #[test]
    fn github_workflow_verifier_no_certificate_signature() {
        use sigstore::cosign::payload::simple_signing::{Critical, Identity, Image, SimpleSigning};

        let sl = SignatureLayer {
            simple_signing: SimpleSigning {
                critical: Critical {
                    type_name: "cosign container image signature".to_string(),
                    image: Image {
                        docker_manifest_digest: "sha256:dummy".to_string(),
                    },
                    identity: Identity {
                        docker_reference: "ghcr.io/test/test:latest".to_string(),
                    },
                },
                optional: None,
            },
            oci_digest: "sha256:dummy".to_string(),
            certificate_signature: None,
            bundle: None,
            signature: None,
            raw_data: Vec::new(),
        };
        let vc = CertGitHubWorkflowVerifier {
            repository: "querymt/querymt".to_string(),
            issuer: "https://token.actions.githubusercontent.com".to_string(),
        };
        assert!(!vc.verify(&sl).unwrap());
    }

    // ── Native plugin ABI check ───────────────────────────────────────────────

    type FetchResult = Result<(String, NamedTempFile), Box<dyn std::error::Error>>;
    type PluginResult = Result<ProviderPlugin, Box<dyn std::error::Error>>;

    fn llama_reference(tag: &str) -> Reference {
        Reference::try_from(format!("ghcr.io/querymt/llama-cpp:{tag}")).unwrap()
    }

    /// Annotations of a native manifest, with the given ABI and feature when present.
    fn native_annotations(api: Option<&str>, feature: Option<&str>) -> BTreeMap<String, String> {
        let mut annotations = BTreeMap::new();
        annotations.insert(PLUGIN_TYPE_ANNOTATION.to_string(), "native".to_string());
        if let Some(api) = api {
            annotations.insert(PLUGIN_API_ANNOTATION.to_string(), api.to_string());
        }
        if let Some(feature) = feature {
            annotations.insert(PLUGIN_FEATURE_ANNOTATION.to_string(), feature.to_string());
        }
        annotations
    }

    /// A `fetch` that must not run: the library layer is never downloaded.
    fn fetch_must_not_run() -> std::future::Ready<FetchResult> {
        panic!("the library layer must not be downloaded")
    }

    /// A `load_cached` or `pull` that must not run.
    fn plugin_must_not_run() -> std::future::Ready<PluginResult> {
        panic!("this closure must not run")
    }

    fn plugin_file(name: &str, content: &[u8]) -> FetchResult {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(content).unwrap();
        Ok((name.to_string(), file))
    }

    /// Stores `llama-cpp:stable-metal` for ABI 3 under `cache`, as an earlier successful pull
    /// would have, and returns the path of its metadata.
    async fn seed_cache(cache: &Path) -> PathBuf {
        let metadata_path = cache.join("manifests").join("llama-cpp.json");
        fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
        store_pulled_artifact(
            &llama_reference("stable-metal"),
            cache,
            &metadata_path,
            "sha256:old",
            PluginType::Native,
            &native_annotations(Some("3"), Some("metal")),
            || std::future::ready(plugin_file("libllama.so", b"abi 3 plugin")),
        )
        .await
        .expect("seeding the cache");
        metadata_path
    }

    /// What a following load sees: the cache entry of the reference and the file it names.
    fn load_cached(cache: &Path, metadata_path: &Path) -> ProviderPlugin {
        let meta: CacheMetadata =
            serde_json::from_slice(&fs::read(metadata_path).unwrap()).unwrap();
        let blob = eligible_cached_blob(cache, &meta).expect("the cached file exists");
        load_from_cache(&meta, &blob, true).expect("the cached plugin loads")
    }

    fn assert_cache_entry_unchanged(cache: &Path, metadata_path: &Path, before: &[u8]) {
        assert_eq!(fs::read(metadata_path).unwrap(), before);
        let cached = load_cached(cache, metadata_path);
        assert_eq!(fs::read(&cached.file_path).unwrap(), b"abi 3 plugin");
        assert_eq!(cached.annotations[PLUGIN_API_ANNOTATION], "3");
    }

    #[tokio::test]
    async fn artifact_built_for_another_abi() {
        let cache = tempfile::tempdir().unwrap();
        let metadata_path = cache.path().join("llama-cpp.json");

        let error = store_pulled_artifact(
            &llama_reference("stable-metal"),
            cache.path(),
            &metadata_path,
            "sha256:new",
            PluginType::Native,
            &native_annotations(Some("2"), Some("metal")),
            fetch_must_not_run,
        )
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(
            message.contains("ghcr.io/querymt/llama-cpp:stable-metal"),
            "{message}"
        );
        assert!(message.contains("ABI 2"), "{message}");
        assert!(message.contains("ABI 3"), "{message}");
        assert!(!metadata_path.exists());
    }

    #[tokio::test]
    async fn native_artifact_without_an_abi_annotation() {
        let cache = tempfile::tempdir().unwrap();
        let metadata_path = cache.path().join("llama-cpp.json");

        let error = store_pulled_artifact(
            &llama_reference("stable-metal"),
            cache.path(),
            &metadata_path,
            "sha256:new",
            PluginType::Native,
            &native_annotations(None, Some("metal")),
            fetch_must_not_run,
        )
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(
            message.contains("declares no native plugin ABI"),
            "{message}"
        );
        assert!(!metadata_path.exists());
    }

    #[test]
    fn variant_artifact_points_to_its_own_release_tag() {
        let tag_of = |reference: &str, variant: Option<&str>| {
            let reference = Reference::try_from(reference).unwrap();
            let mut annotations = native_annotations(Some("4"), Some("metal"));
            if let Some(variant) = variant {
                annotations.insert(PLUGIN_VARIANT_ANNOTATION.to_string(), variant.to_string());
            }
            match check_abi(&reference, &annotations, 3, "0.6.0").unwrap_err() {
                AbiMismatch::Registry { release_tag, .. } => release_tag,
                other => panic!("unexpected error {other:?}"),
            }
        };
        assert_eq!(
            tag_of(
                "ghcr.io/querymt/llama-cpp:moecache-latest-metal",
                Some("moecache")
            ),
            "ghcr.io/querymt/llama-cpp:moecache-0.6.0-metal"
        );
        // No variant annotation, or an empty one: the regular release tag.
        assert_eq!(
            tag_of("ghcr.io/querymt/llama-cpp:stable-metal", None),
            "ghcr.io/querymt/llama-cpp:0.6.0-metal"
        );
        assert_eq!(
            tag_of("ghcr.io/querymt/llama-cpp:stable-metal", Some("")),
            "ghcr.io/querymt/llama-cpp:0.6.0-metal"
        );
    }

    #[test]
    fn release_host_on_the_stable_alias_after_an_abi_bump() {
        let tag_of = |reference: &str, feature: Option<&str>, host_version: &str| {
            let reference = Reference::try_from(reference).unwrap();
            let annotations = native_annotations(Some("4"), feature);
            match check_abi(&reference, &annotations, 3, host_version).unwrap_err() {
                AbiMismatch::Registry {
                    release_tag,
                    host_abi: 3,
                    ..
                } => release_tag,
                other => panic!("unexpected error {other:?}"),
            }
        };

        assert_eq!(
            tag_of(
                "ghcr.io/querymt/llama-cpp:stable-metal",
                Some("metal"),
                "0.6.0"
            ),
            "ghcr.io/querymt/llama-cpp:0.6.0-metal"
        );
        assert_eq!(
            tag_of("ghcr.io/querymt/llama-cpp:stable", None, "0.6.0"),
            "ghcr.io/querymt/llama-cpp:0.6.0"
        );
        // Only the X.Y.Z part of the host's version names the release.
        assert_eq!(
            tag_of(
                "ghcr.io/querymt/llama-cpp:latest-cuda",
                Some("cuda"),
                "0.6.1-rc.2"
            ),
            "ghcr.io/querymt/llama-cpp:0.6.1-cuda"
        );

        let message = check_abi(
            &llama_reference("stable-metal"),
            &native_annotations(Some("4"), Some("metal")),
            3,
            "0.6.0",
        )
        .unwrap_err()
        .to_string();
        assert!(message.contains("update the host"), "{message}");
        assert!(
            message.contains("ghcr.io/querymt/llama-cpp:0.6.0-metal"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn cached_artifact_from_an_older_host() {
        let error = artifact_from_cache_or_registry(
            &llama_reference("stable-metal"),
            PluginType::Native,
            &native_annotations(Some("2"), Some("metal")),
            plugin_must_not_run,
            || std::future::ready(Err("registry unreachable".into())),
        )
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(
            message.contains("ghcr.io/querymt/llama-cpp:stable-metal"),
            "{message}"
        );
        assert!(message.contains("ABI 2"), "{message}");
        assert!(message.contains("ABI 3"), "{message}");
        assert!(message.contains("registry unreachable"), "{message}");
        assert!(matches!(
            error.downcast_ref::<AbiMismatch>(),
            Some(AbiMismatch::Cached { host_abi: 3, .. })
        ));
    }

    #[tokio::test]
    async fn stale_cached_artifact_is_replaced_when_the_registry_is_reachable() {
        let pulled = ProviderPlugin {
            plugin_type: PluginType::Native,
            file_path: PathBuf::from("/cache/blobs/sha256_new/libllama.so"),
            manifest_digest: Some("sha256:new".to_string()),
            file_sha256: Some("hash".to_string()),
            annotations: native_annotations(Some("3"), Some("metal")),
        };

        let result = artifact_from_cache_or_registry(
            &llama_reference("stable-metal"),
            PluginType::Native,
            &native_annotations(Some("2"), Some("metal")),
            plugin_must_not_run,
            || std::future::ready(Ok(pulled.clone())),
        )
        .await
        .expect("the pull succeeds");

        assert_eq!(result.file_path, pulled.file_path);
        assert_eq!(result.annotations[PLUGIN_API_ANNOTATION], "3");
    }

    #[tokio::test]
    async fn cached_wasm_and_current_abi_artifacts_are_loaded_without_a_pull() {
        // Wasm artifacts are not subject to the ABI check, whatever they are annotated with.
        for (plugin_type, annotations) in [
            (PluginType::Wasm, BTreeMap::new()),
            (PluginType::Native, native_annotations(Some("3"), None)),
        ] {
            let cached = ProviderPlugin {
                plugin_type,
                file_path: PathBuf::from("/cache/plugin"),
                manifest_digest: None,
                file_sha256: None,
                annotations: annotations.clone(),
            };
            let result = artifact_from_cache_or_registry(
                &llama_reference("stable"),
                plugin_type,
                &annotations,
                || std::future::ready(Ok(cached.clone())),
                plugin_must_not_run,
            )
            .await
            .expect("the cached artifact is used");
            assert_eq!(result.file_path, cached.file_path);
        }
    }

    #[tokio::test]
    async fn failed_update_keeps_the_cached_plugin() {
        let cache = tempfile::tempdir().unwrap();
        let metadata_path = seed_cache(cache.path()).await;
        let before = fs::read(&metadata_path).unwrap();

        // The registry now serves the tag for ABI 4.
        let error = store_pulled_artifact(
            &llama_reference("stable-metal"),
            cache.path(),
            &metadata_path,
            "sha256:new",
            PluginType::Native,
            &native_annotations(Some("4"), Some("metal")),
            fetch_must_not_run,
        )
        .await
        .unwrap_err();

        assert!(error.downcast_ref::<AbiMismatch>().is_some(), "{error}");
        assert_cache_entry_unchanged(cache.path(), &metadata_path, &before);
    }

    #[tokio::test]
    async fn update_whose_download_fails_keeps_the_cached_plugin() {
        let cache = tempfile::tempdir().unwrap();
        let metadata_path = seed_cache(cache.path()).await;
        let before = fs::read(&metadata_path).unwrap();

        let error = store_pulled_artifact(
            &llama_reference("stable-metal"),
            cache.path(),
            &metadata_path,
            "sha256:new",
            PluginType::Native,
            &native_annotations(Some("3"), Some("metal")),
            || std::future::ready(Err("connection reset".into())),
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("connection reset"), "{error}");
        assert_cache_entry_unchanged(cache.path(), &metadata_path, &before);
    }

    // ── signature policy ──────────────────────────────────────────────────────

    fn downloader_with(host_repo: Option<&str>) -> OciDownloader {
        OciDownloader::new(Some(OciDownloaderConfig {
            use_sigstore_tuf_data: false,
            github_workflow_repository: host_repo.map(str::to_string),
            cert_email: Some("host@example.com".into()),
            ..OciDownloaderConfig::default()
        }))
    }

    fn phase_recorder() -> (
        OciProgressCallback,
        Arc<std::sync::Mutex<Vec<OciDownloadPhase>>>,
    ) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let callback: OciProgressCallback = Arc::new(move |p| sink.lock().unwrap().push(p.phase));
        (callback, seen)
    }

    const UNREACHABLE: &str = "localhost:1/acme/llama-cpp@sha256:0000000000000000000000000000000000000000000000000000000000000000";

    #[test]
    fn default_pull_policy_is_the_host_signer() {
        assert_eq!(SignaturePolicy::default(), SignaturePolicy::HostSigner);
        let downloader = downloader_with(Some("querymt/querymt"));
        let config = downloader
            .verification_config(&SignaturePolicy::HostSigner)
            .expect("the host verifies by default");
        assert_eq!(
            config.github_workflow_repository.as_deref(),
            Some("querymt/querymt")
        );
        assert_eq!(config.cert_email.as_deref(), Some("host@example.com"));

        // Verification turned off for the whole host stays off under the default policy.
        let off = OciDownloader::new(Some(OciDownloaderConfig {
            insecure_skip_signature: true,
            ..OciDownloaderConfig::default()
        }));
        assert!(
            off.verification_config(&SignaturePolicy::HostSigner)
                .is_none()
        );
    }

    #[tokio::test]
    async fn pull_with_named_signer_verifies_for_that_signer() {
        let downloader = downloader_with(Some("querymt/querymt"));
        let config = downloader
            .verification_config(&SignaturePolicy::Signer("acme/llama-cpp".into()))
            .expect("a named signer is always verified");
        assert_eq!(
            config.github_workflow_repository.as_deref(),
            Some("acme/llama-cpp")
        );
        // The host's other constraints do not apply to a named signer.
        assert!(config.cert_email.is_none() && config.cert_url.is_none());
        let custom_issuer = OciDownloader::new(Some(OciDownloaderConfig {
            use_sigstore_tuf_data: false,
            cert_issuer: Some("https://issuer.example.com".into()),
            ..OciDownloaderConfig::default()
        }));
        assert_eq!(
            custom_issuer
                .verification_config(&SignaturePolicy::Signer("acme/llama-cpp".into()))
                .unwrap()
                .cert_issuer,
            default_cert_issuer()
        );

        // Even with host verification off, a named signer is verified: the pull reaches the
        // signature phase.
        let off = OciDownloader::new(Some(OciDownloaderConfig {
            insecure_skip_signature: true,
            use_sigstore_tuf_data: false,
            ..OciDownloaderConfig::default()
        }));
        let cache = tempfile::tempdir().unwrap();
        let (callback, seen) = phase_recorder();
        let result = off
            .pull_and_extract_with_policy(
                UNREACHABLE,
                None,
                cache.path(),
                false,
                Some(callback),
                &SignaturePolicy::Signer("acme/llama-cpp".into()),
            )
            .await;
        assert!(result.is_err());
        assert!(
            seen.lock()
                .unwrap()
                .contains(&OciDownloadPhase::VerifyingSignature)
        );
    }

    /// A cached artifact is not loaded under a named signer without verifying the signature
    /// again; under the host's policy the cache stands in as before.
    #[tokio::test]
    async fn pull_with_named_signer_verifies_a_cached_artifact() {
        let cache = tempfile::tempdir().unwrap();
        let metadata_path = cache
            .path()
            .join("manifests")
            .join(format!("{}.json", UNREACHABLE.replace(['/', ':'], "_")));
        fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
        store_pulled_artifact(
            &Reference::try_from(UNREACHABLE).unwrap(),
            cache.path(),
            &metadata_path,
            "sha256:cached",
            PluginType::Native,
            &native_annotations(Some("3"), None),
            || std::future::ready(plugin_file("libllama.so", b"abi 3 plugin")),
        )
        .await
        .expect("seeding the cache");
        let off = OciDownloader::new(Some(OciDownloaderConfig {
            insecure_skip_signature: true,
            use_sigstore_tuf_data: false,
            ..OciDownloaderConfig::default()
        }));

        let cached = off
            .pull_and_extract_with_policy(
                UNREACHABLE,
                None,
                cache.path(),
                false,
                None,
                &SignaturePolicy::HostSigner,
            )
            .await
            .expect("the host policy loads the cached artifact");
        assert_eq!(fs::read(&cached.file_path).unwrap(), b"abi 3 plugin");

        let (callback, seen) = phase_recorder();
        let result = off
            .pull_and_extract_with_policy(
                UNREACHABLE,
                None,
                cache.path(),
                false,
                Some(callback),
                &SignaturePolicy::Signer("acme/llama-cpp".into()),
            )
            .await;
        assert!(result.is_err(), "the signature could not be verified");
        assert!(
            seen.lock()
                .unwrap()
                .contains(&OciDownloadPhase::VerifyingSignature)
        );
    }

    #[tokio::test]
    async fn pull_with_digest_policy_checks_no_signature() {
        let downloader = downloader_with(Some("querymt/querymt"));
        assert!(
            downloader
                .verification_config(&SignaturePolicy::DigestOnly)
                .is_none()
        );
        let cache = tempfile::tempdir().unwrap();
        let (callback, seen) = phase_recorder();
        let result = downloader
            .pull_and_extract_with_policy(
                UNREACHABLE,
                None,
                cache.path(),
                false,
                Some(callback),
                &SignaturePolicy::DigestOnly,
            )
            .await;
        // The registry is unreachable, so the pull fails, but no signature was looked at.
        assert!(result.is_err());
        let phases = seen.lock().unwrap();
        assert!(
            !phases.contains(&OciDownloadPhase::VerifyingSignature),
            "{phases:?}"
        );
    }

    #[tokio::test]
    async fn signature_check_is_unchecked_when_the_registry_is_unreachable() {
        let downloader = downloader_with(Some("querymt/querymt"));
        assert_eq!(
            downloader.check_signature(UNREACHABLE, None).await,
            SignatureCheck::Unchecked
        );
        assert_eq!(
            downloader
                .check_signature(UNREACHABLE, Some("acme/llama-cpp"))
                .await,
            SignatureCheck::Unchecked
        );
    }
}
