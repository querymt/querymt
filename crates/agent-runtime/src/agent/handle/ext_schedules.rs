//! The scheduler extension (design D14): the scheduler actor slot, the
//! `querymt/schedules/*` methods and the schedule management API
//! (`scheduler.rs`).
//!
//! Every method has typed `Params`, which the router parses. The invalid
//! parameters of all seven answer as the handlers did before: invalid-params
//! with `{"error": …}`, which is the router's default shape.

use super::ext_methods::always;
use super::*;
use crate::control::schedules::{
    CreateScheduleControlRequest, GetScheduleControlRequest, ListSchedulesControlRequest,
    ScheduleActionControlRequest, ScheduleActionResult, ScheduleListInfo,
};
use crate::extension::{AgentRuntimeBuilder, CallCx, Extension, ExtensionId, InstallError, Method};

/// The scheduler extension. Owns the slot of the running scheduler actor,
/// `None` while scheduling is not enabled or the lease was not acquired.
pub struct Schedules {
    pub(super) slot: SchedulerHandleSlot,
}

impl Schedules {
    pub(crate) const ID: ExtensionId = ExtensionId::new("schedules");

    pub(crate) fn new() -> Self {
        Self {
            slot: Arc::new(ParkingMutex::new(None)),
        }
    }
}

/// `querymt/schedules/changed`.
pub(crate) struct SchedulesChanged;

impl crate::extension::Notification for SchedulesChanged {
    const NAME: &'static str = crate::acp::shared::QMT_NOTIFICATION_SCHEDULES_CHANGED;
    type Payload = crate::control::notifications::SchedulesChangedNotification;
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

impl Schedules {
    async fn create(
        &self,
        cx: CallCx<'_>,
        params: CreateScheduleControlRequest,
    ) -> Result<serde_json::Value, Error> {
        let response = crate::control::schedules::create_schedule(cx.runtime(), params).await?;
        Ok(serde_json::json!({ "schedule": response }))
    }

    async fn list(
        &self,
        cx: CallCx<'_>,
        params: ListSchedulesControlRequest,
    ) -> Result<ScheduleListInfo, Error> {
        crate::control::schedules::list_schedules(cx.runtime(), params).await
    }

    async fn get(
        &self,
        cx: CallCx<'_>,
        params: GetScheduleControlRequest,
    ) -> Result<serde_json::Value, Error> {
        let response = crate::control::schedules::get_schedule(cx.runtime(), params).await?;
        Ok(serde_json::json!({ "schedule": response }))
    }

    async fn act(
        cx: CallCx<'_>,
        params: ScheduleActionControlRequest,
        action: &str,
    ) -> Result<ScheduleActionResult, Error> {
        crate::control::schedules::schedule_action(cx.runtime(), params, action).await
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
    _: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    Schedules::act(cx, params, "pause").await
}

async fn serve_resume(
    _: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    Schedules::act(cx, params, "resume").await
}

async fn serve_trigger(
    _: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    Schedules::act(cx, params, "trigger").await
}

async fn serve_delete(
    _: &Schedules,
    cx: CallCx<'_>,
    params: ScheduleActionControlRequest,
) -> Result<ScheduleActionResult, Error> {
    Schedules::act(cx, params, "delete").await
}

impl Extension for Schedules {
    fn id(&self) -> ExtensionId {
        Self::ID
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
        let _ = b.notification::<SchedulesChanged>();
        b.report(|parts, rt| {
            parts.features.schedules = true;
            #[cfg(feature = "remote")]
            {
                parts.features.remote_schedules = rt.mesh().is_some();
            }
            #[cfg(not(feature = "remote"))]
            let _ = rt;
        });
        Ok(())
    }
}
