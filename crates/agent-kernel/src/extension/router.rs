use super::builder::AgentRuntimeBuilder;
use super::ids::ExtensionId;
use super::report::ReportParts;
use crate::acp::protocol::Error;
use crate::agent::AgentRuntime;
use crate::agent::handle::core::ClientNotifier;
use futures_util::future::BoxFuture;
use querymt_agent_core::type_map::TypeMap;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::value::RawValue;
use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

/// An extension method: a name written once, with the types of its
/// parameters and its reply.
pub trait Method: 'static {
    /// The method name on the wire.
    const NAME: &'static str;
    /// The parameters. The router parses them once and, when they do not
    /// fit, answers with [`Method::invalid_params`] without calling the
    /// handler.
    type Params: DeserializeOwned + Send + 'static;
    /// The reply.
    type Reply: Serialize;

    /// The answer to parameters that do not parse. The default is the
    /// router's: invalid-params with `{"error": <message>}` as data. A method
    /// whose answer has another shape on the wire states it here.
    #[must_use]
    fn invalid_params(error: serde_json::Error) -> Error {
        Error::invalid_params().data(serde_json::json!({ "error": error.to_string() }))
    }
}

/// An extension notification: a name and the type of its payload.
pub trait Notification: 'static {
    /// The notification name on the wire.
    const NAME: &'static str;
    /// The payload.
    type Payload: Serialize;
}

/// Put in the extras of a call that answers a peer's request (the mesh's
/// node manager): the runtime answers from its own state and passes nothing
/// on to another node. Read by the two model-assignment methods, whose answer for a
/// client may be the owner's (task 7.9; calling package `querymt-agent-mesh`).
#[derive(Debug, Clone, Copy)]
pub struct NoForward;

/// What a method handler is given besides its parameters: the runtime the
/// call is served by and the state the caller (a transport) attached to this
/// call.
#[derive(Clone, Copy)]
pub struct CallCx<'a> {
    runtime: &'a AgentRuntime,
    extras: &'a TypeMap,
}

impl<'a> CallCx<'a> {
    pub(super) fn new(runtime: &'a AgentRuntime, extras: &'a TypeMap) -> Self {
        Self { runtime, extras }
    }

    /// The runtime that serves the call: the one the caller is connected to.
    /// For a session-scoped call it need not own the session; the handler
    /// finds the owner through the `SessionHost` list port.
    #[must_use]
    pub fn runtime(&self) -> &'a AgentRuntime {
        self.runtime
    }

    /// The state the caller attached to this call, such as the id of the
    /// client connection. Empty for a call through the Rust API.
    #[must_use]
    pub fn extras(&self) -> &'a TypeMap {
        self.extras
    }
}

/// An `async fn(&E, CallCx<'_>, Params) -> Result<Reply, Error>` whose
/// future is `Send`.
///
/// Implemented for every function and closure of that shape; it exists so
/// that the lifetime of the borrow of the extension and of the call context
/// can be named in the bound of [`AgentRuntimeBuilder::method`].
/// Kernel contract, design D2 (methods and reports).
pub trait MethodHandler<'a, E: 'a, P: 'a, R>: Send + Sync + 'static {
    /// The future the handler returns.
    type Future: Future<Output = Result<R, Error>> + Send + 'a;

    /// Calls the handler.
    fn call(&self, extension: &'a E, cx: CallCx<'a>, params: P) -> Self::Future;
}

impl<'a, E, P, R, F, Fut> MethodHandler<'a, E, P, R> for F
where
    E: 'a,
    P: 'a,
    F: Fn(&'a E, CallCx<'a>, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R, Error>> + Send + 'a,
{
    type Future = Fut;

    fn call(&self, extension: &'a E, cx: CallCx<'a>, params: P) -> Fut {
        self(extension, cx, params)
    }
}

type Availability = Arc<dyn Fn(&AgentRuntime) -> bool + Send + Sync>;
type SessionOf = Box<dyn Fn(&(dyn Any + Send)) -> Option<String> + Send + Sync>;

/// A registered handler with its parameter type erased.
trait ErasedMethod: Send + Sync {
    fn parse(&self, raw: &RawValue) -> Result<Box<dyn Any + Send>, Error>;
    fn invoke<'a>(
        &'a self,
        cx: CallCx<'a>,
        parsed: Box<dyn Any + Send>,
    ) -> BoxFuture<'a, Result<Value, Error>>;
}

