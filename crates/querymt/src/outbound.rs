/// Outcome of a streaming outbound HTTP call before provider classification.
///
/// Success and failure are distinct variants so callers cannot treat an HTTP
/// error status as a normal byte stream (the old `(Response<()>, stream)` pair
/// returned `Ok` for both).
pub enum OutboundStreamResult {
    Success {
        stream:
            std::pin::Pin<Box<dyn futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>,
    },
    /// Non-success status with the full error body already buffered.
    Failure { response: http::Response<Vec<u8>> },
}

mod http_client {
    #[cfg(not(target_arch = "wasm32"))]
    pub mod imp {
        use crate::error::{LLMError, classify_http_status};
        use crate::outbound::OutboundStreamResult;
        use http::{Request, Response};
        use once_cell::sync::Lazy;
        use reqwest::Client;
        #[cfg(debug_assertions)]
        use serde_json::Value;

        /// A single, global client, built once
        pub static CLIENT: Lazy<Client> = Lazy::new(Client::new);

        #[cfg(debug_assertions)]
        fn header_token_hint(value: Option<&http::HeaderValue>) -> String {
            let Some(value) = value else {
                return "<missing>".to_string();
            };
            let Ok(value_str) = value.to_str() else {
                return "<non-utf8>".to_string();
            };
            let mut parts = value_str.splitn(2, ' ');
            let scheme = parts.next().unwrap_or("<unknown>");
            let token = parts.next().unwrap_or("");
            if token.is_empty() {
                return format!("{scheme} <empty>");
            }
            format!("{scheme} <redacted>")
        }

        #[cfg(debug_assertions)]
        fn request_json_summary(req: &Request<Vec<u8>>) -> String {
            let Ok(value) = serde_json::from_slice::<Value>(req.body()) else {
                return "<non-json>".to_string();
            };
            let Some(obj) = value.as_object() else {
                return "<json-non-object>".to_string();
            };

            let model = obj.get("model").and_then(Value::as_str).unwrap_or("<none>");
            let stream = obj
                .get("stream")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "<missing>".to_string());
            let messages_len = obj
                .get("messages")
                .and_then(Value::as_array)
                .map(|v| v.len().to_string())
                .unwrap_or_else(|| "<missing>".to_string());

            format!("model={model} stream={stream} messages_len={messages_len}")
        }

        #[cfg(debug_assertions)]
        fn is_sensitive_key(key: &str) -> bool {
            let key = key.to_ascii_lowercase();
            matches!(
                key.as_str(),
                "api_key" | "apikey" | "authorization" | "bearer" | "token" | "access_token"
            ) || key.ends_with("_token")
                || key.ends_with("_key")
                || key.ends_with("-token")
                || key.ends_with("-key")
        }

        #[cfg(debug_assertions)]
        fn redact_json_value(value: &mut Value) {
            match value {
                Value::Object(obj) => {
                    for (key, value) in obj.iter_mut() {
                        if is_sensitive_key(key) {
                            *value = Value::String("[redacted]".to_string());
                        } else {
                            redact_json_value(value);
                        }
                    }
                }
                Value::Array(values) => {
                    for value in values {
                        redact_json_value(value);
                    }
                }
                _ => {}
            }
        }

        #[cfg(debug_assertions)]
        fn truncate_preview(mut out: String, max_len: usize) -> String {
            if out.len() > max_len {
                out.truncate(max_len);
                out.push_str("...(truncated)");
            }
            out
        }

