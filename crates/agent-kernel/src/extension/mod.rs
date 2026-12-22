//! The extension contract: how a feature is composed into the agent runtime.
//!
//! An [`Extension`] is a value built by the composition root from its
//! configuration. It installs its contributions once, before any session
//! exists, on an [`AgentRuntimeBuilder`]. A contribution has one of four
//! shapes:
//!
//! | Shape | What it is |
//! |---|---|
//! | Call | a name with exactly one handler: an extension [`Method`] or [`Notification`] |
//! | Port | a kernel trait that the kernel or another extension asks at run time; a single port has at most one provider, a list port has its providers in contribution order ([`Ports`]) |
//! | Stage | a typed event raised at a fixed point; handlers run in two phases, [`Phase::Decide`] then [`Phase::Enrich`] ([`Handles`]) |
//! | Existing | tools and middleware, registered as before |
//!
//! There are two orders, and a change to one cannot change the other. The
//! *contribution order* is the order in which the composition root installs
//! the extensions; it decides the order of the providers of a list port and
//! of the handlers within one phase of a stage. The *lifecycle order* is
//! computed from what each extension declares in [`Extension::after`]; it
//! decides when `start` runs, with the contribution order as the tie-break,
//! and `stop` runs in the reverse.
//!
//! # Example
//!
//! An extension that serves a method, provides a port and handles a stage:
//!
//! ```
//! use async_trait::async_trait;
//! use querymt_agent_core::stage::{Stage, StageError, StageOutcome};
//! use querymt_agent_kernel::acp::protocol::Error;
//! use querymt_agent_kernel::extension::{
//!     AgentRuntimeBuilder, CallCx, Extension, ExtensionId, Handles, InstallError, Method,
//!     ModelSource, Phase, RefreshBudget, SourceRefresh, StageCx,
//! };
//! use querymt_agent_kernel::{AgentRuntime, KernelContext};
//! use querymt_agent_protocol_types::models::ModelEntry;
//! use std::sync::Arc;
//!
//! // A method: its name, parameters and reply are written once.
//! struct Ping;
//! #[derive(serde::Deserialize)]
//! struct PingParams { word: String }
//! #[derive(serde::Serialize)]
//! struct PingReply { echoed: String }
//! impl Method for Ping {
//!     const NAME: &'static str = "example/ping";
//!     type Params = PingParams;
//!     type Reply = PingReply;
//! }
//!
//! // A stage: the data of a point and what its handlers may decide there.
//! struct Greeting { name: String }
//! #[derive(Default)]
//! struct GreetingOutcome { text: Option<String> }
//! impl StageOutcome for GreetingOutcome {}
//! impl Stage for Greeting {
//!     type Outcome = GreetingOutcome;
//!     const NAME: &'static str = "example.greeting";
//! }
//!
//! struct Example;
//!
//! impl Example {
//!     // The handler of the method: an `async fn` whose future is `Send`.
//!     async fn ping(&self, _cx: CallCx<'_>, params: PingParams) -> Result<PingReply, Error> {
//!         Ok(PingReply { echoed: params.word })
//!     }
//! }
//!
//! // A port: the models this extension offers.
//! #[async_trait]
//! impl ModelSource for Example {
//!     fn epoch(&self) -> u64 { 0 }
//!     fn withdrawals(&self) -> u64 { 0 }
//!     fn force_refresh(&self) {}
//!     async fn refresh(&self, _: RefreshBudget) -> Option<SourceRefresh> {
//!         Some(SourceRefresh::of(0, vec![ModelEntry::catalog("example", "model-1")]))
//!     }
//! }
//!
//! // A handler of the stage; `Decide` is the default phase.
//! #[async_trait]
//! impl Handles<Greeting> for Example {
//!     fn phase(&self) -> Phase { Phase::Enrich }
//!     async fn handle(
//!         &self,
//!         _cx: &StageCx<'_>,
//!         stage: &Greeting,
//!         out: &mut GreetingOutcome,
//!     ) -> Result<(), StageError> {
//!         out.text = Some(format!("hello, {}", stage.name));
//!         Ok(())
//!     }
//! }
//!
//! #[async_trait]
//! impl Extension for Example {
//!     fn id(&self) -> ExtensionId { ExtensionId::new("example") }
//!
//!     fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
//!         b.method::<Ping, _, _>(&self, Self::ping);
//!         b.ports().model_source(self.clone());
//!         b.handler::<Greeting>(self);
//!         Ok(())
//!     }
//! }
//!
//! // Compose it. from_config_with installs the kernel's own extensions,
//! // then the ones the factories listed here build, in that order, once.
//! // An InstallError (a clash of two extensions, a required port that
//! // nobody provides) is not returned: from_config_with panics. Calls
//! // then go through the runtime.
//! async fn serve(config: Arc<KernelContext>) -> Result<(), Box<dyn std::error::Error>> {
//!     let runtime = Arc::new(AgentRuntime::from_config_with(
//!         config,
//!         vec![Box::new(|_env| Arc::new(Example))],
//!     ));
//!     assert_eq!(runtime.ports().model_sources().len(), 1);
//!     runtime.start_extensions().await?;
//!
//!     let params = serde_json::value::to_raw_value(&serde_json::json!({ "word": "hi" }))?;
//!     let reply = runtime
//!         .call_extension_method("example/ping", &params, &Default::default())
//!         .await?;
//!     assert_eq!(reply["echoed"], "hi");
//!
//!     let out = runtime
//!         .raise(&StageCx::new(&runtime), Greeting { name: "world".into() })
//!         .await?;
//!     assert_eq!(out.text.as_deref(), Some("hello, world"));
//!
//!     runtime.shutdown().await; // stops the extensions first
//!     Ok(())
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Stopping
//!
//! Each `stop` has a deadline, 5 s by default, and the whole shutdown has a
//! cap, 15 s by default; both are set on the builder. An extension still
//! stopping at its deadline is logged and its `stop` future moves to a
//! detached task and runs on: it is not dropped. A port keeps answering after
//! its provider stopped, with the answer of a missing provider for a lookup
//! and with a refusal for a call, and never waits.
#![warn(missing_docs, unreachable_pub)]

