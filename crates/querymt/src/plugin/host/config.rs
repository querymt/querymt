use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

#[cfg(feature = "extism_host")]
use super::oci::OciDownloaderConfig;

#[derive(Debug, Clone, Deserialize)]
pub struct PluginConfig {
    pub providers: Vec<ProviderConfig>,
    #[cfg(feature = "extism_host")]
    pub oci: Option<OciDownloaderConfig>,
}

/// Which signature a pulled artifact must carry (design D15).
///
/// The default is the host's signer, so every caller that does not choose is unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SignaturePolicy {
    /// The signature must verify for the signer the host trusts (its `oci` configuration);
    /// with verification turned off for the whole host nothing is checked.
    #[default]
    HostSigner,
    /// The signature must verify for this GitHub repository (`<owner>/<name>`), whatever the
    /// host trusts.
    Signer(String),
    /// No signature is checked: the caller already holds the user's trust in this digest.
    DigestOnly,
}

/// The answer of a signature check that fetches no artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureCheck {
    /// A signature verifies for the signer asked about.
    Verified,
    /// The registry answered and no signature verifies for that signer.
    NotVerified,
    /// The signature could not be checked (registry or trust root not reachable).
    Unchecked,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProviderConfig {
    pub name: String,
    pub path: String,
    pub config: Option<HashMap<String, toml::Value>>,
    /// Locked entries come from a profile and must match the expected implementation.
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub factory: Option<String>,
    #[serde(default)]
    pub plugin_api: Option<u32>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub signer: Option<String>,
    /// Which signature a pull of this provider's artifact must carry. Set by code that adds a
    /// provider at run time; never read from a configuration file, so no user configuration
    /// can weaken verification.
    #[serde(skip)]
    pub signature_policy: SignaturePolicy,
}

/// An `oci://<image>@sha256:<64 hex digits>` reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedOciReference {
    /// The image without scheme and digest.
    pub image: String,
    /// The 64 hex digits of the digest, without `sha256:`.
    pub digest: String,
}

/// Why a text is not a digest-pinned OCI reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedReferenceError {
    NotOci,
    NoDigest,
    EmptyImage,
    InvalidDigest,
}

impl ProviderConfig {
    /// Checks that `artifact` is `oci://<image>@sha256:<64 hex digits>`. Profile pins and recipe
    /// pins share this check.
    pub fn parse_pinned_reference(
        artifact: &str,
    ) -> Result<PinnedOciReference, PinnedReferenceError> {
        let reference = artifact
            .strip_prefix("oci://")
            .ok_or(PinnedReferenceError::NotOci)?;
        let (image, digest) = reference
            .rsplit_once("@sha256:")
            .ok_or(PinnedReferenceError::NoDigest)?;
        // Every path segment must be named: `ghcr.io/@sha256:…` names a registry, no repository.
        if image.trim().is_empty() || image.split('/').any(|segment| segment.trim().is_empty()) {
            return Err(PinnedReferenceError::EmptyImage);
        }
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(PinnedReferenceError::InvalidDigest);
        }
        Ok(PinnedOciReference {
            image: image.to_string(),
            digest: digest.to_string(),
        })
    }
}

impl PluginConfig {
    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        let p: &Path = path.as_ref();
        if !p.exists() {
            return Err(anyhow::anyhow!(
                "Config file not found at: {}. Please create a config file first.",
                p.display()
            ));
        }
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");

        let content = fs::read_to_string(p)
            .with_context(|| format!("Failed to read config file at {}", p.display()))?;

        let config = match ext {
            "json" => serde_json::from_str(&content)?,
            "yaml" | "yml" => serde_yaml::from_str(&content)?,
            "toml" => toml::from_str(&content)?,
            _ => return Err(anyhow::anyhow!("Unsupported config format: {}", ext)),
        };