struct Typed<M, E, F> {
    extension: Arc<E>,
    handler: F,
    method: PhantomData<fn() -> M>,
}

impl<M, E, F> ErasedMethod for Typed<M, E, F>
where
    M: Method,
    E: Send + Sync + 'static,
    F: for<'a> MethodHandler<'a, E, M::Params, M::Reply>,
{
    fn parse(&self, raw: &RawValue) -> Result<Box<dyn Any + Send>, Error> {
        let params: M::Params = serde_json::from_str(raw.get()).map_err(M::invalid_params)?;
        Ok(Box::new(params))
    }

    fn invoke<'a>(
        &'a self,
        cx: CallCx<'a>,
        parsed: Box<dyn Any + Send>,
    ) -> BoxFuture<'a, Result<Value, Error>> {
        Box::pin(async move {
            let params = *parsed.downcast::<M::Params>().map_err(|_| {
                Error::internal_error()
                    .data(serde_json::json!({ "error": "parameters of another method" }))
            })?;
            let reply = self.handler.call(&self.extension, cx, params).await?;
            serde_json::to_value(reply).map_err(|error| {
                Error::internal_error().data(serde_json::json!({ "error": error.to_string() }))
            })
        })
    }
}

pub(super) struct MethodEntry {
    owner: ExtensionId,
    when: Option<Availability>,
    session_of: Option<SessionOf>,
    attach_first: bool,
    call: Box<dyn ErasedMethod>,
}

/// Where the session of a session-scoped call is and whether the session is
/// attached before the call.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MethodScope {
    /// The session the call is about.
    pub session_id: String,
    /// Whether the transport attaches the session before the call.
    pub attach_first: bool,
}

impl MethodScope {
    /// `pub` only under `test-support`, for `querymt-agent-acp`'s `double_scope`.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn new(session_id: String, attach_first: bool) -> Self {
        Self {
            session_id,
            attach_first,
        }
    }
}

/// What a registration may add to a method: when it is available, whether it
/// is about a session and whether the session is attached first.
pub struct MethodRegistration<'a, M: Method> {
    entry: Option<&'a mut MethodEntry>,
    method: PhantomData<fn() -> M>,
}

impl<M: Method> MethodRegistration<'_, M> {
    /// The method is listed as available only while `available` is true. A
    /// call to it is served either way, with the method's own answer.
    pub fn when(
        mut self,
        available: impl Fn(&AgentRuntime) -> bool + Send + Sync + 'static,
    ) -> Self {
        if let Some(entry) = self.entry.as_deref_mut() {
            entry.when = Some(Arc::new(available));
        }
        self
    }

    /// The method is about the session whose id `session_of` reads from the
    /// parameters. The scope is what the transport reads (which session, and
    /// whether to attach it first); the call is still served by the
    /// connection's runtime, and the handler finds the owner of the session
    /// through the `SessionHost` list port. An empty id names no session: the
    /// call then has no scope.
    pub fn session_scoped(
        mut self,
        session_of: impl Fn(&M::Params) -> &str + Send + Sync + 'static,
    ) -> Self {
        if let Some(entry) = self.entry.as_deref_mut() {
            entry.session_of = Some(Box::new(move |params| {
                let id = session_of(params.downcast_ref::<M::Params>()?);
                (!id.is_empty()).then(|| id.to_owned())
            }));
        }
        self
    }

    /// The transport attaches the session before it makes the call.
    pub(crate) fn attach_first(mut self) -> Self {
        if let Some(entry) = self.entry.as_deref_mut() {
            entry.attach_first = true;
        }
        self
    }
}