mod builder;
mod builtin_command;
mod command_catalog;
mod contract;
mod delegation_peers;
mod endpoint_connect;
mod endpoint_resolver;
mod env;
mod error;
pub mod hook_stages;
mod ids;
mod installed;
mod lifecycle;
pub(crate) mod local_models;
mod member_installer;
mod member_runtimes;
mod model_selection;
mod model_source;
mod ports;
pub(crate) mod profile_binding;
mod profile_host;
mod prompt_expansion;
mod provider_route;
mod raw;
mod report;
mod router;
mod runtime;
mod schedule_control;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    not(test),
    expect(clippy::allow_attributes, reason = "fires in some build configs only")
)]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "unused in some build configs")
)]
pub mod scripted_commands_tests;
#[cfg(test)]
mod scripted_stage_handler_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(
    not(test),
    expect(clippy::allow_attributes, reason = "fires in some build configs only")
)]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "unused in some build configs")
)]
pub mod scripted_stage_tests;
mod session_endpoint;
mod session_host;
mod session_observer;
mod session_placement;
mod session_tools;
mod stage;
mod state;
mod turn_ports;
mod turn_principal;

pub use builder::AgentRuntimeBuilder;
pub use builtin_command::BuiltinCommandHandler;
pub use command_catalog::{CommandCatalog, append_builtins};
pub use contract::{After, Extension, WeakAgentRuntime};
pub use delegation_peers::{MeshAttach, PeerRouting, RoutingTable};
pub use endpoint_connect::{
    ConnectedRemoteSession, RemoteConnectOutcome, RemoteSessionConnectError,
};
pub use endpoint_resolver::{
    AcpRemoteQuery, DeleteHold, EndpointResolver, InstalledEndpoint, NewRemoteSchedule,
    RemoteSessionOwner, SessionOwnerLookupError,
};
pub use env::{ExtensionEnv, ExtensionFactory};
pub use error::{ExtensionError, InstallError};
pub use ids::{ExtensionId, PortId};
#[cfg(any(test, feature = "test-support"))]
pub use installed::InstalledExtensions;
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use installed::InstalledExtensions;
pub use local_models::{LocalModels, ResolvedPeerRecipe};
pub use member_installer::{MemberBuilder, MemberInstaller};
pub use member_runtimes::MemberRuntimes;
pub(crate) use model_selection::reported_model_id;
pub use model_selection::{
    ModelBinding, ModelSelection, ModelSelectionRequest, SelectionAnswer, SelectionRejection,
};
pub use model_source::{
    ModelSource, RefreshBudget, RemoteModelAvailability, RemoteModelEnumerator, SourceRefresh,
};
pub use ports::{Ports, PortsMut};
pub use profile_host::ProfileHost;
pub use prompt_expansion::{Expansion, PromptExpansion, SteerRejection};
pub use provider_route::ProviderRoute;
/// The glance of a session, which `EndpointResolver::remote_reference_glance` answers.
pub use querymt_agent_protocol_types::session::reference::SessionGlance;
pub use raw::{RawParams, RawReply};
pub use report::ReportParts;
pub use router::{
    CallCx, Method, MethodHandler, MethodRegistration, MethodScope, NoForward, Notification,
    Notifier,
};
pub use schedule_control::{ScheduleAction, ScheduleControl};
pub use session_endpoint::{RemoteActorKey, SessionEndpoint};
pub use session_host::{HostedSession, SessionHost};
pub use session_observer::SessionObserver;
pub use session_placement::{
    ForkPlan, ForkSource, LoadedSession, NewSession, Placement, SessionPlacement,
};
pub(crate) use session_tools::SessionExt;
pub use session_tools::{SessionEmitter, SessionTools, SessionToolsCx};
#[cfg(any(test, feature = "test-support"))]
pub use stage::StageSlot;
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use stage::StageSlot;
#[cfg(any(test, feature = "test-support"))]
pub use stage::StageTable;
pub use stage::handler_cause;
pub use stage::{Handles, Phase, StageCx};
pub use state::RuntimeState;
#[cfg(any(test, feature = "test-support"))]
pub use turn_ports::TurnPorts;
#[cfg(any(test, feature = "test-support"))]
pub use turn_ports::TurnPortsSlot;
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use turn_ports::TurnPortsSlot;
// Kernel contract: the production code of `querymt-agent-mesh` and `querymt-agent-scheduler` names `OriginId` and `TurnPolicy`.
pub use turn_principal::{
    InteractionCheck, InteractionScope, OriginId, PrincipalReach, TurnPolicy, TurnPrincipal,
};