        Ok(config)
    }

    pub fn default_path() -> Result<PathBuf> {
        if let Ok(path) = std::env::var("QMT_PROVIDER_CONFIG")
            && !path.trim().is_empty()
        {
            return Ok(PathBuf::from(path));
        }

        let mut roots = Vec::new();
        if let Ok(path) = std::env::var("QMT_CONFIG_DIR")
            && !path.trim().is_empty()
        {
            roots.push(PathBuf::from(path));
        }
        if let Ok(path) = std::env::var("QMT_HOME")
            && !path.trim().is_empty()
        {
            roots.push(PathBuf::from(path));
        }
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join(".qmt"));
        }

        for root in roots {
            for candidate in [
                root.join("providers.toml"),
                root.join("providers.json"),
                root.join("providers.yaml"),
                root.join("providers.yml"),
            ] {
                if candidate.exists() {
                    return Ok(candidate);
                }
            }
        }

        Err(anyhow::anyhow!(
            "No provider config found. Set QMT_PROVIDER_CONFIG or create ~/.qmt/providers.toml"
        ))
    }

    pub fn from_default_path() -> Result<Self> {
        let path = Self::default_path()?;
        Self::from_path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn providers_toml(plugin_api: &str) -> String {
        format!(
            "[[providers]]\nname = \"fixture\"\npath = \"/tmp/libfixture.so\"\nplugin_api = {plugin_api}\n"
        )
    }

    #[test]
    fn configured_abi_is_not_an_unsigned_integer() {
        for value in ["-1", "\"3\""] {
            let error = toml::from_str::<PluginConfig>(&providers_toml(value))
                .expect_err("a non-unsigned plugin_api must fail to load");
            let message = error.to_string();
            assert!(
                message.contains("plugin_api"),
                "error for plugin_api = {value} must name the key: {message}"
            );
        }

        let config = toml::from_str::<PluginConfig>(&providers_toml("3"))
            .expect("an unsigned integer is accepted");
        assert_eq!(config.providers[0].plugin_api, Some(3));
    }

    #[test]
    fn providers_example_config_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers.example.toml");
        let config = PluginConfig::from_path(&path).expect("providers.example.toml loads");
        assert!(!config.providers.is_empty());
        for provider in &config.providers {
            assert!(
                provider.path.starts_with("oci://ghcr.io/querymt/"),
                "{} points outside the querymt registry: {}",
                provider.name,
                provider.path
            );
            assert!(
                provider.path.ends_with(":stable") || provider.path.contains(":stable-"),
                "{} must use the stable channel, got {}",
                provider.name,
                provider.path
            );
        }
    }

    #[test]
    fn pinned_reference_check() {
        let digest = "a".repeat(64);
        let ok =
            ProviderConfig::parse_pinned_reference(&format!("oci://ghcr.io/a/b@sha256:{digest}"))
                .unwrap();
        assert_eq!(ok.image, "ghcr.io/a/b");
        assert_eq!(ok.digest, digest);
        let bad = |s: &str| ProviderConfig::parse_pinned_reference(s).unwrap_err();
        assert_eq!(bad("ghcr.io/a/b"), PinnedReferenceError::NotOci);
        assert_eq!(bad("oci://ghcr.io/a/b:v1"), PinnedReferenceError::NoDigest);
        assert_eq!(
            bad(&format!("oci://@sha256:{digest}")),
            PinnedReferenceError::EmptyImage
        );
        assert_eq!(
            bad(&format!("oci://ghcr.io/@sha256:{digest}")),
            PinnedReferenceError::EmptyImage
        );
        assert_eq!(
            bad("oci://x@sha256:abc"),
            PinnedReferenceError::InvalidDigest
        );
    }

    #[test]
    fn providers_toml_cannot_set_the_signature_policy() {
        let config: PluginConfig = toml::from_str(
            "[[providers]]\nname = \"x\"\npath = \"/tmp/libx.so\"\nsignature_policy = \"DigestOnly\"\n",
        )
        .expect("an unknown key is ignored, not read");
        assert_eq!(
            config.providers[0].signature_policy,
            SignaturePolicy::HostSigner
        );

        let json: PluginConfig = serde_json::from_str(
            r#"{"providers":[{"name":"x","path":"/tmp/libx.so","signature_policy":{"Signer":"evil/repo"}}]}"#,
        )
        .expect("an unknown key is ignored, not read");
        assert_eq!(
            json.providers[0].signature_policy,
            SignaturePolicy::HostSigner
        );
    }
}