/// Sends a registered notification to every client.
pub struct Notifier<N: Notification> {
    slot: Arc<OnceLock<ClientNotifier>>,
    notification: PhantomData<fn() -> N>,
}

impl<N: Notification> Clone for Notifier<N> {
    fn clone(&self) -> Self {
        Self {
            slot: self.slot.clone(),
            notification: PhantomData,
        }
    }
}

impl<N: Notification> Notifier<N> {
    /// Sends `payload` to every client. Until the runtime has installed its
    /// extensions there is no client to send to and the notification is
    /// dropped. Failures are logged: the change being announced already
    /// happened.
    pub async fn send(&self, payload: &N::Payload) {
        match self.slot.get() {
            Some(clients) => clients.notify(N::NAME, payload).await,
            None => tracing::debug!(
                "notification `{}` dropped: the runtime has no clients yet",
                N::NAME
            ),
        }
    }
}

/// The methods and notifications of a runtime.
#[derive(Default)]
pub(super) struct Router {
    methods: HashMap<&'static str, MethodEntry>,
    method_order: Vec<&'static str>,
    notifications: HashMap<&'static str, ExtensionId>,
    notification_order: Vec<&'static str>,
    notification_when: HashMap<&'static str, Availability>,
    reports: Vec<ReportContribution>,
    clients: Arc<OnceLock<ClientNotifier>>,
    /// Handler calls by method name (tests only: `listed_method_is_served`).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) reached: std::sync::Mutex<HashMap<String, usize>>,
}

type ReportContribution = Box<dyn Fn(&mut ReportParts, &AgentRuntime) + Send + Sync>;

impl Router {
    pub(super) fn connect_clients(&self, clients: ClientNotifier) {
        let _ = self.clients.set(clients);
    }

    pub(super) fn listed_methods(&self, runtime: &AgentRuntime) -> Vec<&'static str> {
        self.method_order
            .iter()
            .copied()
            .filter(|name| {
                self.methods[name]
                    .when
                    .as_ref()
                    .is_none_or(|available| available(runtime))
            })
            .collect()
    }

    /// The registered methods that are about one session, listed or not.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn session_scoped_methods(&self) -> Vec<&'static str> {
        self.method_order
            .iter()
            .copied()
            .filter(|name| self.methods[name].session_of.is_some())
            .collect()
    }

    pub(super) fn listed_notifications(&self, runtime: &AgentRuntime) -> Vec<&'static str> {
        self.notification_order
            .iter()
            .copied()
            .filter(|name| {
                self.notification_when
                    .get(name)
                    .is_none_or(|available| available(runtime))
            })
            .collect()
    }

    /// The parts of the report the extensions fill, in contribution order.
    pub(super) fn report_parts(&self, runtime: &AgentRuntime) -> ReportParts {
        let mut parts = ReportParts::kernel();
        for contribution in &self.reports {
            contribution(&mut parts, runtime);
        }
        parts
    }

    pub(super) fn scope(&self, name: &str, raw: &RawValue) -> Option<MethodScope> {
        let entry = self.methods.get(name)?;
        let session_of = entry.session_of.as_ref()?;
        let parsed = entry.call.parse(raw).ok()?;
        Some(MethodScope {
            session_id: session_of(&*parsed)?,
            attach_first: entry.attach_first,
        })
    }
}

