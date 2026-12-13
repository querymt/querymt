//! What a root's delegation side gives the runtime about its members: the
//! `MemberRuntimes` port (the kernel's walks over members, the roster's
//! descriptions and the delegate model overrides), the `initialize` `_meta`
//! block that lists the delegation targets, and the `SessionHost` of the
//! built members (design D3, deviations.md DEV-91 point 2, DEV-100). The
//! roster and the override store are read here, so the kernel names neither.

use crate::roster::AgentRoster;
use querymt_agent_core::delegation::model_overrides::DelegateModelOverrideStore;
use querymt_agent_core::delegation::roster::AgentInfo;
use querymt_agent_runtime::acp::protocol::Error;
use querymt_agent_runtime::agent::LocalAgentHandle;
use querymt_agent_runtime::agent::session_registry::SessionRegistry;
use querymt_agent_runtime::extension::{
    AgentRuntimeBuilder, Extension, ExtensionEnv, ExtensionId, HostedSession, InstallError,
    MemberRuntimes, SessionHost,
};
use std::sync::Arc;
use tokio::sync::Mutex;

/// The roster and the override store of a runtime, kept in its state so that
/// the delegation side finds them from the handle (`roster_of`).
pub(crate) struct RosterSlot {
    roster: Arc<AgentRoster>,
}

/// The roster of the runtime `handle`, when it is a root that has one.
pub fn roster_of(handle: &LocalAgentHandle) -> Option<Arc<AgentRoster>> {
    handle
        .runtime_state()
        .get::<RosterSlot>()
        .map(|slot| slot.roster.clone())
}

/// The delegate model overrides of the runtime `handle`, through its
/// member-runtimes port (tests outside this crate read them here).
#[cfg(any(test, feature = "test-support"))]
pub fn model_overrides_of(handle: &LocalAgentHandle) -> Option<DelegateModelOverrideStore> {
    handle.delegate_model_overrides()
}

/// The members of a runtime that has a roster, as the runtime's ports list
/// them: the built ones (`built`), one by roster id, built on first use
/// (`local`), the descriptions of all of them (`infos`) and the delegate
/// model overrides of the runtime.
struct RosterMembers {
    roster: Arc<AgentRoster>,
    overrides: DelegateModelOverrideStore,
}

impl RosterMembers {
    /// The delegation targets of the `initialize` `_meta`: `None` when the
    /// roster has no member.
    fn delegation_meta(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        let snapshot = self.roster.snapshot();
        if snapshot.is_empty() {
            return None;
        }
        let agents: Vec<&AgentInfo> = snapshot.iter().map(|member| member.info()).collect();

        let delegation_value = serde_json::json!({
            "version": "1",
            "available": true,
            "agents": agents.iter().map(|agent| {
                serde_json::json!({
                    "id": agent.id.as_str(),
                    "name": agent.name,
                    "description": agent.description,
                    "capabilities": agent.capabilities,
                })
            }).collect::<Vec<_>>()
        });

        let mut meta = serde_json::Map::new();
        meta.insert("mt.query.agent.delegation".to_string(), delegation_value);
        Some(meta)
    }
}

impl MemberRuntimes for RosterMembers {
    fn built(&self) -> Vec<Arc<LocalAgentHandle>> {
        self.roster.snapshot().built_local().cloned().collect()
    }

    fn local(&self, id: &str) -> Option<Arc<LocalAgentHandle>> {
        self.roster.local_member(id)
    }

    fn infos(&self) -> Vec<AgentInfo> {
        self.roster.snapshot().infos().cloned().collect()
    }

    // This is profile configuration, not a resolved Mesh route or historical
    // execution identity. Listing a member never builds it.
    fn configured_model_id(&self, id: &str) -> Option<String> {
        let snapshot = self.roster.snapshot();
        let config = snapshot.get(id)?.llm_params()?;
        Some(format!(
            "{}/{}",
            config.provider.as_deref()?,
            config.model.as_deref()?
        ))
    }

    fn model_overrides(&self) -> Option<DelegateModelOverrideStore> {
        Some(self.overrides.clone())
    }
}

/// Resolves a session that lives in a built local member of this runtime
/// (`LocalAgentHandle::member_hosting_session`).
struct MemberSessionHost {
    registry: Arc<Mutex<SessionRegistry>>,
    members: Arc<RosterMembers>,
}

