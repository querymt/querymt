//! The mesh as the provider of the `EndpointResolver` port (design D9): says
//! whether a mesh is active and when that changes, from the provider's mesh
//! slot.

use crate::agent::remote::MeshHandle;
use crate::extension::EndpointResolver;
use futures_util::stream::BoxStream;
use std::sync::Arc;
use tokio::sync::watch;

/// Reads the mesh slot of a `SessionProvider`.
pub(crate) struct MeshEndpoints {
    mesh: watch::Sender<Option<Arc<MeshHandle>>>,
}

impl MeshEndpoints {
    pub(crate) fn new(mesh: watch::Sender<Option<Arc<MeshHandle>>>) -> Self {
        Self { mesh }
    }
}

impl EndpointResolver for MeshEndpoints {
    fn mesh_active(&self) -> bool {
        self.mesh.borrow().is_some()
    }

    fn mesh_changes(&self) -> BoxStream<'static, bool> {
        let changes = self.mesh.subscribe();
        Box::pin(futures_util::stream::unfold(
            changes,
            |mut changes| async move {
                changes.changed().await.ok()?;
                let active = changes.borrow_and_update().is_some();
                Some((active, changes))
            },
        ))
    }
}