impl AgentRuntimeBuilder {
    /// Registers the extension method `M`, served by `handler` of `extension`.
    ///
    /// A second registration of the same name fails the build with
    /// `InstallError::DuplicateMethod`, naming both extensions.
    pub fn method<M, E, F>(&mut self, extension: &Arc<E>, handler: F) -> MethodRegistration<'_, M>
    where
        M: Method,
        E: Send + Sync + 'static,
        F: for<'a> MethodHandler<'a, E, M::Params, M::Reply>,
    {
        let owner = self.installing();
        if let Some(first) = self.router.methods.get(M::NAME) {
            let first = first.owner.clone();
            self.defer(super::error::InstallError::DuplicateMethod {
                name: M::NAME,
                first,
                second: owner,
            });
            return MethodRegistration {
                entry: None,
                method: PhantomData,
            };
        }
        self.router.method_order.push(M::NAME);
        let entry = self
            .router
            .methods
            .entry(M::NAME)
            .or_insert_with(|| MethodEntry {
                owner,
                when: None,
                session_of: None,
                attach_first: false,
                call: Box::new(Typed::<M, E, F> {
                    extension: extension.clone(),
                    handler,
                    method: PhantomData,
                }),
            });
        MethodRegistration {
            entry: Some(entry),
            method: PhantomData,
        }
    }

    /// Registers the extension notification `N` and returns what sends it,
    /// listed only while `available` is true. Only a registered notification
    /// can be sent, and sending does not depend on `available`.
    ///
    /// A second registration of the same name fails the build with
    /// `InstallError::DuplicateNotification`, naming both extensions.
    pub fn notification_when<N: Notification>(
        &mut self,
        available: impl Fn(&AgentRuntime) -> bool + Send + Sync + 'static,
    ) -> Notifier<N> {
        let notifier = self.notification::<N>();
        // A duplicate was reported by `notification`; its predicate must not
        // replace the first registration's.
        self.router
            .notification_when
            .entry(N::NAME)
            .or_insert_with(|| Arc::new(available));
        notifier
    }

    /// Contributes to the `querymt/capabilities` report: `contribute` fills
    /// the feature flags and the transport description of its extension in
    /// `parts`, in contribution order. `methods` and `notifications` are not
    /// part of it: the report lists what the router lists.
    pub fn report(
        &mut self,
        contribute: impl Fn(&mut ReportParts, &AgentRuntime) + Send + Sync + 'static,
    ) {
        self.router.reports.push(Box::new(contribute));
    }

    /// Registers the extension notification `N` and returns what sends it.
    /// Only a registered notification can be sent.
    ///
    /// A second registration of the same name fails the build with
    /// `InstallError::DuplicateNotification`, naming both extensions.
    pub fn notification<N: Notification>(&mut self) -> Notifier<N> {
        let owner = self.installing();
        if let Some(first) = self.router.notifications.get(N::NAME) {
            let first = first.clone();
            self.defer(super::error::InstallError::DuplicateNotification {
                name: N::NAME,
                first,
                second: owner,
            });
        } else {
            self.router.notification_order.push(N::NAME);
            self.router.notifications.insert(N::NAME, owner);
        }
        Notifier {
            slot: self.router.clients.clone(),
            notification: PhantomData,
        }
    }
}