#[async_trait::async_trait]
impl SessionHost for MemberSessionHost {
    async fn resolve(&self, session_id: &str) -> Result<Option<HostedSession>, Error> {
        Ok(self.resolve_loaded(session_id).await)
    }

    async fn resolve_loaded(&self, session_id: &str) -> Option<HostedSession> {
        if self.registry.lock().await.get(session_id).is_some() {
            return None;
        }
        for member in self.members.built() {
            if member.registry.lock().await.get(session_id).is_some() {
                let mut hosted = HostedSession::new(member.clone());
                hosted.agent_id.clone_from(&member.config.provider.agent_id);
                return Some(hosted);
            }
        }
        None
    }
}

/// Provides the member-runtimes port, the `initialize` `_meta` block and the
/// `SessionHost` of the built members. The composition root lists it for
/// every runtime that has a roster, whether or not delegation is enabled: a
/// root with delegation disabled keeps its `_meta` block and its agent list,
/// and its members are still shut down through the port.
pub(crate) struct DelegationMembers {
    host: Arc<MemberSessionHost>,
    members: Arc<RosterMembers>,
}

impl DelegationMembers {
    pub(crate) fn of(
        env: &ExtensionEnv,
        roster: Arc<AgentRoster>,
        overrides: DelegateModelOverrideStore,
    ) -> Self {
        Self::with_slot(env, roster, overrides, true)
    }

    /// `publish_slot` false leaves `roster_of` empty for the runtime: the
    /// extension then serves the roster methods for profile-addressed
    /// requests only (fixtures of a root that has no roster of its own).
    fn with_slot(
        env: &ExtensionEnv,
        roster: Arc<AgentRoster>,
        overrides: DelegateModelOverrideStore,
        publish_slot: bool,
    ) -> Self {
        if publish_slot {
            env.state.get_or_init(|| RosterSlot {
                roster: roster.clone(),
            });
        }
        let members = Arc::new(RosterMembers { roster, overrides });
        Self {
            host: Arc::new(MemberSessionHost {
                registry: env.registry.clone(),
                members: members.clone(),
            }),
            members,
        }
    }
}

/// The factory the composition root lists, for fixtures that build a handle
/// over a roster without `build_root`.
#[cfg(any(test, feature = "test-support"))]
pub fn members_factory(
    roster: Arc<AgentRoster>,
) -> querymt_agent_runtime::extension::ExtensionFactory {
    members_factory_with(roster, DelegateModelOverrideStore::default())
}

/// [`members_factory`] for a root that has no roster of its own: the runtime
/// answers `roster_of` with `None` and serves `querymt/agents/*` for the
/// requests that name a profile.
#[cfg(any(test, feature = "test-support"))]
pub fn members_factory_without_root_roster(
    roster: Arc<AgentRoster>,
) -> querymt_agent_runtime::extension::ExtensionFactory {
    Box::new(move |env| {
        Arc::new(DelegationMembers::with_slot(
            env,
            roster.clone(),
            DelegateModelOverrideStore::default(),
            false,
        ))
    })
}

/// [`members_factory`] over an override store the fixture shares with its
/// orchestrator.
#[cfg(any(test, feature = "test-support"))]
pub fn members_factory_with(
    roster: Arc<AgentRoster>,
    overrides: DelegateModelOverrideStore,
) -> querymt_agent_runtime::extension::ExtensionFactory {
    Box::new(move |env| {
        Arc::new(DelegationMembers::of(
            env,
            roster.clone(),
            overrides.clone(),
        ))
    })
}

