//! Shared remote mesh runtime bootstrap and compatibility checks.

use anyhow::{Result, anyhow};
use std::sync::OnceLock;
use tokio::sync::OnceCell;

use super::runtime_config::{MeshRuntimeConfig, from_toml_config};
use crate::MeshRuntimeHandle;
use querymt_agent_runtime::config::MeshTomlConfig;

use super::types::MeshSpec;

#[derive(Clone, Debug)]
struct SharedMeshState {
    runtime: MeshRuntimeHandle,
    config: MeshRuntimeConfig,
}

static SHARED_MESH: OnceLock<OnceCell<SharedMeshState>> = OnceLock::new();

/// Start or reuse the process-wide guarded mesh.
pub async fn start_shared_runtime(spec: MeshSpec) -> Result<MeshRuntimeHandle> {
    // The public API exposes a singleton shared remote runtime, so repeat starts must
    // either reuse an equivalent config or fail with a clear mismatch error.
    if matches!(spec, MeshSpec::Disabled) {
        return Err(anyhow!(
            "cannot start a shared mesh runtime from Mesh::disabled()"
        ));
    }

    let requested_cfg = runtime_config_from_spec(spec)?;
    let state = SHARED_MESH.get_or_init(OnceCell::new);
    let existing = state
        .get_or_try_init(|| {
            let requested_cfg = requested_cfg.clone();
            async move {
                let runtime = querymt_remote::bootstrap_mesh_runtime(&requested_cfg).await?;
                Ok::<SharedMeshState, anyhow::Error>(SharedMeshState {
                    runtime,
                    config: requested_cfg,
                })
            }
        })
        .await?;

    if !runtime_configs_compatible(&existing.config, &requested_cfg) {
        return Err(anyhow!(
            "shared mesh runtime already started with {}; requested {}",
            runtime_config_label(&existing.config),
            runtime_config_label(&requested_cfg)
        ));
    }

    Ok(existing.runtime.clone())
}

fn runtime_configs_compatible(existing: &MeshRuntimeConfig, requested: &MeshRuntimeConfig) -> bool {
    existing.enabled == requested.enabled
        && existing
            .lan
            .as_ref()
            .map(|lan| (&lan.listen, lan.discovery, lan.directory))
            == requested
                .lan
                .as_ref()
                .map(|lan| (&lan.listen, lan.discovery, lan.directory))
        && existing.iroh_enabled == requested.iroh_enabled
        && existing.iroh_gso == requested.iroh_gso
        && existing.iroh_dns == requested.iroh_dns
        && existing.identity_file == requested.identity_file
        && existing.request_timeout == requested.request_timeout
        && existing.stream_reconnect_grace == requested.stream_reconnect_grace
        && existing.node_name == requested.node_name
        && existing.peers == requested.peers
        && existing.auto_fallback == requested.auto_fallback
        && existing.access == requested.access
        && existing
            .iroh_scopes
            .iter()
            .map(|scope| (&scope.mesh_id, &scope.invite, &scope.name))
            .eq(requested
                .iroh_scopes
                .iter()
                .map(|scope| (&scope.mesh_id, &scope.invite, &scope.name)))
}

fn runtime_config_label(config: &MeshRuntimeConfig) -> String {
    let transports = match (config.lan.is_some(), config.iroh_enabled) {
        (true, true) => "hybrid",
        (true, false) => "lan",
        (false, true) => "iroh",
        (false, false) => "disabled",
    };
    format!(
        "{transports} mesh (identity={:?}, node_name={:?}, peers={}, iroh_scopes={}, iroh_gso={}, iroh_dns={:?})",
        config.identity_file,
        config.node_name,
        config.peers.len(),
        config.iroh_scopes.len(),
        config.iroh_gso,
        config.iroh_dns
    )
}