        #[cfg(debug_assertions)]
        fn redacted_error_body(bytes: &[u8], max_len: usize) -> String {
            let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
                return format!("<non-json body omitted: {} bytes>", bytes.len());
            };
            redact_json_value(&mut value);
            truncate_preview(value.to_string(), max_len)
        }

        /// Send an HTTP request and preserve the response status, headers, and body.
        ///
        /// Provider adapters use this to apply provider-specific error classification.
        pub async fn call_outbound_raw(
            req: Request<Vec<u8>>,
        ) -> Result<Response<Vec<u8>>, LLMError> {
            let client = &*CLIENT;

            let method = req
                .method()
                .as_str()
                .parse::<reqwest::Method>()
                .map_err(|e| LLMError::InvalidRequest(e.to_string()))?;

            #[cfg(debug_assertions)]
            {
                let auth_hint = header_token_hint(req.headers().get(http::header::AUTHORIZATION));
                log::debug!(
                    "outbound.call method={} uri={} content_type={} has_authorization={} auth_hint={} body_len={} body_summary={}",
                    req.method(),
                    req.uri(),
                    req.headers()
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    req.headers().contains_key(http::header::AUTHORIZATION),
                    auth_hint,
                    req.body().len(),
                    request_json_summary(&req)
                );
            }

            let mut rb = client.request(method, req.uri().to_string());

            for (name, value) in req.headers().iter() {
                let val_str = value
                    .to_str()
                    .map_err(|e| LLMError::InvalidRequest(e.to_string()))?;
                rb = rb.header(name.as_str(), val_str);
            }

            let resp = rb.body(req.into_body()).send().await?;
            let status = resp.status();
            let headers = resp.headers().clone();
            let bytes = resp.bytes().await?.to_vec();

            if !status.is_success() {
                #[cfg(debug_assertions)]
                log::debug!(
                    "outbound.call error status={} content_type={} request_id={} body_preview={}",
                    status.as_u16(),
                    headers
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    headers
                        .get("x-request-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    redacted_error_body(&bytes, 2048)
                );
                #[cfg(not(debug_assertions))]
                log::debug!(
                    "outbound.call error status={} content_type={} request_id={}",
                    status.as_u16(),
                    headers
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    headers
                        .get("x-request-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>")
                );
            }

            let mut builder = Response::builder().status(status.as_u16());
            for (name, value) in headers.iter() {
                builder = builder.header(name.as_str(), value.as_bytes());
            }
            Ok(builder.body(bytes).unwrap())
        }

        /// Send a streaming HTTP request.
        ///
        /// Returns [`OutboundStreamResult`] so callers cannot mistake an HTTP
        /// error body for a successful byte stream.
        pub async fn call_outbound_stream_raw(
            req: Request<Vec<u8>>,
        ) -> Result<OutboundStreamResult, LLMError> {
            let client = &*CLIENT;

            let method = req
                .method()
                .as_str()
                .parse::<reqwest::Method>()
                .map_err(|e| LLMError::InvalidRequest(e.to_string()))?;

            #[cfg(debug_assertions)]
            {
                let auth_hint = header_token_hint(req.headers().get(http::header::AUTHORIZATION));
                log::debug!(
                    "outbound.call_stream method={} uri={} content_type={} has_authorization={} auth_hint={} body_len={} body_summary={}",
                    req.method(),
                    req.uri(),
                    req.headers()
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    req.headers().contains_key(http::header::AUTHORIZATION),
                    auth_hint,
                    req.body().len(),
                    request_json_summary(&req)
                );
            }

            let mut rb = client.request(method, req.uri().to_string());

            for (name, value) in req.headers().iter() {
                let val_str = value
                    .to_str()
                    .map_err(|e| LLMError::InvalidRequest(e.to_string()))?;
                rb = rb.header(name.as_str(), val_str);
            }

            let resp = rb.body(req.into_body()).send().await?;
            let status = resp.status();
            if !status.is_success() {
                let headers = resp.headers().clone();
                let bytes = resp.bytes().await?.to_vec();
                #[cfg(debug_assertions)]
                log::debug!(
                    "outbound.call_stream error status={} content_type={} request_id={} body_preview={}",
                    status.as_u16(),
                    headers
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    headers
                        .get("x-request-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    redacted_error_body(&bytes, 2048)
                );
                #[cfg(not(debug_assertions))]
                log::debug!(
                    "outbound.call_stream error status={} content_type={} request_id={}",
                    status.as_u16(),
                    headers
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>"),
                    headers
                        .get("x-request-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("<missing>")
                );
                let mut builder = Response::builder().status(status.as_u16());
                for (name, value) in headers.iter() {
                    builder = builder.header(name.as_str(), value.as_bytes());
                }
                return Ok(OutboundStreamResult::Failure {
                    response: builder.body(bytes).unwrap(),
                });
            }

            Ok(OutboundStreamResult::Success {
                stream: Box::pin(resp.bytes_stream()),
            })
        }

        /// Send an HTTP request using the generic status classifier.
        pub async fn call_outbound(req: Request<Vec<u8>>) -> Result<Response<Vec<u8>>, LLMError> {
            let response = call_outbound_raw(req).await?;
            if response.status().is_success() {
                return Ok(response);
            }

            Err(classify_http_status(
                response.status().as_u16(),
                response.headers(),
                response.body(),
            ))
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub mod imp {
        use crate::error::LLMError;
        use http::{Request, Response};

        pub async fn call_outbound_raw(
            _req: Request<Vec<u8>>,
        ) -> Result<Response<Vec<u8>>, LLMError> {
            Err(LLMError::InvalidRequest("".into()))
        }

        pub async fn call_outbound_stream_raw(
            _req: Request<Vec<u8>>,
        ) -> Result<crate::outbound::OutboundStreamResult, LLMError> {
            Err(LLMError::InvalidRequest("".into()))
        }

        pub async fn call_outbound(_req: Request<Vec<u8>>) -> Result<Response<Vec<u8>>, LLMError> {
            Err(LLMError::InvalidRequest("".into()))
        }
    }
}

pub use http_client::imp::{call_outbound, call_outbound_raw, call_outbound_stream_raw};

pub(crate) async fn call_provider_outbound(
    request: http::Request<Vec<u8>>,
    openai_compatible: bool,
) -> Result<http::Response<Vec<u8>>, crate::error::LLMError> {
    let without_key = openai_compatible
        && !request.headers().contains_key(http::header::AUTHORIZATION)
        && url::Url::parse(&request.uri().to_string())
            .ok()
            .and_then(|url| url.join(".").ok())
            .is_some_and(|base| !crate::params::is_openai_api_url(&base));
    if !without_key {
        return call_outbound(request).await;
    }

    let response = call_outbound_raw(request).await?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if matches!(status.as_u16(), 401 | 403) {
        return Err(crate::error::LLMError::AuthError(format!(
            "Endpoint requires authentication (HTTP {status}). Set `api_key` for this provider. Remove `auth_type = \"none\"` to send the key; use `auth_type = \"api_key\"` to require it."
        )));
    }
    Err(crate::error::classify_http_status(
        status.as_u16(),
        response.headers(),
        response.body(),
    ))
}

#[cfg(test)]
#[path = "outbound/tests.rs"]
mod tests;
