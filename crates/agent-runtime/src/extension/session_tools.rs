use crate::agent::local_session::LocalSession;
use async_trait::async_trait;
use querymt_agent_services::tools::Tool;
use std::sync::Arc;

/// Tools that are bound to one session (design D6). A list port, asked in
/// contribution order. Skills are the case: a session-bound tool and a notice
/// about skills that could not be loaded.
///
/// **After its provider stopped**, the port binds no tools and has nothing to
/// announce.
#[async_trait]
pub trait SessionTools: Send + Sync {
    /// The tools this provider adds for `session`.
    async fn bind(&self, session: &LocalSession) -> Vec<Arc<dyn Tool>>;

    /// Called with the tools a request offers, so the provider can announce
    /// what it knows about them. Does nothing by default.
    async fn offered(&self, _session: &LocalSession, _offered: &[querymt::chat::Tool]) {}
}