fn runtime_config_from_spec(spec: MeshSpec) -> Result<MeshRuntimeConfig> {
    let cfg: MeshTomlConfig = spec.into_toml();
    let access = cfg.access_config();
    from_toml_config(
        cfg.enabled,
        cfg.transport,
        cfg.discovery,
        cfg.listen,
        cfg.peers.into_iter().map(|p| p.addr).collect(),
        cfg.request_timeout_secs,
        cfg.stream_reconnect_grace_secs,
        cfg.identity_file,
        cfg.invite,
        cfg.node_name,
        cfg.auto_fallback,
        cfg.lan,
        cfg.iroh,
        cfg.iroh_gso,
        cfg.iroh_dns,
        access,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_lan_access_and_trust_scopes_reach_the_runtime_config() {
        use querymt_remote::peer_access::{ModelSelection, PeerGrant, ProviderGrant};
        let authority = libp2p::PeerId::random().to_string();
        let cfg: MeshTomlConfig = toml::from_str(&format!(
            r#"
            enabled = true
            lan_access = {{ mode = "custom", sessions = false, filesystem = false, providers = [
              {{ provider_id = "llama_cpp", models = {{ mode = "all" }} }},
            ] }}
            [[trust]]
            name = "acme"
            authority = "{authority}"
            access = "full"
            [[trust]]
            name = "members-only"
            authority = "{authority}"
            "#
        ))
        .unwrap();
        let config = runtime_config_from_spec(MeshSpec::Toml(Box::new(cfg))).unwrap();
        assert_eq!(
            config.access.lan,
            PeerGrant::Custom {
                sessions: false,
                filesystem: false,
                shell: false,
                providers: vec![ProviderGrant {
                    provider_id: "llama_cpp".into(),
                    models: ModelSelection::All,
                }],
            }
        );
        assert_eq!(config.access.trust.len(), 2);
        assert_eq!(config.access.trust[0].access, PeerGrant::Full);
        assert_eq!(config.access.trust[1].access, PeerGrant::None);
        assert_eq!(config.access.trust[0].authority, authority);

        let default: MeshTomlConfig = toml::from_str("enabled = true").unwrap();
        let default = runtime_config_from_spec(MeshSpec::Toml(Box::new(default))).unwrap();
        assert_eq!(default.access, Default::default());
        assert!(!runtime_configs_compatible(&default, &config));

        let full: MeshTomlConfig = toml::from_str("enabled = true\nlan_access = \"full\"").unwrap();
        let full = runtime_config_from_spec(MeshSpec::Toml(Box::new(full))).unwrap();
        assert_eq!(full.access.lan, PeerGrant::Full);

        let invalid: MeshTomlConfig = toml::from_str(&format!(
            "enabled = true\n[[trust]]\nname = \"x\"\nauthority = \"{authority}\"\ntoken = \"garbage\""
        ))
        .unwrap();
        assert!(runtime_config_from_spec(MeshSpec::Toml(Box::new(invalid))).is_err());
    }

    /// A configured mesh joined by invite has the ID its membership is saved
    /// under, also when it is named, so leaving it reaches the configured
    /// scope (and its inviter) too.
    #[test]
    fn a_configured_invite_scope_has_its_membership_id() {
        let inviter = libp2p::identity::Keypair::generate_ed25519();
        let dir = tempfile::tempdir().unwrap();
        let invite =
            querymt_remote::invite::InviteStore::load_or_create(&dir.path().join("i.json"))
                .unwrap()
                .create_invite(
                    &inviter,
                    &inviter.public().to_peer_id().to_string(),
                    Some("studio".into()),
                    Some(3600),
                    1,
                    Default::default(),
                )
                .unwrap();
        let cfg: MeshTomlConfig = toml::from_str(&format!(
            "enabled = true\n[[iroh]]\nenabled = true\nname = 'studio'\ninvite = '{}'\n",
            invite.encode()
        ))
        .unwrap();
        let runtime = runtime_config_from_spec(MeshSpec::Toml(Box::new(cfg))).unwrap();
        assert_eq!(
            runtime.iroh_scopes[0].mesh_id,
            querymt_remote::invite::mesh_id_for(
                &invite.grant.inviter_peer_id,
                invite.grant.mesh_name.as_deref()
            )
        );
        assert_eq!(runtime.iroh_scopes[0].name.as_deref(), Some("studio"));

        // Without an invite, the name stays the ID.
        let cfg: MeshTomlConfig =
            toml::from_str("enabled = true\n[[iroh]]\nenabled = true\nname = 'studio'\n").unwrap();
        let runtime = runtime_config_from_spec(MeshSpec::Toml(Box::new(cfg))).unwrap();
        assert_eq!(runtime.iroh_scopes[0].mesh_id, "studio");
    }

    #[test]
    fn iroh_gso_defaults_on_for_api_modes() {
        for spec in [MeshSpec::Lan, MeshSpec::Iroh, MeshSpec::Hybrid] {
            assert!(runtime_config_from_spec(spec).unwrap().iroh_gso);
        }
    }

    #[test]
    fn iroh_gso_is_preserved_for_legacy_and_multi_transport_toml() {
        for transport in [
            "transport = 'iroh'",
            "[[iroh]]\nenabled = true\nname = 'test'",
            "[lan]\nenabled = true\n[[iroh]]\nenabled = true\nname = 'test'",
        ] {
            for enabled in [false, true] {
                let cfg: MeshTomlConfig = toml::from_str(&format!(
                    "enabled = true\niroh_gso = {enabled}\n{transport}"
                ))
                .unwrap();
                let runtime = runtime_config_from_spec(MeshSpec::Toml(Box::new(cfg))).unwrap();
                assert!(runtime.iroh_enabled);
                assert_eq!(runtime.iroh_gso, enabled);
            }
        }
    }

    #[test]
    fn dns_policy_is_preserved_and_checked_for_shared_runtime_compatibility() {
        for transport in [
            "transport = 'iroh'",
            "[lan]\nenabled = true\n[[iroh]]\nenabled = true\nname = 'test'",
        ] {
            let cfg: MeshTomlConfig = toml::from_str(&format!(
                "enabled = true\n{transport}\n[iroh_dns]\nfallback = 'never'\n"
            ))
            .unwrap();
            let runtime = runtime_config_from_spec(MeshSpec::Toml(Box::new(cfg))).unwrap();
            assert_eq!(
                runtime.iroh_dns.as_ref().unwrap().fallback,
                querymt_remote::IrohDnsFallback::Never
            );
            let mut requested = runtime.clone();
            assert!(runtime_configs_compatible(&runtime, &requested));
            requested.iroh_dns = None;
            assert!(!runtime_configs_compatible(&runtime, &requested));
            assert!(runtime_config_label(&runtime).contains("iroh_dns=Some"));
        }
        let cfg: MeshTomlConfig = toml::from_str("enabled = true\ntransport = 'iroh'\n[iroh_dns]\nsystem_defaults = false\nfallback = 'never'").unwrap();
        assert!(runtime_config_from_spec(MeshSpec::Toml(Box::new(cfg))).is_err());
    }

    #[test]
    fn shared_runtime_rejects_different_iroh_gso_settings() {
        let existing = runtime_config_from_spec(MeshSpec::Hybrid).unwrap();
        let mut requested = existing.clone();
        assert!(runtime_configs_compatible(&existing, &requested));
        requested.iroh_gso = false;
        assert!(!runtime_configs_compatible(&existing, &requested));
        assert!(runtime_config_label(&requested).contains("iroh_gso=false"));
    }
}
