use super::*;

impl LocalAgentHandle {
    pub(super) async fn handle_ext_capabilities(&self) -> Result<ExtResponse, Error> {
        let mut capabilities = crate::control::capabilities::get_capabilities(self);
        if self.has_mesh_access_store() {
            capabilities.mesh_access_version = Some(1);
            capabilities
                .methods
                .extend(super::ext_mesh::ACCESS_METHODS.map(str::to_owned));
            capabilities
                .notifications
                .push(crate::acp::shared::QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED.to_owned());
        }
        super::utils::ext_json_response(&capabilities)
    }

    /// Dispatch an extension method through the router of the runtime.
    ///
    /// Each registered method is served by a function of its own (see
    /// `ext_methods`), so the frame of this function stays small: an
    /// unoptimized build gave a single `match` over awaited handlers one
    /// stack slot per arm (673 KiB), which overflowed 2 MiB threads on the
    /// remote attach path.
    pub(super) fn handle_ext_method(&self, req: ExtRequest) -> ExtHandlerFuture<'_> {
        Box::pin(async move {
            let value = self
                .call_extension_method(
                    req.method.as_ref(),
                    &req.params,
                    &querymt_agent_core::type_map::TypeMap::new(),
                )
                .await?;
            super::utils::ext_json_response(&value)
        })
    }

    /// The `acp.ext_notification` span is opened by the `SendAgent` entry point.
    pub(super) async fn handle_ext_notification(
        &self,
        _notif: ExtNotification,
    ) -> Result<(), Error> {
        // OK - extensions not yet implemented
        Ok(())
    }
}

/// A boxed extension handler future.
pub(super) type ExtHandlerFuture<'a> =
    futures_util::future::BoxFuture<'a, Result<ExtResponse, Error>>;
