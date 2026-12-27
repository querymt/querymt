//! Codec for the pinned stateless MCP-over-ACP v1 binding.

use querymt_agent_kernel::acp::protocol::{
    Error, InitializeResponse, McpRequestId, McpServerAcpId, MessageMcpRequest, MessageMcpResponse,
    Meta, ProtocolVersion,
};
use querymt_agent_kernel::agent::native_mcp::{
    NativeMcpAttribution, NativeMcpBindingFailure, NativeMcpBindingKind, NativeMcpFailure,
    NativeMcpMethod,
};
use serde_json::{Map, Value};

pub mod driver;
pub mod stdio_transport;

pub const PROTOCOL_VERSION: &str = "2026-07-28";
pub const MESSAGE_METHOD: &str = "mcp/message";

pub(crate) fn advertise_v1(response: &mut InitializeResponse) {
    if response.protocol_version == ProtocolVersion::V1 {
        response.agent_capabilities.mcp_capabilities.acp = true;
    }
}

pub(crate) fn reverse_request_error() -> Error {
    Error::invalid_request().data("MCP-over-ACP requests must originate from the agent")
}

pub fn encode_request(
    server: McpServerAcpId,
    id: McpRequestId,
    method: NativeMcpMethod,
    mut params: Map<String, Value>,
    attribution: Option<NativeMcpAttribution>,
    carrier_meta: Option<Meta>,
) -> MessageMcpRequest {
    let method = match method {
        NativeMcpMethod::Discover => "server/discover",
        NativeMcpMethod::ListTools => "tools/list",
        NativeMcpMethod::CallTool => "tools/call",
    };
    let mut meta = match params.remove("_meta") {
        Some(Value::Object(meta)) => meta,
        _ => Map::new(),
    };
    meta.insert(
        "io.modelcontextprotocol/protocolVersion".into(),
        PROTOCOL_VERSION.into(),
    );
    meta.insert(
        "io.modelcontextprotocol/clientCapabilities".into(),
        Value::Object(Map::new()),
    );
    meta.insert(
        "io.modelcontextprotocol/clientInfo".into(),
        serde_json::json!({
            "name": "QueryMT", "version": env!("CARGO_PKG_VERSION")
        }),
    );
    params.insert("_meta".into(), Value::Object(meta));
    let mut request = MessageMcpRequest::new(server, id, method)
        .params(params)
        .meta(carrier_meta);
    if let Some(attribution) = attribution {
        request = request
            .session_id(attribution.session_id)
            .tool_call_id(attribution.tool_call_id);
    }
    request
}

pub fn decode_carrier(carrier: Value) -> Result<MessageMcpResponse, NativeMcpFailure> {
    serde_json::from_value(carrier).map_err(|_| NativeMcpFailure::InvalidCarrier)
}

pub fn decode_reply(reply: Result<MessageMcpResponse, Error>) -> Result<Value, NativeMcpFailure> {
    match reply {
        Ok(MessageMcpResponse::Result {
            result: result @ Value::Object(_),
            ..
        }) => Ok(result),
        // The carrier permits null, but the supported MCP methods all return objects.
        Ok(MessageMcpResponse::Result { .. }) => Err(NativeMcpFailure::InvalidResult),
        Ok(MessageMcpResponse::Error { error, .. }) => {
            Err(NativeMcpFailure::Inner(Box::new(error)))
        }
        Ok(_) => Err(NativeMcpFailure::InvalidCarrier),
        Err(error) => Err(classify_outer_error(error.code.into())),
    }
}