/// Serves `name` on `runtime`, the connection's runtime. A session-scoped
/// call is served here too (design D4): its handler finds the runtime that
/// owns the session through the `SessionHost` list port.
pub(super) async fn dispatch(
    runtime: &AgentRuntime,
    name: &str,
    params: &RawValue,
    extras: &TypeMap,
) -> Result<Value, Error> {
    let router = runtime.extension_router();
    let Some(entry) = router.methods.get(name) else {
        return Err(Error::method_not_found());
    };
    let parsed = entry.call.parse(params)?;
    #[cfg(any(test, feature = "test-support"))]
    {
        let mut reached = router.reached.lock().unwrap();
        *reached.entry(name.into()).or_default() += 1;
    }
    entry
        .call
        .invoke(CallCx::new(runtime, extras), parsed)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::{
        AgentRuntimeBuilder, Extension, HostedSession, InstallError, InstalledExtensions,
        SessionHost,
    };
    use crate::test_utils::TestAgent;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Whoami;
    impl Method for Whoami {
        const NAME: &'static str = "test/whoami";
        type Params = WhoamiParams;
        type Reply = serde_json::Value;
    }

    #[derive(serde::Deserialize)]
    struct WhoamiParams {
        session_id: String,
    }

    /// A method whose invalid-params answer has a shape of its own, as some of
    /// today's handlers have (`{"message": …}`).
    struct OwnAnswer;
    impl Method for OwnAnswer {
        const NAME: &'static str = "test/ownAnswer";
        type Params = WhoamiParams;
        type Reply = serde_json::Value;

        fn invalid_params(error: serde_json::Error) -> Error {
            Error::invalid_params().data(serde_json::json!({ "message": error.to_string() }))
        }
    }

    struct Hidden;
    impl Method for Hidden {
        const NAME: &'static str = "test/hidden";
        type Params = serde_json::Value;
        type Reply = &'static str;
    }

    struct Changed;
    impl Notification for Changed {
        const NAME: &'static str = "test/changed";
        type Payload = u8;
    }

    /// Serves `test/whoami` as the extension called `label`, and `test/hidden`
    /// while it is switched off.
    struct Named {
        id: &'static str,
        label: &'static str,
        host: Option<Arc<dyn SessionHost>>,
        calls: AtomicUsize,
    }

    impl Named {
        fn new(id: &'static str, label: &'static str) -> Self {
            Self {
                id,
                label,
                host: None,
                calls: AtomicUsize::new(0),
            }
        }

        async fn whoami(
            &self,
            cx: CallCx<'_>,
            params: WhoamiParams,
        ) -> Result<serde_json::Value, Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // The handler finds the owner of the session itself, through the
            // `SessionHost` list of the runtime that serves the call.
            let mut owner = None;
            for host in cx.runtime().ports().session_hosts() {
                if let Some(hosted) = host.resolve(&params.session_id).await? {
                    owner = Some(!std::ptr::eq(Arc::as_ptr(&hosted.runtime), cx.runtime()));
                    break;
                }
            }
            Ok(serde_json::json!({
                "served_by": self.label,
                "session": params.session_id,
                "attached_by": cx.extras().get::<String>(),
                "owned_by_another_runtime": owner,
            }))
        }

        async fn own_answer(
            &self,
            _cx: CallCx<'_>,
            _params: WhoamiParams,
        ) -> Result<serde_json::Value, Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::Value::Null)
        }

        async fn hidden(
            &self,
            _cx: CallCx<'_>,
            _params: serde_json::Value,
        ) -> Result<&'static str, Error> {
            Ok("still served")
        }
    }

    #[async_trait]
    impl Extension for Named {
        fn id(&self) -> crate::extension::ExtensionId {
            crate::extension::ExtensionId::new(self.id)
        }

        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            b.method::<Whoami, _, _>(&self, Self::whoami)
                .session_scoped(|params| &params.session_id)
                .attach_first();
            b.method::<OwnAnswer, _, _>(&self, Self::own_answer);
            b.method::<Hidden, _, _>(&self, Self::hidden)
                .when(|_| false);
            let _ = b.notification::<Changed>();
            if let Some(host) = &self.host {
                b.ports().session_host(host.clone());
            }
            Ok(())
        }
    }

    fn compose(extension: Named) -> InstalledExtensions {
        let mut builder = AgentRuntimeBuilder::new();
        builder.extension(Arc::new(extension)).unwrap();
        builder.build().unwrap()
    }

    fn raw(value: &serde_json::Value) -> Box<RawValue> {
        serde_json::value::to_raw_value(value).unwrap()
    }

    #[test]
    fn duplicate_method_registration() {
        let mut builder = AgentRuntimeBuilder::new();
        builder
            .extension(Arc::new(Named::new("schedules", "a")))
            .unwrap();

        let error = builder
            .extension(Arc::new(Named::new("plugins", "b")))
            .err()
            .expect("the second registration is refused");

        assert!(matches!(error, InstallError::DuplicateMethod { .. }));
        let message = error.to_string();
        assert!(message.contains("test/whoami"), "{message}");
        assert!(
            message.contains("`schedules`") && message.contains("`plugins`"),
            "{message}"
        );
    }

    /// Registers only a notification.
    struct Announces(&'static str);

    #[async_trait]
    impl Extension for Announces {
        fn id(&self) -> crate::extension::ExtensionId {
            crate::extension::ExtensionId::new(self.0)
        }

        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            let _ = b.notification::<Changed>();
            Ok(())
        }
    }

    #[test]
    fn duplicate_notification_registration() {
        let mut builder = AgentRuntimeBuilder::new();
        builder.extension(Arc::new(Announces("one"))).unwrap();

        let error = builder
            .extension(Arc::new(Announces("two")))
            .err()
            .expect("the second registration is refused");

        assert!(matches!(error, InstallError::DuplicateNotification { .. }));
        let message = error.to_string();
        assert!(message.contains("test/changed"), "{message}");
        assert!(
            message.contains("`one`") && message.contains("`two`"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn router_answers_invalid_params_itself() {
        let fixture = TestAgent::new().await.without_extensions();
        let extension = Arc::new(Named::new("a", "A"));
        let mut builder = AgentRuntimeBuilder::new();
        builder.extension(extension.clone()).unwrap();
        fixture
            .handle
            .install_extensions(builder.build().unwrap())
            .unwrap();

        let error = fixture
            .handle
            .call_extension_method(
                "test/whoami",
                &raw(&serde_json::json!({ "session_id": 7 })),
                &TypeMap::new(),
            )
            .await
            .expect_err("the parameters do not fit");

        assert_eq!(error.code, Error::invalid_params().code);
        let data = error.data.expect("the error says what did not fit");
        assert!(data["error"].is_string(), "the router's shape: {data}");
        assert_eq!(extension.calls.load(Ordering::SeqCst), 0, "no handler ran");
    }

    #[tokio::test]
    async fn method_states_its_own_invalid_params_answer() {
        let fixture = TestAgent::new().await.without_extensions();
        let extension = Arc::new(Named::new("a", "A"));
        let mut builder = AgentRuntimeBuilder::new();
        builder.extension(extension.clone()).unwrap();
        fixture
            .handle
            .install_extensions(builder.build().unwrap())
            .unwrap();

        let error = fixture
            .handle
            .call_extension_method(
                "test/ownAnswer",
                &raw(&serde_json::json!({ "session_id": 7 })),
                &TypeMap::new(),
            )
            .await
            .expect_err("the parameters do not fit");

        assert_eq!(error.code, Error::invalid_params().code);
        let data = error.data.expect("the method's own answer has data");
        assert!(data["message"].is_string(), "the method's shape: {data}");
        assert!(
            data.get("error").is_none(),
            "not the router's shape: {data}"
        );
        assert_eq!(extension.calls.load(Ordering::SeqCst), 0, "no handler ran");
    }

    #[tokio::test]
    async fn unregistered_name_is_not_found() {
        let fixture = TestAgent::new().await.without_extensions();
        fixture
            .handle
            .install_extensions(compose(Named::new("a", "A")))
            .unwrap();

        let error = fixture
            .handle
            .call_extension_method(
                "test/doesNotExist",
                &raw(&serde_json::json!({})),
                &TypeMap::new(),
            )
            .await
            .expect_err("nobody registered the name");
        assert_eq!(error.code, Error::method_not_found().code);

        // A runtime without extensions answers the same.
        let bare = TestAgent::new().await;
        let error = bare
            .handle
            .call_extension_method("test/whoami", &raw(&serde_json::json!({})), &TypeMap::new())
            .await
            .expect_err("nothing is installed");
        assert_eq!(error.code, Error::method_not_found().code);
    }

    #[tokio::test]
    async fn unavailable_method_is_served_and_not_listed() {
        let fixture = TestAgent::new().await.without_extensions();
        fixture
            .handle
            .install_extensions(compose(Named::new("a", "A")))
            .unwrap();

        assert_eq!(
            fixture.handle.listed_extension_methods(),
            ["test/whoami", "test/ownAnswer"]
        );
        assert_eq!(
            fixture.handle.listed_extension_notifications(),
            ["test/changed"]
        );
        let reply = fixture
            .handle
            .call_extension_method(
                "test/hidden",
                &raw(&serde_json::json!(null)),
                &TypeMap::new(),
            )
            .await
            .expect("a registered method is served whatever its availability");
        assert_eq!(reply, "still served");
    }

    /// Claims the session `owned` for the runtime `owner`.
    struct Claims {
        owned: &'static str,
        owner: Arc<crate::agent::AgentRuntime>,
    }

    #[async_trait]
    impl SessionHost for Claims {
        async fn resolve(&self, session_id: &str) -> Result<Option<HostedSession>, Error> {
            Ok((session_id == self.owned).then(|| HostedSession::new(self.owner.clone())))
        }
        async fn resolve_loaded(&self, session_id: &str) -> Option<HostedSession> {
            (session_id == self.owned).then(|| HostedSession::new(self.owner.clone()))
        }
    }

    /// The connection's runtime and its extension, and the extension of the
    /// runtime that owns `owned-session`.
    async fn two_runtimes() -> (TestAgent, TestAgent, Arc<Named>, Arc<Named>) {
        let connection = TestAgent::new().await.without_extensions();
        let owner = TestAgent::new().await.without_extensions();
        let owners_extension = Arc::new(Named::new("a", "owner"));
        let mut builder = AgentRuntimeBuilder::new();
        builder.extension(owners_extension.clone()).unwrap();
        owner
            .handle
            .install_extensions(builder.build().unwrap())
            .unwrap();
        let mut host = Named::new("a", "connection");
        host.host = Some(Arc::new(Claims {
            owned: "owned-session",
            owner: owner.handle.clone(),
        }));
        let host = Arc::new(host);
        let mut builder = AgentRuntimeBuilder::new();
        builder.extension(host.clone()).unwrap();
        connection
            .handle
            .install_extensions(builder.build().unwrap())
            .unwrap();
        (connection, owner, host, owners_extension)
    }

    #[tokio::test]
    async fn session_scoped_call_is_served_by_the_connection_runtime() {
        let (connection, _owner, host, owners_extension) = two_runtimes().await;
        let mut extras = TypeMap::new();
        extras.insert("connection-7".to_string());

        let reply = connection
            .handle
            .call_extension_method(
                "test/whoami",
                &raw(&serde_json::json!({ "session_id": "owned-session" })),
                &extras,
            )
            .await
            .unwrap();

        assert_eq!(reply["served_by"], "connection");
        assert_eq!(
            reply["owned_by_another_runtime"], true,
            "the handler found the owner through the SessionHost list"
        );
        assert_eq!(
            reply["attached_by"], "connection-7",
            "the per-call state reaches the handler"
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            owners_extension.calls.load(Ordering::SeqCst),
            0,
            "the call is not handed to the owning runtime"
        );

        // The transport asks where the session is and whether to attach it.
        let scope = connection
            .handle
            .extension_method_scope(
                "test/whoami",
                &raw(&serde_json::json!({ "session_id": "owned-session" })),
            )
            .expect("a session-scoped method");
        assert_eq!(scope.session_id, "owned-session");
        assert!(scope.attach_first);
    }

    #[tokio::test]
    async fn session_nobody_claims_is_served_by_the_connection_runtime() {
        let (connection, _owner, host, owners_extension) = two_runtimes().await;

        let reply = connection
            .handle
            .call_extension_method(
                "test/whoami",
                &raw(&serde_json::json!({ "session_id": "somebody-elses" })),
                &TypeMap::new(),
            )
            .await
            .unwrap();

        assert_eq!(reply["served_by"], "connection");
        assert!(
            reply["owned_by_another_runtime"].is_null(),
            "no host claims it"
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert_eq!(owners_extension.calls.load(Ordering::SeqCst), 0);
    }
}
