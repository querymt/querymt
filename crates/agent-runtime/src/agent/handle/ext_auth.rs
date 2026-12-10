//! The auth extension: the OAuth service and the `querymt/auth/*` methods.
//!
//! Every method has typed `Params`, which the router parses. Invalid
//! parameters answer as before: invalid-params with `{"error": …}`, the
//! router's default. The two reads that were lenient (`status` took any
//! malformed parameters as "no filter") keep that through serde defaults on
//! their `Params`; `account` takes absent or `null` parameters as the
//! defaults and rejects malformed ones, as it did.

use super::ext_methods::always;
use super::utils::reply_value;
use super::*;
use crate::extension::{AgentRuntimeBuilder, CallCx, Extension, ExtensionId, InstallError, Method};
use serde::Deserialize;

/// The auth extension. Owns the OAuth service.
pub struct Auth {
    oauth: crate::auth::service::OAuthService,
}

impl Auth {
    pub(crate) const ID: ExtensionId = ExtensionId::new("auth");

    pub(crate) fn new(oauth: crate::auth::service::OAuthService) -> Self {
        Self { oauth }
    }

    /// The shared OAuth service.
    pub fn oauth(&self) -> &crate::auth::service::OAuthService {
        &self.oauth
    }
}

/// Parameters read leniently: anything that does not fit is the default,
/// which is what `serde_json::from_str(..).unwrap_or_default()` gave.
pub(crate) struct Lenient<T>(T);

impl<'de, T: serde::de::DeserializeOwned + Default> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(Self(serde_json::from_value(value).unwrap_or_default()))
    }
}

#[derive(Deserialize, Default)]
pub(crate) struct StatusReq {
    #[serde(default)]
    provider: Option<String>,
}

// The structs keep the names they had inside the handlers: serde puts the
// name in the message of a type error, and that message is on the wire.
#[derive(Deserialize)]
pub(crate) struct StartReq {
    provider: String,
}

#[derive(Deserialize)]
pub(crate) struct LogoutReq {
    provider: String,
}

#[derive(Deserialize)]
pub(crate) struct ClearApiTokenReq {
    provider: String,
}

#[derive(Deserialize)]
pub(crate) struct CompleteReq {
    flow_id: String,
    response: String,
}

#[derive(Deserialize)]
pub(crate) struct SetApiTokenReq {
    provider: String,
    api_key: String,
}

#[derive(Deserialize)]
pub(crate) struct SetMethodReq {
    provider: String,
    method: String,
}

#[derive(Deserialize, Default)]
pub(crate) struct AccountReq {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    refresh: bool,
}

macro_rules! auth_method {
    ($method:ident, $name:literal, $params:ty) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = $params;
            type Reply = serde_json::Value;
        }
    };
}

auth_method!(AuthStatus, "querymt/auth/status", Lenient<StatusReq>);
auth_method!(AuthStart, "querymt/auth/start", StartReq);
auth_method!(AuthComplete, "querymt/auth/complete", CompleteReq);
auth_method!(AuthLogout, "querymt/auth/logout", LogoutReq);
auth_method!(AuthSetApiToken, "querymt/auth/setApiToken", SetApiTokenReq);
auth_method!(
    AuthClearApiToken,
    "querymt/auth/clearApiToken",
    ClearApiTokenReq
);
auth_method!(AuthSetMethod, "querymt/auth/setMethod", SetMethodReq);
// Absent or `null` parameters mean "every provider, cached"; malformed
// parameters are rejected.
auth_method!(AuthAccount, "querymt/auth/account", Option<AccountReq>);

async fn serve_status(
    ext: &Auth,
    _: CallCx<'_>,
    params: Lenient<StatusReq>,
) -> Result<serde_json::Value, Error> {
    let statuses = ext
        .oauth
        .auth_status(params.0.provider.as_deref())
        .await
        .map_err(|error| {
            Error::internal_error().data(serde_json::json!({
                "message": "Failed to read auth status",
                "detail": error,
            }))
        })?;
    reply_value(&serde_json::json!({ "providers": statuses }))
}

async fn serve_start(
    ext: &Auth,
    _: CallCx<'_>,
    params: StartReq,
) -> Result<serde_json::Value, Error> {
    let result = ext
        .oauth
        .start_flow("acp", &params.provider)
        .await
        .inspect_err(|error| error.log("start", &params.provider))?;
    reply_value(&result)
}

async fn serve_complete(
    ext: &Auth,
    _: CallCx<'_>,
    params: CompleteReq,
) -> Result<serde_json::Value, Error> {
    let result = ext
        .oauth
        .complete_flow("acp", &params.flow_id, &params.response)
        .await;
    reply_value(&result)
}

async fn serve_logout(
    ext: &Auth,
    _: CallCx<'_>,
    params: LogoutReq,
) -> Result<serde_json::Value, Error> {
    let result = ext.oauth.logout("acp", &params.provider).await;
    reply_value(&result)
}

async fn serve_set_api_token(
    ext: &Auth,
    _: CallCx<'_>,
    params: SetApiTokenReq,
) -> Result<serde_json::Value, Error> {
    let result = ext
        .oauth
        .set_api_token(&params.provider, &params.api_key)
        .await;
    reply_value(&result)
}

async fn serve_clear_api_token(
    ext: &Auth,
    _: CallCx<'_>,
    params: ClearApiTokenReq,
) -> Result<serde_json::Value, Error> {
    let result = ext.oauth.clear_api_token(&params.provider).await;
    reply_value(&result)
}

async fn serve_set_method(
    ext: &Auth,
    _: CallCx<'_>,
    params: SetMethodReq,
) -> Result<serde_json::Value, Error> {
    let result = ext
        .oauth
        .set_auth_method(&params.provider, &params.method)
        .await;
    reply_value(&result)
}

/// `querymt/auth/account`: plan, usage limits and credits per provider.
async fn serve_account(
    ext: &Auth,
    _: CallCx<'_>,
    params: Option<AccountReq>,
) -> Result<serde_json::Value, Error> {
    let params = params.unwrap_or_default();
    let accounts = ext
        .oauth
        .provider_accounts(params.provider.as_deref(), params.refresh)
        .await
        .map_err(|error| {
            Error::invalid_params().data(serde_json::json!({
                "message": error,
                "error": error,
            }))
        })?;
    reply_value(&serde_json::json!({ "accounts": accounts }))
}

impl Extension for Auth {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.method::<AuthStatus, _, _>(&self, serve_status)
            .when(always);
        b.method::<AuthStart, _, _>(&self, serve_start).when(always);
        b.method::<AuthComplete, _, _>(&self, serve_complete)
            .when(always);
        b.method::<AuthLogout, _, _>(&self, serve_logout)
            .when(always);
        b.method::<AuthSetApiToken, _, _>(&self, serve_set_api_token)
            .when(always);
        b.method::<AuthClearApiToken, _, _>(&self, serve_clear_api_token)
            .when(always);
        b.method::<AuthSetMethod, _, _>(&self, serve_set_method)
            .when(always);
        b.method::<AuthAccount, _, _>(&self, serve_account)
            .when(always);
        b.report(|parts, _| {
            parts.features.auth = true;
            parts.features.auth_account = true;
        });
        Ok(())
    }
}
