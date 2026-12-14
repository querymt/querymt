use querymt_agent_protocol_types::capabilities::CapabilitiesInfo;

/// The report: what the router lists, and what the extensions say about
/// themselves (design D4).
pub fn get_capabilities(agent: &crate::AgentRuntime) -> CapabilitiesInfo {
    let parts = agent.extension_report();
    CapabilitiesInfo {
        querymt_control_version: 1,
        agent: parts.agent,
        transport: parts.transport,
        features: parts.features,
        methods: agent
            .listed_extension_methods()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        notifications: agent
            .listed_extension_notifications()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        mesh_access_version: parts.mesh_access_version,
        elicitation_recovery: parts.elicitation_recovery,
    }
}

#[cfg(test)]
mod tests {
    /// Covers session-mcp-servers / Capability is advertised.
    #[tokio::test]
    async fn capability_is_advertised() {
        let agent = crate::test_utils::TestAgent::new().await;
        let capabilities = super::get_capabilities(&agent.handle);
        let wire = serde_json::to_value(&capabilities).expect("serializes");
        assert_eq!(wire["features"]["session_mcp_replace"], true);

        // An older agent does not send the flag; clients read it as absent.
        let mut old = wire;
        old["features"]
            .as_object_mut()
            .expect("features")
            .remove("session_mcp_replace");
        let parsed: super::CapabilitiesInfo = serde_json::from_value(old).expect("old payload");
        assert!(!parsed.features.session_mcp_replace);
    }

    /// Covers model-recipe-sessions / Capabilities list the recipe methods.
    #[tokio::test]
    async fn capabilities_list_the_recipe_methods() {
        let agent = crate::test_utils::TestAgent::new()
            .await
            .with_extensions(crate::agent::handle::ext_providers::extensions());
        let capabilities = super::get_capabilities(&agent.handle);
        for method in [
            "preview",
            "add",
            "remove",
            "get",
            "trustProvider",
            "download",
            "cancelDownload",
        ] {
            let name = format!("querymt/recipes/{method}");
            assert!(capabilities.methods.contains(&name), "{name}");
        }
        assert!(
            capabilities
                .notifications
                .contains(&"querymt/recipes/downloadProgress".to_string())
        );
    }

    /// Covers session-tool-inventory / Inventory is advertised, through the
    /// extension method a client calls.
    #[tokio::test]
    async fn inventory_is_advertised() {
        use crate::send_agent::SendAgent;
        let agent = crate::test_utils::TestAgent::new().await;
        let response = agent
            .handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                "querymt/capabilities",
                std::sync::Arc::from(
                    serde_json::value::RawValue::from_string("{}".into()).unwrap(),
                ),
            ))
            .await
            .expect("capabilities");
        let wire: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();

        let has = |list: &str, name: &str| {
            wire[list]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry == name)
        };
        assert!(has("methods", "querymt/session/tools"));
        assert!(has("notifications", "querymt/session/toolsChanged"));
    }
}
