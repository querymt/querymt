use super::*;

// ── Model registry convenience ────────────────────────────────────────────

impl LocalAgentHandle {
    /// Invalidate the model cache, forcing a fresh enumeration on next call.
    ///
    /// Delegates to `ModelInventory::invalidate_all`.
    pub async fn invalidate_model_cache(&self) {
        self.model_inventory().invalidate_all().await;
    }
}
