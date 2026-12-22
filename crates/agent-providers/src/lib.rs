// Lint guardrails (see "Lint guardrails" in AGENTS.md; thresholds in clippy.toml).
// Suppress with `#[expect(.., reason = "..")]`, never `#[allow]`: an `expect` fails
// the build once the code no longer needs it, so the suppressions only shrink.
#![warn(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::dbg_macro,
    clippy::multiple_inherent_impl,
    clippy::todo
)]
#![cfg_attr(
    not(test),
    warn(
        clippy::excessive_nesting,
        clippy::fn_params_excessive_bools,
        clippy::large_futures,
        clippy::struct_excessive_bools,
        clippy::too_many_lines
    )
)]
#![warn(unreachable_pub)]
//! The composition of the providers package (task 8.7, deviations.md
//! DEV-131 point 7): the auth, models and recipes extensions the composition
//! root lists for a root runtime, and the installer that gives a derived member
//! the same three.
//!
//! The two services the extensions share (the model inventory and the OAuth
//! service) are built once per runtime, from the runtime's configuration, and
//! kept in the runtime's state map, where [`ModelInventory::of`] finds the
//! inventory of a runtime.

pub mod auth;
pub(crate) mod ext_auth;
pub(crate) mod ext_models;
pub(crate) mod ext_recipes;
pub mod model_inventory;
pub mod model_registry;
pub(crate) mod recipe_downloads;
pub use ext_models::{MODELS_CHANGED_REASON_REFRESH_COMPLETED, ModelsChangedNotification};
pub mod recipes;
#[cfg(test)]
mod served_tests;

