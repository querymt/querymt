//! The scheduler extension (design D14): the scheduler actor slot, the
//! `querymt/schedules/*` methods and the schedule management API
//! (`scheduler.rs`).
//!
//! Every method has typed `Params`, which the router parses. The invalid
//! parameters of all seven answer as the handlers did before: invalid-params
//! with `{"error": …}`, which is the router's default shape.

use crate::schedules::{
    CreateScheduleControlRequest, GetScheduleControlRequest, ListSchedulesControlRequest,
    ScheduleActionControlRequest, ScheduleActionResult, ScheduleListInfo,
};
use agent_client_protocol::Error;
use parking_lot::Mutex as ParkingMutex;
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::extension::{
    After, AgentRuntimeBuilder, CallCx, Extension, ExtensionEnv, ExtensionError, ExtensionFactory,
    ExtensionId, InstallError, Method, Notifier, PortId, WeakAgentRuntime,
};
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) type SchedulerHandleSlot = Arc<ParkingMutex<Option<crate::scheduler::SchedulerHandle>>>;

/// The scheduler extension. Owns the slot of the running scheduler actor,
/// `None` while scheduling is not enabled or the lease was not acquired.
pub struct Schedules {
    pub(crate) slot: SchedulerHandleSlot,
    /// Serializes first-start attempts so concurrent requests converge on one result.
    pub(crate) start_lock: tokio::sync::Mutex<()>,
    /// The schedule repository; `None` when the storage has none, and then
    /// no scheduler is started.
    pub(crate) repository:
        Option<Arc<dyn querymt_agent_kernel::session::repository::ScheduleRepository>>,
    pub(crate) config: Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
    pub(crate) registry: Arc<Mutex<querymt_agent_kernel::agent::session_registry::SessionRegistry>>,
    /// Whether a mesh is active, for a peer's schedule that is due; `None`
    /// in a build without the mesh.
    pub(crate) endpoints: Option<Arc<dyn querymt_agent_kernel::extension::EndpointResolver>>,
    /// Sends `querymt/schedules/changed`; set when the extension installs.
    notifier: std::sync::OnceLock<Notifier<SchedulesChanged>>,
    /// Set by `Extension::stop`: no scheduler is started again, so the port
    /// refuses a call at once after stop (design D2).
    pub(crate) stopped: std::sync::atomic::AtomicBool,
}

impl Schedules {
    pub(crate) const ID: ExtensionId = ExtensionId::new("schedules");

    /// The scheduler extension over a schedule repository (design D5). The
    /// scheduler it starts runs the sessions of `registry`.
    pub(crate) fn new(
        repository: Option<Arc<dyn querymt_agent_kernel::session::repository::ScheduleRepository>>,
        config: Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
        registry: Arc<Mutex<querymt_agent_kernel::agent::session_registry::SessionRegistry>>,
        endpoints: Option<Arc<dyn querymt_agent_kernel::extension::EndpointResolver>>,
    ) -> Self {
        Self {
            slot: Arc::new(ParkingMutex::new(None)),
            start_lock: tokio::sync::Mutex::new(()),
            repository,
            config,
            registry,
            endpoints,
            notifier: std::sync::OnceLock::new(),
            stopped: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The slot of the running scheduler, for tests that swap it (feature
    /// `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn slot(&self) -> &Arc<ParkingMutex<Option<crate::scheduler::SchedulerHandle>>> {
        &self.slot
    }

    /// The mesh resolver the extension was built with (feature
    /// `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn endpoints(&self) -> Option<Arc<dyn querymt_agent_kernel::extension::EndpointResolver>> {
        self.endpoints.clone()
    }

    /// Tells every client that a schedule changed.
    pub(crate) async fn notify_changed(
        &self,
        notification: &crate::schedules::SchedulesChangedNotification,
    ) {
        if let Some(notifier) = self.notifier.get() {
            notifier.send(notification).await;
        }
    }
}

fn always(_: &AgentRuntime) -> bool {
    true
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl Schedules {
    /// The scheduler extension of the runtime described by `env`, over the
    /// schedule repository of its storage backend (design D5).
    #[must_use]
    pub fn from_env(env: &ExtensionEnv) -> Self {
        Self::new(
            env.config.storage.schedule_repository(),
            env.config.clone(),
            env.registry.clone(),
            env.endpoints(),
        )
    }
}

/// The scheduler extension of a runtime, built by the factory of
/// [`factory`] when the runtime's environment exists.
#[derive(Clone, Default)]
pub struct SchedulesCell(Arc<std::sync::OnceLock<Arc<Schedules>>>);

impl SchedulesCell {
    /// The typed extension value of the runtime, once its factory has run
    /// (`AgentRuntime::from_config_with` runs it).
    #[must_use]
    pub fn get(&self) -> Option<Arc<Schedules>> {
        self.0.get().cloned()
    }
}

/// The scheduler extension, for `AgentRuntime::from_config_with`, and
/// the cell that holds the extension value once the factory has run. The
/// composition root keeps the typed value from the cell (design D2): there
/// is no lookup of an extension through the runtime.
pub fn factory() -> (ExtensionFactory, SchedulesCell) {
    let cell = SchedulesCell::default();
    let out = cell.clone();
    let factory: ExtensionFactory = Box::new(move |env| {
        let schedules = Arc::new(Schedules::from_env(env));
        let _ = out.0.set(schedules.clone());
        schedules
    });
    (factory, cell)
}

/// `querymt/schedules/changed`.
pub(crate) struct SchedulesChanged;

impl querymt_agent_kernel::extension::Notification for SchedulesChanged {
    const NAME: &'static str =
        querymt_agent_protocol_types::names::QMT_NOTIFICATION_SCHEDULES_CHANGED;
    type Payload = crate::schedules::SchedulesChangedNotification;
}

macro_rules! schedule_method {
    ($method:ident, $name:literal, $params:ty, $reply:ty) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = $params;
            type Reply = $reply;
        }
    };
}

