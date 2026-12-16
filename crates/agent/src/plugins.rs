//! The plugin-update extension: `querymt/updatePlugins`.

use crate::acp::protocol::Error;
use querymt_agent_runtime::AgentRuntime;
use querymt_agent_runtime::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionFactory, ExtensionId, InstallError, Method,
};
use std::sync::Arc;

/// The plugin-update extension. It keeps no state: an update works on the
/// plugin registry of the connection's runtime.
pub(crate) struct Plugins;

impl Plugins {
    pub(crate) const ID: ExtensionId = ExtensionId::new("plugins");

    /// The factory the composition root lists.
    pub(crate) fn factory() -> ExtensionFactory {
        Box::new(|_| Arc::new(Self))
    }
}

fn can_update_plugins(_: &AgentRuntime) -> bool {
    cfg!(feature = "plugin-loaders")
}

pub(crate) struct UpdatePlugins;

impl Method for UpdatePlugins {
    const NAME: &'static str = "querymt/updatePlugins";
    // The parameters were never read.
    type Params = serde::de::IgnoredAny;
    type Reply = serde_json::Value;
}

/// The reply as a value, with the serialization error the wire has.
#[cfg(feature = "plugin-loaders")]
fn reply_value<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, Error> {
    serde_json::to_value(value).map_err(|e| {
        Error::from(querymt_agent_runtime::error::AgentError::Serialization(
            e.to_string(),
        ))
    })
}

async fn serve_update_plugins(
    _: &Plugins,
    cx: CallCx<'_>,
    _: serde::de::IgnoredAny,
) -> Result<serde_json::Value, Error> {
    #[cfg(feature = "plugin-loaders")]
    {
        let registry = cx.runtime().config.provider.plugin_registry();
        let results = crate::plugin_update::update_all_plugins(&registry, None).await;
        reply_value(&serde_json::json!({ "results": results }))
    }

    #[cfg(not(feature = "plugin-loaders"))]
    {
        let _ = cx;
        Err(Error::method_not_found())
    }
}

impl Extension for Plugins {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        // Listed when the runtime can update provider plugins; a build
        // without the plugin loaders serves it and answers method-not-found.
        b.method::<UpdatePlugins, _, _>(&self, serve_update_plugins)
            .when(can_update_plugins);
        Ok(())
    }
}