impl Extension for DelegationMembers {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("members")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().session_host(self.host.clone());
        b.ports().member_runtimes(self.members.clone());
        crate::ext_roster::install_roster_methods(&self, b)?;
        // Read on every `extension_report()`, so the roster is read at
        // `initialize` time.
        let members = self.members.clone();
        b.report(move |parts, _| {
            if let Some(meta) = members.delegation_meta() {
                parts.initialize_meta.extend(meta);
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::LLMParams;
    use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;
    use querymt_agent_runtime::session::sqlite_storage::SqliteStorage;
    use querymt_agent_runtime::test_utils::helpers::empty_plugin_registry;

    /// A handle over a configuration, with the given factories.
    async fn handle_with(
        factories: impl FnOnce(
            Arc<AgentRoster>,
        ) -> Vec<querymt_agent_runtime::extension::ExtensionFactory>,
    ) -> (Arc<LocalAgentHandle>, tempfile::TempDir) {
        let (registry, dir) = empty_plugin_registry().expect("empty plugin registry");
        let registry = Arc::new(registry);
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let config = Arc::new(
            AgentConfigBuilder::new(
                registry.clone(),
                storage.clone(),
                LLMParams::new().provider("mock").model("mock"),
            )
            .build(),
        );
        let roster = crate::roster::test_roster_on(registry, storage);
        let handle = LocalAgentHandle::from_config_with(config, factories(roster));
        (Arc::new(handle), dir)
    }

    /// What `LocalAgentHandle::{member_infos, configured_member_model_id,
    /// delegate_model_overrides}` answer for a runtime no extension provides
    /// the port for: the replies of an empty roster and an empty store. The
    /// delegate-model handlers of `ext_profiles.rs` and
    /// `handle_ext_profile_agents` read exactly these three, and an absent
    /// store is read as an empty one (`list_parent_routes`, `get_route`) and
    /// written as a fresh one, which is what a runtime without a roster gave
    /// before the two fields left the configuration.
    #[tokio::test]
    async fn a_runtime_without_the_member_runtimes_port_answers_as_an_empty_roster_and_store() {
        let (handle, _dir) = handle_with(|_| Vec::new()).await;
        assert!(roster_of(&handle).is_none());
        assert!(handle.member_infos().is_empty());
        assert_eq!(handle.configured_member_model_id("coder"), None);
        assert!(handle.delegate_model_overrides().is_none());
        assert!(handle.local_members().is_empty());
        assert!(handle.extension_report().initialize_meta.is_empty());
    }

    /// The same three answers when the port is provided over an empty roster
    /// (a root with no delegate): nothing is listed, the store is empty.
    #[tokio::test]
    async fn a_runtime_with_an_empty_roster_lists_no_member_and_has_an_empty_store() {
        let (handle, _dir) = handle_with(|roster| vec![members_factory(roster)]).await;
        assert!(roster_of(&handle).is_some());
        assert!(handle.member_infos().is_empty());
        assert_eq!(handle.configured_member_model_id("coder"), None);
        let store = handle
            .delegate_model_overrides()
            .expect("the provider keeps a store");
        assert!(store.list_parent_routes("any").await.is_empty());
        assert!(handle.extension_report().initialize_meta.is_empty());
    }

    #[tokio::test]
    async fn agent_without_roster_has_none() {
        let (handle, _dir) = handle_with(|_| Vec::new()).await;
        assert!(roster_of(&handle).is_none());
    }

    #[tokio::test]
    async fn build_delegation_meta_empty_registry_returns_none() {
        let (handle, _dir) = handle_with(|roster| vec![members_factory(roster)]).await;
        assert!(handle.extension_report().initialize_meta.is_empty());
    }

    /// The infos come in the roster's order and nothing is built to list
    /// them, and the store is the one the provider was given.
    #[tokio::test]
    async fn infos_list_every_member_in_roster_order_and_build_none() {
        use crate::roster::{Member, MemberOrigin};
        let overrides = DelegateModelOverrideStore::default();
        let (handle, _dir) = handle_with(|roster| {
            let spec = |id: &str| {
                querymt_agent_runtime::config::MemberBuildSpec::new(
                    crate::roster::AgentId::try_from(id).unwrap(),
                )
            };
            for id in ["writer", "alpha"] {
                let info = crate::test_utils::agent_info(id);
                roster
                    .add(Member::pending(info, MemberOrigin::Config, spec(id)))
                    .unwrap();
            }
            vec![members_factory_with(roster, overrides.clone())]
        })
        .await;
        let ids: Vec<String> = handle
            .member_infos()
            .iter()
            .map(|info| info.id.to_string())
            .collect();
        let roster = roster_of(&handle).unwrap();
        let expected: Vec<String> = roster
            .snapshot()
            .infos()
            .map(|info| info.id.to_string())
            .collect();
        assert_eq!(ids, expected);
        assert_eq!(ids.len(), 2);
        assert!(handle.local_members().is_empty(), "no member was built");
        overrides
            .set(
                "s",
                "writer",
                crate::DelegateModelOverride {
                    model_id: "m/x".into(),
                    node_id: None,
                },
            )
            .await;
        assert!(
            handle
                .delegate_model_overrides()
                .unwrap()
                .get("s", "writer")
                .await
                .is_some()
        );
    }
}