schedule_method!(
    SchedulesCreate,
    "querymt/schedules/create",
    CreateScheduleControlRequest,
    serde_json::Value
);
schedule_method!(
    SchedulesList,
    "querymt/schedules/list",
    ListSchedulesControlRequest,
    ScheduleListInfo
);
schedule_method!(
    SchedulesGet,
    "querymt/schedules/get",
    GetScheduleControlRequest,
    serde_json::Value
);
schedule_method!(
    SchedulesPause,
    "querymt/schedules/pause",
    ScheduleActionControlRequest,
    ScheduleActionResult
);
schedule_method!(
    SchedulesResume,
    "querymt/schedules/resume",
    ScheduleActionControlRequest,
    ScheduleActionResult
);
schedule_method!(
    SchedulesTrigger,
    "querymt/schedules/trigger",
    ScheduleActionControlRequest,
    ScheduleActionResult
);
schedule_method!(
    SchedulesDelete,
    "querymt/schedules/delete",
    ScheduleActionControlRequest,
    ScheduleActionResult
);

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl Schedules {
    async fn create(
        &self,
        cx: CallCx<'_>,
        params: CreateScheduleControlRequest,
    ) -> Result<serde_json::Value, Error> {
        let response = crate::schedules::create_schedule(self, cx.runtime(), params).await?;
        Ok(serde_json::json!({ "schedule": response }))
    }

    async fn list(
        &self,
        cx: CallCx<'_>,
        params: ListSchedulesControlRequest,
    ) -> Result<ScheduleListInfo, Error> {
        crate::schedules::list_schedules(self, cx.runtime(), params).await
    }

    async fn get(
        &self,
        cx: CallCx<'_>,
        params: GetScheduleControlRequest,
    ) -> Result<serde_json::Value, Error> {
        let response = crate::schedules::get_schedule(self, cx.runtime(), params).await?;
        Ok(serde_json::json!({ "schedule": response }))
    }

    async fn act(
        &self,
        cx: CallCx<'_>,
        params: ScheduleActionControlRequest,
        action: &str,
    ) -> Result<ScheduleActionResult, Error> {
        crate::schedules::schedule_action(self, cx.runtime(), params, action).await
    }
}

async fn serve_create(
    ext: &Schedules,
    cx: CallCx<'_>,
    params: CreateScheduleControlRequest,
) -> Result<serde_json::Value, Error> {
    ext.create(cx, params).await
}

async fn serve_list(
    ext: &Schedules,
    cx: CallCx<'_>,
    params: ListSchedulesControlRequest,
) -> Result<ScheduleListInfo, Error> {
    ext.list(cx, params).await
}

async fn serve_get(
    ext: &Schedules,
    cx: CallCx<'_>,
    params: GetScheduleControlRequest,
) -> Result<serde_json::Value, Error> {
    ext.get(cx, params).await
}

async fn serve_pause(
    ext: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    ext.act(cx, params, "pause").await
}

async fn serve_resume(
    ext: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    ext.act(cx, params, "resume").await
}

async fn serve_trigger(
    ext: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    ext.act(cx, params, "trigger").await
}

async fn serve_delete(
    ext: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    ext.act(cx, params, "delete").await
}

#[async_trait::async_trait]
impl Extension for Schedules {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    /// Remote schedules go through the endpoint resolver, so the mesh starts
    /// before the scheduler and stops after it. A scheduled turn can
    /// delegate, so delegation starts before the scheduler and stops after
    /// it (the scheduler stops first, design D2).
    fn after(&self) -> Vec<After> {
        vec![
            After::Port(PortId::EndpointResolver),
            After::Extension(ExtensionId::new("delegation")),
        ]
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<SchedulesCreate, _, _>(&self, serve_create)
            .when(always);
        b.method::<SchedulesList, _, _>(&self, serve_list)
            .when(always);
        b.method::<SchedulesGet, _, _>(&self, serve_get)
            .when(always);
        b.method::<SchedulesPause, _, _>(&self, serve_pause)
            .when(always);
        b.method::<SchedulesResume, _, _>(&self, serve_resume)
            .when(always);
        b.method::<SchedulesTrigger, _, _>(&self, serve_trigger)
            .when(always);
        b.method::<SchedulesDelete, _, _>(&self, serve_delete)
            .when(always);
        b.ports().schedule_control(self.clone())?;
        let _ = self.notifier.set(b.notification::<SchedulesChanged>());
        b.report(|parts, rt| {
            parts.features.schedules = true;
            parts.features.remote_schedules = rt
                .ports()
                .endpoint_resolver()
                .is_some_and(|endpoints| endpoints.mesh_active());
        });
        Ok(())
    }

    /// Starts the scheduler, when a schedule repository is configured and
    /// the lease is free. Not starting is not an error: a request that
    /// needs the scheduler starts it again.
    async fn start(&self, _runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        self.get_or_start().await;
        Ok(())
    }

    /// Stops the scheduler and waits until it has released its lease. No
    /// scheduler is started afterwards: a later request is refused as
    /// "scheduler unavailable" without waiting (design D2).
    async fn stop(&self) -> Result<(), ExtensionError> {
        self.stop_scheduler().await;
        Ok(())
    }
}
