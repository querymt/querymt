use anyhow::Result;
use qmt_openai::create_http_factory;
use querymt_remote::peer_access::{MeshAccessConfig, PeerGrant};
use querymt_remote::{
    LanDiscovery, LanMeshConfig, MeshAccessStore, MeshRuntimeConfig, MeshStateStore,
    ModelAllowlistBackend, ProviderShare, RegistryProviderBackend, StaticCatalogBackend,
    bootstrap_mesh_runtime_with_policy,
};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let label = std::env::var("QMT_NODE_LABEL").ok();
    let allowed_models = std::env::var("QMT_ALLOWED_MODELS")
        .unwrap_or_else(|_| "gpt-4o-mini".to_string())
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();

    // Peers on a private network get no access unless QMT_LAN_ACCESS=full. Grants
    // live in memory: this example writes no policy file.
    let lan = match std::env::var("QMT_LAN_ACCESS").as_deref() {
        Err(_) | Ok("none") => PeerGrant::None,
        Ok("full") => PeerGrant::Full,
        Ok(other) => anyhow::bail!("QMT_LAN_ACCESS must be 'none' or 'full', not '{other}'"),
    };
    let policy = Arc::new(MeshAccessStore::new(MeshStateStore::in_memory()));
    let runtime = bootstrap_mesh_runtime_with_policy(
        &MeshRuntimeConfig {
            enabled: true,
            lan: Some(LanMeshConfig {
                listen: Some("/ip4/0.0.0.0/tcp/0".to_string()),
                discovery: LanDiscovery::Mdns,
                directory: querymt_remote::mesh_runtime_config::DirectoryMode::Cached,
            }),
            iroh_enabled: false,
            iroh_gso: true,
            iroh_dns: None,
            iroh_scopes: Vec::new(),
            identity_file: None,
            request_timeout: std::time::Duration::from_secs(300),
            stream_reconnect_grace: std::time::Duration::from_secs(120),
            node_name: label.clone(),
            peers: Vec::new(),
            auto_fallback: false,
            access: MeshAccessConfig {
                lan: lan.clone(),
                trust: Vec::new(),
            },
        },
        policy,
    )
    .await?;

    let registry = Arc::new(querymt::PluginRegistry::empty());
    registry.register_static_http(create_http_factory());
    let backend = ModelAllowlistBackend::new(RegistryProviderBackend::new(Arc::clone(&registry)))
        .allow_models("openai", allowed_models.clone());

    let catalog = StaticCatalogBackend::provider_models(
        runtime.peer_id().to_string(),
        label,
        "openai",
        allowed_models.clone(),
    );

    let share = ProviderShare::new(Arc::new(backend), Arc::new(catalog));
    share.register_on_mesh(&runtime).await;

    println!(
        "sharing provider=openai allowed_models={} peer_id={}",
        allowed_models.join(","),
        runtime.peer_id()
    );
    println!("set OPENAI_API_KEY before connecting clients");
    println!("lan access for peers without a grant: {lan:?} (set QMT_LAN_ACCESS=full to allow)");

    futures_util::future::pending::<()>().await;
    Ok(())
}