use crate::auth::service::OAuthService;
use crate::ext_auth::Auth;
use crate::ext_models::{LocalModelsPort, Models};
use crate::ext_recipes::{RecipeState, Recipes};
use crate::model_inventory::ModelInventory;
use querymt_agent_kernel::extension::{
    ExtensionEnv, ExtensionFactory, InstallError, LocalModels, MemberBuilder, MemberInstaller,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The condition of a method every runtime serves.
pub(crate) fn always(_: &querymt_agent_kernel::agent::AgentRuntime) -> bool {
    true
}

/// The reply value of a typed method: the serialization of `value`, with the
/// error the kernel's `ext_json_response` gives.
pub(crate) fn reply_value<T: serde::Serialize>(
    value: &T,
) -> Result<serde_json::Value, agent_client_protocol::Error> {
    serde_json::to_value(value).map_err(|e| {
        agent_client_protocol::Error::from(querymt_agent_kernel::error::AgentError::Serialization(
            e.to_string(),
        ))
    })
}

/// What the auth and models extensions of one runtime share.
pub(crate) struct ProvidersState {
    pub(crate) inventory: ModelInventory,
    pub(crate) oauth: OAuthService,
    /// Whether the models part started (see [`Self::start_models`]).
    models_started: AtomicBool,
}

impl ProvidersState {
    /// Gives the inventory the runtime's model sources and starts the
    /// announcer of catalog changes, once: when the runtime starts its
    /// extensions, or when a derived member (never started) is built.
    pub(crate) fn start_models(&self, runtime: &Arc<querymt_agent_kernel::agent::AgentRuntime>) {
        if !self.models_started.swap(true, Ordering::AcqRel) {
            crate::ext_models::start_models(&self.inventory, runtime);
        }
    }

    /// The state of the runtime `env` belongs to, made on first use.
    pub(crate) fn of(env: &ExtensionEnv) -> Arc<Self> {
        // Read before `get_or_init`: its closure must not call back into the map.
        #[cfg(feature = "oauth")]
        let profiles = env
            .state
            .get::<querymt_agent_kernel::agent::handle::ProfileRuntimeSlot>();
        env.state.get_or_init(|| {
            let inventory = ModelInventory::new(env.config.clone());
            let oauth = OAuthService::new(
                env.config.clone(),
                inventory.clone(),
                Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
                Arc::new(tokio::sync::Mutex::new(None)),
            );
            // MCP logins also cover the servers of profiles installed later.
            #[cfg(feature = "oauth")]
            let oauth = match &profiles {
                Some(profiles) => oauth.with_profile_slot((**profiles).clone()),
                None => oauth,
            };
            Self {
                inventory,
                oauth,
                models_started: AtomicBool::new(false),
            }
        })
    }
}

impl ModelInventory {
    /// The model inventory of `runtime`, when the models extension is
    /// installed in it.
    #[must_use]
    pub fn of(runtime: &querymt_agent_kernel::agent::AgentRuntime) -> Option<ModelInventory> {
        runtime
            .runtime_state()
            .get::<ProvidersState>()
            .map(|state| state.inventory.clone())
    }
}

/// The inventory's models (the node's and the peers'), after a waited refresh
/// when there are none, and the local models enumerated from config when that
/// is still empty; `None` gives an empty list.
pub async fn models_or_enumerate_local(
    config: &querymt_agent_kernel::agent::agent_config::KernelContext,
    inventory: Option<&ModelInventory>,
) -> Vec<crate::model_registry::ModelEntry> {
    let Some(inventory) = inventory else {
        return Vec::new();
    };
    let models = inventory.models_or_refresh().await;
    if models.is_empty() {
        return crate::model_registry::enumerate_local_models(config).await;
    }
    models
}

fn auth_factory() -> ExtensionFactory {
    Box::new(|env| Arc::new(Auth::new(ProvidersState::of(env).oauth.clone())))
}

fn models_factory() -> ExtensionFactory {
    Box::new(|env| {
        let state = ProvidersState::of(env);
        // What the kernel's `AgentRuntime::local_models` hands the mesh.
        env.state.get_or_init::<Arc<dyn LocalModels>>(|| {
            Arc::new(LocalModelsPort::new(
                state.inventory.clone(),
                state.oauth.clone(),
            ))
        });
        Arc::new(Models::new(state.inventory.clone()))
    })
}

fn recipes_factory(gives_members: bool) -> ExtensionFactory {
    Box::new(move |env| {
        let recipes = Recipes::new(&env.config.provider);
        Arc::new(if gives_members {
            recipes.giving_members()
        } else {
            recipes
        })
    })
}

/// The extensions of a root runtime, in the order the in-place composition
/// listed them: auth, models, recipes. The recipes extension registers the
/// installer that gives the members the root derives the same three.
#[must_use]
pub fn extensions() -> Vec<ExtensionFactory> {
    vec![auth_factory(), models_factory(), recipes_factory(true)]
}

/// What a member gets of the providers package: the three extensions, and the
/// parent's recipe service.
pub(crate) struct ProvidersMember {
    pub(crate) parent: Arc<RecipeState>,
}

impl MemberInstaller for ProvidersMember {
    fn install_member(
        &self,
        _member: &querymt_agent_config::config::MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if let Some(service) = self.parent.service() {
            let provider = Arc::clone(builder.config_mut().provider());
            RecipeState::of(&provider).set(service, &provider.plugin_registry());
        }
        builder.extension(auth_factory());
        builder.extension(models_factory());
        builder.extension(recipes_factory(false));
        // A member is not started: its inventory gets its sources (the
        // mesh's) and its announcer once it is built, as the kernel gave
        // them at construction before the cut.
        builder.after_build(|member| {
            if let Some(state) = member.runtime_state().get::<ProvidersState>() {
                state.start_models(member);
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_kernel::extension::{
        AgentRuntimeBuilder, Extension, ExtensionId, ModelSource, RefreshBudget, SourceRefresh,
    };
    use querymt_agent_protocol_types::models::ModelEntry;

    /// A model source that lists one model.
    struct OneModel;

    #[async_trait::async_trait]
    impl ModelSource for OneModel {
        fn epoch(&self) -> u64 {
            0
        }
        fn withdrawals(&self) -> u64 {
            0
        }
        fn force_refresh(&self) {}
        async fn refresh(&self, _: RefreshBudget) -> Option<SourceRefresh> {
            Some(SourceRefresh::of(
                0,
                vec![ModelEntry::catalog("example", "model-1")],
            ))
        }
    }

    /// An extension that registers [`OneModel`] and, in the root, gives a
    /// member the same (as the mesh does).
    struct Sourced {
        gives_members: bool,
    }

    struct SourcedMember;

    impl MemberInstaller for SourcedMember {
        fn install_member(
            &self,
            _member: &querymt_agent_config::config::MemberBuildSpec,
            builder: &mut MemberBuilder,
        ) -> Result<(), InstallError> {
            builder.extension(Box::new(|_| {
                Arc::new(Sourced {
                    gives_members: false,
                })
            }));
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl Extension for Sourced {
        fn id(&self) -> ExtensionId {
            ExtensionId::new("sourced")
        }
        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            b.ports().model_source(Arc::new(OneModel));
            if self.gives_members {
                b.ports().member_installer(Arc::new(SourcedMember));
            }
            Ok(())
        }
    }

    /// A derived member is not started, and its inventory still lists the
    /// models of its sources, as every runtime's did when the kernel gave
    /// the inventory its sources at construction.
    #[tokio::test]
    async fn a_derived_member_lists_the_models_of_its_sources() {
        use querymt_agent_kernel::agent::derive_member::{MemberBase, derive_member};

        let mut extensions = extensions();
        extensions.push(Box::new(|_| {
            Arc::new(Sourced {
                gives_members: true,
            })
        }));
        let agent = querymt_agent_kernel::test_utils::TestAgent::new()
            .await
            .with_extensions(extensions);
        let base = MemberBase {
            plugin_registry: agent.config.provider.plugin_registry(),
            storage: Arc::new(
                querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
                    ":memory:".into(),
                )
                .await
                .unwrap(),
            ),
            event_fanout: Arc::new(querymt_agent_services::event_fanout::EventFanout::new()),
            snapshot_policy: querymt_agent_core::config::execution::SnapshotPolicy::None,
        };
        let mut spec =
            querymt_agent_config::config::MemberBuildSpec::new("coder".try_into().unwrap());
        spec.llm_config = Some(querymt::LLMParams::new().provider("mock").model("mock"));
        let member = derive_member(&spec, &base, agent.handle.ports().member_installers()).unwrap();

        let (_, models, _) = ModelInventory::of(&member)
            .expect("the member has the models extension")
            .refresh_snapshot(true)
            .await;
        assert!(
            models.iter().any(|entry| entry.id == "example/model-1"),
            "{models:?}"
        );
    }
}

/// Log and tracing targets come from module paths. The providers' paths start with
/// `querymt_agent_providers` since task 8.7, so a bare `querymt_agent=debug` filter keeps
/// matching them (`env_logger` and `tracing_subscriber::EnvFilter` match targets by string
/// prefix), while a filter written against the old `querymt_agent_kernel::model_inventory`
/// (or `::auth`, `::session::recipes`) path no longer does.
#[cfg(test)]
mod log_target_tests {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;

    const PROVIDERS_PATH: &str = module_path!();

    fn inventory_target() -> String {
        // The module path of `model_inventory`, where the inventory logs.
        let parent = PROVIDERS_PATH
            .strip_suffix("::log_target_tests")
            .expect("test module path ends with ::log_target_tests");
        format!("{parent}::model_inventory")
    }

    fn env_logger_enables(filter: &str, target: &str) -> bool {
        use log::Log;
        let logger = env_logger::Builder::new().parse_filters(filter).build();
        let metadata = log::Metadata::builder()
            .level(log::Level::Debug)
            .target(target)
            .build();
        logger.enabled(&metadata)
    }

    /// Evaluates `tracing::enabled!` at a fresh call site (tracing caches interest per call
    /// site) under an `EnvFilter` built from `$filter`.
    macro_rules! tracing_enables {
        ($filter:expr) => {{
            let subscriber = tracing_subscriber::registry().with(EnvFilter::new($filter));
            tracing::subscriber::with_default(subscriber, || {
                tracing::enabled!(target: PROVIDERS_PATH, tracing::Level::DEBUG)
            })
        }};
    }

    #[test]
    fn providers_log_targets_keep_querymt_agent_prefix() {
        assert!(
            PROVIDERS_PATH.starts_with("querymt_agent"),
            "providers log targets must keep the `querymt_agent` prefix, got {PROVIDERS_PATH}"
        );
        assert_eq!(PROVIDERS_PATH, "querymt_agent_providers::log_target_tests");
        assert_eq!(
            inventory_target(),
            "querymt_agent_providers::model_inventory"
        );
    }

    #[test]
    fn env_logger_filters_match_providers_targets() {
        let target = inventory_target();
        assert!(env_logger_enables("querymt_agent=debug", &target));
        assert!(env_logger_enables("querymt_agent_providers=debug", &target));
        assert!(env_logger_enables(
            "querymt_agent_providers::model_inventory=debug",
            &target
        ));
        // A filter written against the old runtime path no longer matches.
        assert!(!env_logger_enables(
            "querymt_agent_kernel::model_inventory=debug",
            &target
        ));
        assert!(!env_logger_enables("libp2p=debug", &target));
    }

    #[test]
    fn tracing_env_filters_match_providers_targets() {
        assert!(tracing_enables!("querymt_agent=debug"));
        assert!(tracing_enables!("querymt_agent_providers=debug"));
        assert!(!tracing_enables!(
            "querymt_agent_kernel::model_inventory=debug"
        ));
        assert!(!tracing_enables!("libp2p=debug"));
    }
}