/// The pinned RFD (optional attribution revision) uses the current JSON-RPC
/// binding codes. In particular, the SDK's former -33000..=-33002 codes are
/// unknown outer failures, not aliases. Do not retain outer messages or data.
fn classify_outer_error(code: i32) -> NativeMcpFailure {
    use NativeMcpBindingKind::*;
    let kind = match code {
        -32602 => InvalidParams,
        -32800 => Cancelled,
        -32004 => Overloaded,
        -32002 => Unavailable,
        -32603 => Backend,
        _ => Unknown,
    };
    NativeMcpFailure::Binding(NativeMcpBindingFailure { code, kind })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn carrier(raw: &str) -> Result<MessageMcpResponse, NativeMcpFailure> {
        let mut frame: Value = serde_json::from_str(raw).unwrap();
        decode_carrier(frame["result"].take())
    }

    #[test]
    fn no_inherited_metadata() {
        for (index, (method, name, params)) in [
            (NativeMcpMethod::Discover, "server/discover", json!({})),
            (NativeMcpMethod::CallTool, "tools/call", json!({"name":"read", "arguments": {"file":"test"}, "_meta":{"io.modelcontextprotocol/clientCapabilities":{"elicitation":{}}, "vendor/token":"keep"}})),
            (NativeMcpMethod::ListTools, "tools/list", json!({"cursor":"page-2"})),
        ].into_iter().enumerate() {
            let id = format!("logical-{index}");
            let request = encode_request(
                McpServerAcpId::new("p7"), McpRequestId::new(id.clone()), method,
                params.as_object().unwrap().clone(), None,
                (index == 1).then(|| serde_json::from_value(json!({"vendor/carrier": "separate"})).unwrap()),
            );
            let body = serde_json::to_value(request).unwrap();
            let frame = json!({"jsonrpc":"2.0", "id":index, "method":"mcp/message", "params":body});
            let body = &frame["params"];
            assert_eq!(body["serverId"], "p7");
            assert_eq!(body["requestId"], id);
            assert_eq!(body["method"], name);
            assert!(body.get("jsonrpc").is_none());
            assert!(body.get("id").is_none());
            let meta = &body["params"]["_meta"];
            assert_eq!(meta["io.modelcontextprotocol/protocolVersion"], "2026-07-28");
            assert_eq!(meta["io.modelcontextprotocol/clientCapabilities"], json!({}));
            assert_eq!(meta["io.modelcontextprotocol/clientInfo"]["name"], "QueryMT");
            assert_eq!(meta["io.modelcontextprotocol/clientInfo"]["version"], env!("CARGO_PKG_VERSION"));
            assert!(meta.get("vendor/carrier").is_none());
            if index == 1 {
                assert_eq!(meta["vendor/token"], "keep");
                assert_eq!(body["_meta"], json!({"vendor/carrier":"separate"}));
                assert_eq!(body["params"]["arguments"], params["arguments"]);
            } else {
                assert!(meta.get("vendor/token").is_none());
                assert!(body.get("_meta").is_none());
            }
        }
    }

    #[test]
    fn carrier_presence_survives_decoding() {
        let result = carrier(
            r#"{"jsonrpc":"2.0","id":7,"result":{"result":null,"error":{"code":-32602,"message":"wrong branch"},"_meta":false,"extension":true}}"#,
        );
        assert!(matches!(
            result,
            Ok(MessageMcpResponse::Result {
                result: Value::Null,
                meta: None
            })
        ));
        assert!(matches!(
            decode_reply(result.map_err(|_| Error::internal_error())),
            Err(NativeMcpFailure::InvalidResult)
        ));
        for raw in [
            r#"{"jsonrpc":"2.0","id":8,"result":{"_meta":null,"extension":true}}"#,
            r#"{"jsonrpc":"2.0","id":9,"result":{"error":{"message":"missing code"}}}"#,
        ] {
            assert!(matches!(
                carrier(raw),
                Err(NativeMcpFailure::InvalidCarrier)
            ));
        }
        let Ok(value) = decode_reply(carrier(r#"{"jsonrpc":"2.0","id":10,"result":{"result":{"content":[],"extension":{"a":1}},"_meta":[],"extension":"ignored"}}"#).map_err(|_| Error::internal_error())) else { panic!("expected result") };
        assert_eq!(value, json!({"content":[],"extension":{"a":1}}));
    }

    #[test]
    fn inner_errors_remain_mcp_errors() {
        for (code, extra) in [
            (-32000, ",\"data\":null"),
            (-32602, ""),
            (-32021, ",\"data\":{\"requestState\":42}"),
            (
                -32022,
                ",\"data\":{\"supported\":[\"2026-07-28\"],\"requested\":\"other\"}",
            ),
        ] {
            let inner = format!(
                r#"{{"code":{code},"message":"provider failure","extension":{{"private":true}}{extra}}}"#
            );
            let raw = format!(
                r#"{{"jsonrpc":"2.0","id":"hop","result":{{"error":{inner},"_meta":"ignored"}}}}"#
            );
            let outcome = decode_reply(carrier(&raw).map_err(|_| Error::internal_error()));
            let Err(NativeMcpFailure::Inner(error)) = outcome else {
                panic!("expected MCP error {code}")
            };
            assert_eq!(
                serde_json::to_value(error).unwrap(),
                serde_json::from_str::<Value>(&inner).unwrap()
            );
        }
    }

    #[test]
    fn outer_codes_cannot_cross_domains() {
        use NativeMcpBindingKind::*;
        for (code, kind) in [
            (-32602, InvalidParams),
            (-32800, Cancelled),
            (-32004, Overloaded),
            (-32002, Unavailable),
            (-32603, Backend),
            (-32000, Unknown),
            (-33000, Unknown),
            (-33001, Unknown),
            (-33002, Unknown),
        ] {
            let raw = format!(
                r#"{{"jsonrpc":"2.0","id":17,"error":{{"code":{code},"message":"private","data":{{"x":42}}}}}}"#
            );
            let frame: Value = serde_json::from_str(&raw).unwrap();
            let provider_error = serde_json::from_value(frame["error"].clone()).unwrap();
            let Err(NativeMcpFailure::Binding(error)) = decode_reply(Err(provider_error)) else {
                panic!("expected binding error {code}")
            };
            assert_eq!(error, NativeMcpBindingFailure { code, kind });
        }
    }
}
