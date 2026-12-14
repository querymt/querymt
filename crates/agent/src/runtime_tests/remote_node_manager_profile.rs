#![cfg(feature = "remote")]
use crate::agent::remote::node_manager::{
    CreateRemoteSession, GetRemoteSessionProfile, ListRemoteSessions, RemoteNodeManager,
};
use crate::agent::remote::test_helpers::fixtures::test_agent_config;
use crate::agent::session_registry::SessionRegistry;
use crate::test_utils::{
    MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
};
use kameo::actor::Spawn;
use std::sync::Arc;
use tokio::sync::Mutex;

#[tokio::test]
async fn test_owner_profile_identity_is_listed_and_available_by_session_id() {
    use crate::api::AgentInfra;
    use crate::profiles::{
        LocalProfileCatalog, ProfileCatalog, ProfileRuntimeManager, SessionProfileBinding,
    };

    let (config, _td) = test_agent_config().await;
    let registry = Arc::new(Mutex::new(SessionRegistry::new(config.clone())));
    let (plugins, _plugins_dir) =
        mock_plugin_registry(Arc::new(TestProviderFactory::new(SharedLlmProvider {
            inner: Arc::new(Mutex::new(MockLlmProvider::new())),
            tools: vec![].into_boxed_slice(),
        })))
        .expect("plugins");
    let catalog: Arc<dyn ProfileCatalog> = Arc::new(LocalProfileCatalog::builder().build());
    let profile = catalog.list_profiles().await.expect("profiles").remove(0);
    let profiles = Arc::new(ProfileRuntimeManager::with_infra_boxed(
        catalog,
        profile.id.clone(),
        AgentInfra {
            plugin_registry: Arc::new(plugins),
            storage: Some(config.storage.clone()),
            session_mcp_attachment_source: None,
            event_fanout: None,
        },
    ));
    // The profiles are installed after the node manager created its first
    // session, as the live slot of the runtime was.
    let attached = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let host = Arc::new(ManagerHost(profiles.clone(), attached.clone()));
    let manager = RemoteNodeManager::new(
        config.clone(),
        registry,
        std::sync::Arc::new(crate::agent::SessionMaterializer::new(config.clone())),
        None,
        None,
    )
    .with_session_hosts(vec![
        host.clone() as Arc<dyn querymt_agent_runtime::extension::SessionHost>
    ])
    .with_profile_host(Some(
        host as Arc<dyn querymt_agent_runtime::extension::ProfileHost>,
    ));
    let node = RemoteNodeManager::spawn(manager);
    let session = node
        .ask(CreateRemoteSession { cwd: None })
        .await
        .expect("create");
    attached.store(true, std::sync::atomic::Ordering::SeqCst);
    profiles
        .set_session_binding(
            &session.session_id,
            SessionProfileBinding {
                profile_id: profile.id.clone(),
                agent_id: None,
                profile_fingerprint: None,
                profile_source: None,
                profile_config_kind: None,
                provider_lock_digest: None,
                provider_locks_json: None,
            },
        )
        .await
        .expect("bind session for listing");

    let listed = node
        .ask(ListRemoteSessions {
            offset: None,
            limit: None,
        })
        .await
        .expect("list");
    assert_eq!(
        listed.sessions[0].profile_id.as_deref(),
        Some(profile.id.as_str())
    );
    assert_eq!(
        listed.sessions[0].profile_label.as_deref(),
        Some(profile.name.as_str())
    );
    let targeted = node
        .ask(GetRemoteSessionProfile {
            session_id: session.session_id,
        })
        .await
        .expect("profile");
    assert_eq!(
        targeted.as_ref().map(|value| value.profile_label.as_str()),
        Some(profile.name.as_str())
    );
    assert!(
        node.ask(GetRemoteSessionProfile {
            session_id: "missing".into()
        })
        .await
        .expect("missing")
        .is_none()
    );
}

/// The runtime's profile host as the node manager sees it: a `SessionHost`
/// that places sessions in the profiles of `ProfileRuntimeManager`.
struct ManagerHost(
    Arc<crate::profiles::ProfileRuntimeManager>,
    Arc<std::sync::atomic::AtomicBool>,
);

#[async_trait::async_trait]
impl querymt_agent_runtime::extension::SessionHost for ManagerHost {
    async fn resolve(
        &self,
        _session_id: &str,
    ) -> Result<Option<querymt_agent_runtime::extension::HostedSession>, crate::acp::protocol::Error>
    {
        Ok(None)
    }

    async fn resolve_loaded(
        &self,
        _session_id: &str,
    ) -> Option<querymt_agent_runtime::extension::HostedSession> {
        None
    }

    async fn session_binding(
        &self,
        session_id: &str,
    ) -> Option<crate::profile_host::SessionProfileBinding> {
        self.0.session_binding(session_id).await
    }
}

#[async_trait::async_trait]
impl querymt_agent_runtime::extension::ProfileHost for ManagerHost {
    fn configured(&self) -> bool {
        self.1.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn list_profiles(&self) -> anyhow::Result<Vec<crate::profile_host::ProfileMetadata>> {
        self.0.list_profiles().await
    }

    async fn active_profile_id(&self) -> String {
        self.0.active_profile_id().await
    }

    async fn runtime_for_profile(
        &self,
        profile_id: &str,
    ) -> anyhow::Result<Arc<crate::profile_host::ProfileRuntimeView>> {
        Ok(self.0.runtime_for_profile(profile_id).await?.view())
    }

    async fn set_session_binding(
        &self,
        session_id: &str,
        binding: crate::profile_host::SessionProfileBinding,
    ) -> anyhow::Result<()> {
        self.0.set_session_binding(session_id, binding).await
    }

    async fn materialized_runtimes(&self) -> Vec<Arc<crate::profile_host::ProfileRuntimeView>> {
        Vec::new()
    }

    async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
        Vec::new()
    }

    async fn owner_profiles(&self) -> Result<serde_json::Value, crate::acp::protocol::Error> {
        Err(crate::acp::protocol::Error::invalid_params())
    }
}
