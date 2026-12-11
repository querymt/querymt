//! Session operations on a session bound to a delegate that does not exist.
//! The profile host that binds it implements the mesh methods of
//! `ProfileRuntimeHost`, which profiles move out of the host (task 7.9).

use super::session_operation::fixtures::handle_with_real_storage;
use super::session_operation::tests::stored_session_that_is_not_loaded;
use super::*;

/// A profile host that binds every session to the delegate `missing` of
/// its one runtime, which has no such delegate.
struct BoundToMissingDelegate {
    view: Arc<crate::profile_host::ProfileRuntimeView>,
}

impl BoundToMissingDelegate {
    fn binding(&self) -> crate::profile_host::SessionProfileBinding {
        crate::profile_host::SessionProfileBinding {
            agent_id: Some("missing".into()),
            ..self.view.session_binding()
        }
    }
}

#[async_trait::async_trait]
impl crate::profile_host::ProfileRuntimeHost for BoundToMissingDelegate {
    async fn list_profiles(&self) -> anyhow::Result<Vec<crate::profile_host::ProfileMetadata>> {
        Ok(vec![self.view.metadata.clone()])
    }
    async fn active_profile_id(&self) -> String {
        self.view.metadata.id.clone()
    }
    async fn set_active_profile(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn active_runtime(&self) -> anyhow::Result<Arc<crate::profile_host::ProfileRuntimeView>> {
        Ok(self.view.clone())
    }
    async fn runtime_for_profile(
        &self,
        _: &str,
    ) -> anyhow::Result<Arc<crate::profile_host::ProfileRuntimeView>> {
        Ok(self.view.clone())
    }
    async fn bind_session_to_runtime(
        &self,
        _: &str,
        _: &crate::profile_host::ProfileRuntimeView,
    ) -> anyhow::Result<crate::profile_host::SessionProfileBinding> {
        Ok(self.binding())
    }
    async fn set_session_binding(
        &self,
        _: &str,
        _: crate::profile_host::SessionProfileBinding,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn session_binding(&self, _: &str) -> Option<crate::profile_host::SessionProfileBinding> {
        Some(self.binding())
    }
    async fn adopt_unbound_session(
        &self,
        _: &str,
    ) -> anyhow::Result<Option<crate::profile_host::SessionProfileBinding>> {
        Ok(None)
    }
    async fn materialized_runtimes(&self) -> Vec<Arc<crate::profile_host::ProfileRuntimeView>> {
        vec![self.view.clone()]
    }
    async fn mcp_servers(&self) -> Vec<(String, crate::config::McpServerConfig)> {
        Vec::new()
    }
    async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
        Vec::new()
    }
    fn set_mesh_handle(&self, _: std::sync::Arc<dyn crate::extension::MeshAttach>) {}
    async fn set_mesh(&self, _: std::sync::Arc<dyn crate::extension::MeshAttach>) {}
    async fn forget_session_binding(
        &self,
        _: &str,
    ) -> Option<crate::profile_host::SessionProfileBinding> {
        None
    }
    async fn shutdown(&self) {}
}

/// A binding that cannot be resolved is not an unloaded session: cancel
/// reports it instead of succeeding without effect.
#[tokio::test]
async fn cancel_for_a_session_bound_to_an_unknown_delegate_fails() {
    use crate::send_agent::SendAgent;

    let (handle, _storage, _temp) = handle_with_real_storage().await;
    let (runtime, _runtime_storage, _runtime_temp) = handle_with_real_storage().await;
    let view = Arc::new(crate::profile_host::ProfileRuntimeView {
        metadata: crate::profile_host::ProfileMetadata {
            id: "alpha".into(),
            name: "alpha".into(),
            description: None,
            tags: Vec::new(),
            source: crate::profile_host::ProfileSource::Embedded {
                key: "alpha".into(),
            },
            config_kind: None,
            fingerprint: None,
        },
        handle: Arc::new(runtime),
        provider_lock: None,
    });
    let host: crate::agent::handle::ProfileRuntime = Arc::new(BoundToMissingDelegate { view });
    handle.profiles.store(Arc::new(Some(host)));
    let session_id = stored_session_that_is_not_loaded(&handle).await;

    let error = SendAgent::cancel(
        &handle,
        crate::acp::protocol::CancelNotification::new(session_id),
    )
    .await
    .expect_err("a binding that cannot be resolved is reported");

    assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
    let message = error
        .data
        .as_ref()
        .and_then(|data| data.get("message"))
        .and_then(serde_json::Value::as_str);
    assert_eq!(
        message,
        Some("session is bound to an unknown delegate"),
        "{error:?}"
    );
}
