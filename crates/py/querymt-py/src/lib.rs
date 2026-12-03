use ::querymt::chat::{
    ChatCall, ChatInputPart, ChatMessage, ChatRole, FinishReason, MediaKind, StreamChunk, Tool,
};
use ::querymt::dynamic::PluginRegistryDynamicExt;
use ::querymt::plugin::host::PluginRegistry;
use ::querymt::{LLMBuilder, LLMProvider, ToolCall, Usage};
use anyhow::{Result, anyhow};
use base64::Engine;
use futures_util::StreamExt;
use pyo3::exceptions::{PyRuntimeError, PyStopAsyncIteration};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySequence};
use querymt_remote::peer_access::{MeshAccessConfig, PeerGrant};
use querymt_remote::{
    LanDiscovery, LanMeshConfig, MeshAccessStore, MeshChatProvider, MeshRuntimeConfig,
    MeshRuntimeHandle, MeshStateStore, ModelAllowlistBackend, NodeId, ProviderShare,
    RegistryProviderBackend, RemoteProviderBackend, RemoteProviderHostError, StaticCatalogBackend,
    bootstrap_mesh_runtime_with_policy, find_provider_on_mesh,
};
use serde_json::{Map, Number, Value};
use std::future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[pyclass(name = "Registry")]
struct PyRegistry {
    inner: Arc<PluginRegistry>,
}

#[pyclass(name = "Provider")]
struct PyProvider {
    inner: Arc<dyn LLMProvider>,
}

#[pyclass(name = "ChatStream")]
struct PyChatStream {
    rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Result<PyStreamChunk, String>>>>,
}

#[pyclass(name = "MeshRuntime")]
struct PyMeshRuntime {
    inner: MeshRuntimeHandle,
    /// The access of private-network peers that have no saved grant.
    lan: PeerGrant,
}

#[pyclass(name = "ProviderShare")]
struct PyProviderShare {
    _runtime: MeshRuntimeHandle,
    _share: ProviderShare,
}

#[pyclass(name = "ChatResponse")]
struct PyChatResponse {
    #[pyo3(get)]
    text: Option<String>,
    #[pyo3(get)]
    thinking: Option<String>,
    #[pyo3(get)]
    finish_reason: Option<String>,
    #[pyo3(get)]
    usage: Option<PyUsage>,
    #[pyo3(get)]
    tool_calls: Vec<PyToolCall>,
    /// Canonical structured output as JSON.
    output: Option<Value>,
}

#[pyclass(name = "Usage")]
#[derive(Clone)]
struct PyUsage {
    #[pyo3(get)]
    input_tokens: u32,
    #[pyo3(get)]
    output_tokens: u32,
    #[pyo3(get)]
    reasoning_tokens: u32,
    #[pyo3(get)]
    cache_read: u32,
    #[pyo3(get)]
    cache_write: u32,
    /// Five-minute share of `cache_write`; `None` when the provider gave no breakdown.
    #[pyo3(get)]
    cache_write_5m_tokens: Option<u32>,
    /// One-hour share of `cache_write`; `None` when the provider gave no breakdown.
    #[pyo3(get)]
    cache_write_1h_tokens: Option<u32>,
}

#[pyclass(name = "ToolCall")]
#[derive(Clone)]
struct PyToolCall {
    #[pyo3(get)]
    id: String,
    #[pyo3(get)]
    call_type: String,
    #[pyo3(get)]
    name: String,
    #[pyo3(get)]
    arguments: String,
}

#[pyclass(name = "StreamChunk")]
#[derive(Clone)]
struct PyStreamChunk {
    #[pyo3(get)]
    kind: String,
    data: Value,
}

#[pymethods]
impl PyRegistry {
    #[staticmethod]
    fn default<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let registry = default_registry().await.map_err(into_py_err)?;
            Python::attach(|py| {
                Py::new(
                    py,
                    PyRegistry {
                        inner: Arc::new(registry),
                    },
                )
            })
        })
    }

    #[staticmethod]
    fn from_path<'py>(py: Python<'py>, path: String) -> PyResult<Bound<'py, PyAny>> {
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let mut registry = PluginRegistry::from_path(&path).map_err(into_py_err)?;
            registry.register_dynamic_loaders();
            Python::attach(|py| {
                Py::new(
                    py,
                    PyRegistry {
                        inner: Arc::new(registry),
                    },
                )
            })
        })
    }

    #[staticmethod]
    fn empty(py: Python<'_>) -> PyResult<Py<Self>> {
        Py::new(
            py,
            PyRegistry {
                inner: Arc::new(PluginRegistry::empty()),
            },
        )
    }

    fn load_all_plugins<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let registry = Arc::clone(&self.inner);
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            registry.load_all_plugins().await;
            Python::attach(|py| Ok(py.None()))
        })
    }

    fn list_providers(&self) -> Vec<String> {
        self.inner
            .list_provider_names()
            .into_iter()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn list_models<'py>(&self, py: Python<'py>, provider: String) -> PyResult<Bound<'py, PyAny>> {
        let registry = Arc::clone(&self.inner);
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let models = registry.list_models(&provider).await.map_err(into_py_err)?;
            Python::attach(|py| Ok(models.into_pyobject(py)?.into_any().unbind()))
        })
    }

    #[pyo3(signature = (provider, model, params=None, api_key=None, base_url=None))]
    fn provider<'py>(
        &self,
        py: Python<'py>,
        provider: String,
        model: String,
        params: Option<Py<PyAny>>,
        api_key: Option<String>,
        base_url: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let registry = Arc::clone(&self.inner);
        let params_json =
            python_opt_to_json(params.as_ref().map(|value| value.bind(py))).map_err(into_py_err)?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let provider =
                build_provider(&registry, &provider, &model, params_json, api_key, base_url)
                    .await
                    .map_err(into_py_err)?;
            Python::attach(|py| Py::new(py, PyProvider { inner: provider }))
        })
    }
}

#[pymethods]
impl PyProvider {
    fn chat<'py>(&self, py: Python<'py>, messages: Py<PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let provider = Arc::clone(&self.inner);
        let messages = py_messages_to_rust(messages.bind(py)).map_err(into_py_err)?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let response = provider
                .chat(&ChatCall::new(&messages))
                .await
                .map_err(into_py_err)?;
            let response = chat_output_to_python(&response);
            Python::attach(|py| Py::new(py, response))
        })
    }

    fn supports_streaming(&self) -> bool {
        self.inner.capabilities().streaming
    }

    #[pyo3(signature = (messages, tools=None))]
    fn chat_with_tools<'py>(
        &self,
        py: Python<'py>,
        messages: Py<PyAny>,
        tools: Option<Py<PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let provider = Arc::clone(&self.inner);
        let messages = py_messages_to_rust(messages.bind(py)).map_err(into_py_err)?;
        let tools = python_tools_to_rust(tools.as_ref().map(|value| value.bind(py)))
            .map_err(into_py_err)?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let response = provider
                .chat(&ChatCall::new(&messages).maybe_tools(tools.as_deref()))
                .await
                .map_err(into_py_err)?;
            let response = chat_output_to_python(&response);
            Python::attach(|py| Py::new(py, response))
        })
    }

    fn chat_stream<'py>(
        &self,
        py: Python<'py>,
        messages: Py<PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let provider = Arc::clone(&self.inner);
        let messages = py_messages_to_rust(messages.bind(py)).map_err(into_py_err)?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let stream = provider
                .chat_stream(&ChatCall::new(&messages))
                .await
                .map_err(into_py_err)?;
            let stream = stream_to_python(stream);
            Python::attach(|py| Py::new(py, stream))
        })
    }

    #[pyo3(signature = (messages, tools=None))]
    fn chat_stream_with_tools<'py>(
        &self,
        py: Python<'py>,
        messages: Py<PyAny>,
        tools: Option<Py<PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let provider = Arc::clone(&self.inner);
        let messages = py_messages_to_rust(messages.bind(py)).map_err(into_py_err)?;
        let tools = python_tools_to_rust(tools.as_ref().map(|value| value.bind(py)))
            .map_err(into_py_err)?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let stream = provider
                .chat_stream(&ChatCall::new(&messages).maybe_tools(tools.as_deref()))
                .await
                .map_err(into_py_err)?;
            let stream = stream_to_python(stream);
            Python::attach(|py| Py::new(py, stream))
        })
    }
}

/// The access of private-network peers without a saved grant, from the value of
/// the `lan_access` keyword.
fn parse_lan_access(value: Option<&str>) -> PyResult<PeerGrant> {
    match value {
        None | Some("none") => Ok(PeerGrant::None),
        Some("full") => Ok(PeerGrant::Full),
        Some(other) => Err(pyo3::exceptions::PyValueError::new_err(format!(
            "lan_access must be 'none' or 'full', not '{other}'"
        ))),
    }
}

/// The configuration of a LAN runtime, with `lan` as the access of peers on a
/// private network that have no saved grant.
fn lan_runtime_config(
    node_name: Option<String>,
    listen: Option<String>,
    request_timeout: Duration,
    stream_reconnect_grace: Duration,
    lan: PeerGrant,
) -> MeshRuntimeConfig {
    MeshRuntimeConfig {
        enabled: true,
        lan: Some(LanMeshConfig {
            listen: Some(listen.unwrap_or_else(|| "/ip4/0.0.0.0/tcp/0".to_string())),
            discovery: LanDiscovery::Mdns,
            directory: querymt_remote::mesh_runtime_config::DirectoryMode::Cached,
        }),
        iroh_enabled: false,
        iroh_gso: true,
        iroh_dns: None,
        iroh_scopes: Vec::new(),
        identity_file: None,
        request_timeout,
        stream_reconnect_grace,
        node_name,
        peers: Vec::new(),
        auto_fallback: false,
        access: MeshAccessConfig {
            lan,
            trust: Vec::new(),
        },
    }
}

/// Start a runtime that enforces peer access. Grants come from the mesh state file
/// at `peer_access_store`, or are kept in memory without one.
async fn start_lan_runtime(
    config: &MeshRuntimeConfig,
    peer_access_store: Option<PathBuf>,
) -> Result<MeshRuntimeHandle> {
    let owner = match peer_access_store {
        Some(path) => tokio::task::spawn_blocking(move || MeshStateStore::shared(&path))
            .await
            .map_err(|error| anyhow!(error))?
            .map_err(|error| anyhow!(error))?,
        None => MeshStateStore::in_memory(),
    };
    Ok(bootstrap_mesh_runtime_with_policy(config, Arc::new(MeshAccessStore::new(owner))).await?)
}

/// Whether nothing is shared with any peer: the LAN default is No access and the
/// runtime holds no saved grant.
async fn shares_with_nobody(runtime: &MeshRuntimeHandle, lan: &PeerGrant) -> bool {
    if *lan != PeerGrant::None {
        return false;
    }
    let host = NodeId::from_peer_id(*runtime.peer_id());
    match runtime
        .as_mesh_handle()
        .quota_store()
        .managed_peers(&host)
        .await
    {
        Ok(peers) => peers.is_empty(),
        // An unreadable policy is not evidence that nothing is granted.
        Err(_) => false,
    }
}

/// Share `allowed_models` of `provider` from `backend` on the mesh. When no peer
/// can use the share yet, logs a warning and returns its text, so a Python
/// caller can also raise it through `warnings` (no `log` backend is installed
/// in a Python process).
async fn share_models<B>(
    runtime: &MeshRuntimeHandle,
    lan: &PeerGrant,
    backend: B,
    provider: String,
    allowed_models: Vec<String>,
    label: Option<String>,
) -> (ProviderShare, Option<String>)
where
    B: RemoteProviderBackend<Error = RemoteProviderHostError> + 'static,
{
    let backend =
        ModelAllowlistBackend::new(backend).allow_models(provider.clone(), allowed_models.clone());
    let catalog = StaticCatalogBackend::provider_models(
        runtime.peer_id().to_string(),
        label,
        provider.clone(),
        allowed_models,
    );
    let share = ProviderShare::new(Arc::new(backend), Arc::new(catalog));
    share.register_on_mesh(runtime).await;
    let warning = if shares_with_nobody(runtime, lan).await {
        let warning = format!(
            "provider '{provider}' is shared, but no peer can use it: the LAN default is \
             no access and this runtime has no saved grant. Pass lan_access=\"full\" to \
             MeshRuntime.lan() to share with peers on a trusted network, or a \
             peer_access_store with grants."
        );
        log::warn!("{warning}");
        Some(warning)
    } else {
        None
    };
    (share, warning)
}

#[pymethods]
impl PyMeshRuntime {
    /// Start a LAN runtime. The runtime always enforces peer access: a peer can use
    /// a shared provider only when it has a saved grant or the LAN default allows it.
    ///
    /// `peer_access_store` is the path of a mesh state file that keeps grants and
    /// quotas across restarts. Without it, grants live in memory, start empty and
    /// are lost when the runtime stops.
    ///
    /// `lan_access` (`"none"` or `"full"`, default `"none"`) is the access of peers
    /// connected from a private-network address that have no saved grant. With
    /// `"none"`, nothing is shared until a grant exists; use `"full"` on a trusted
    /// network to let those peers use what this node shares. It works with or
    /// without `peer_access_store`. Any other value raises `ValueError`.
    #[staticmethod]
    #[pyo3(signature = (node_name=None, listen=None, request_timeout_secs=300, stream_reconnect_grace_secs=120, *, peer_access_store=None, lan_access=None))]
    fn lan<'py>(
        py: Python<'py>,
        node_name: Option<String>,
        listen: Option<String>,
        request_timeout_secs: u64,
        stream_reconnect_grace_secs: u64,
        peer_access_store: Option<PathBuf>,
        lan_access: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let lan = parse_lan_access(lan_access.as_deref())?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let config = lan_runtime_config(
                node_name,
                listen,
                Duration::from_secs(request_timeout_secs),
                Duration::from_secs(stream_reconnect_grace_secs),
                lan.clone(),
            );
            let runtime = start_lan_runtime(&config, peer_access_store)
                .await
                .map_err(into_py_err)?;
            Python::attach(|py| {
                Py::new(
                    py,
                    PyMeshRuntime {
                        inner: runtime,
                        lan,
                    },
                )
            })
        })
    }

    #[getter]
    fn peer_id(&self) -> String {
        self.inner.peer_id().to_string()
    }

    fn known_peers(&self) -> Vec<String> {
        self.inner
            .known_peer_ids()
            .into_iter()
            .map(|peer| peer.to_string())
            .collect()
    }

    fn active_scopes(&self) -> Vec<String> {
        self.inner
            .active_scopes()
            .into_iter()
            .map(|scope| scope.to_string())
            .collect()
    }

    #[pyo3(signature = (registry, provider, allowed_models, label=None))]
    fn share_provider<'py>(
        &self,
        py: Python<'py>,
        registry: PyRef<'py, PyRegistry>,
        provider: String,
        allowed_models: Vec<String>,
        label: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let runtime = self.inner.clone();
        let lan = self.lan.clone();
        let registry = Arc::clone(&registry.inner);
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let (share, warning) = share_models(
                &runtime,
                &lan,
                RegistryProviderBackend::new(registry),
                provider,
                allowed_models,
                label,
            )
            .await;
            Python::attach(|py| {
                if let Some(warning) = warning {
                    py.import("warnings")?.call_method1(
                        "warn",
                        (warning, py.get_type::<pyo3::exceptions::PyUserWarning>()),
                    )?;
                }
                Py::new(
                    py,
                    PyProviderShare {
                        _runtime: runtime,
                        _share: share,
                    },
                )
            })
        })
    }

    #[pyo3(signature = (provider, model, params=None))]
    fn find_provider<'py>(
        &self,
        py: Python<'py>,
        provider: String,
        model: String,
        params: Option<Py<PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let runtime = self.inner.clone();
        let params_json =
            python_opt_to_json(params.as_ref().map(|value| value.bind(py))).map_err(into_py_err)?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let node_id = find_provider_on_mesh(runtime.as_mesh_handle(), &provider, &model)
                .await
                .ok_or_else(|| {
                    anyhow!("provider '{provider}' with model '{model}' not found on mesh")
                })
                .map_err(into_py_err)?;
            let provider = Arc::new(
                MeshChatProvider::from_node_id(
                    runtime.as_mesh_handle(),
                    &node_id,
                    &provider,
                    &model,
                )
                .with_params(params_json),
            ) as Arc<dyn LLMProvider>;
            Python::attach(|py| Py::new(py, PyProvider { inner: provider }))
        })
    }
}

#[pymethods]
impl PyProviderShare {
    fn wait<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            future::pending::<()>().await;
            #[allow(unreachable_code)]
            Python::attach(|py| Ok(py.None()))
        })
    }
}

#[pymethods]
impl PyChatResponse {
    fn __str__(&self) -> String {
        self.text.clone().unwrap_or_default()
    }

    #[getter]
    fn output<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        match &self.output {
            Some(value) => json_to_python(py, value),
            None => Ok(py.None().into_bound(py).clone()),
        }
    }
}

#[pymethods]
impl PyStreamChunk {
    #[getter]
    fn data<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        json_to_python(py, &self.data)
    }
}

#[pymethods]
impl PyChatStream {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__<'py>(slf: PyRef<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let rx = Arc::clone(&slf.rx);
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let mut guard = rx.lock().await;
            match guard.recv().await {
                Some(Ok(chunk)) => Python::attach(|py| Py::new(py, chunk)),
                Some(Err(err)) => Err(PyRuntimeError::new_err(err)),
                None => Err(PyStopAsyncIteration::new_err("stream ended")),
            }
        })
    }
}

fn chat_output_to_python(output: &::querymt::chat::ChatOutput) -> PyChatResponse {
    PyChatResponse {
        text: output.text(),
        thinking: output.thinking(),
        finish_reason: output.finish_reason.map(finish_reason_to_string),
        usage: output.usage.clone().map(usage_to_python),
        tool_calls: output
            .tool_calls()
            .unwrap_or_default()
            .into_iter()
            .map(tool_call_to_python)
            .collect(),
        output: serde_json::to_value(output).ok(),
    }
}

fn finish_reason_to_string(reason: FinishReason) -> String {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ContentFilter => "content_filter",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::Error => "error",
        FinishReason::Other => "other",
        FinishReason::Unknown => "unknown",
    }
    .to_string()
}

fn usage_to_python(usage: Usage) -> PyUsage {
    PyUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        cache_read: usage.cache_read,
        cache_write: usage.cache_write,
        cache_write_5m_tokens: usage.cache_write_tiers.and_then(|t| t.five_minute),
        cache_write_1h_tokens: usage.cache_write_tiers.and_then(|t| t.one_hour),
    }
}

fn tool_call_to_python(call: ToolCall) -> PyToolCall {
    PyToolCall {
        id: call.id,
        call_type: call.call_type,
        name: call.function.name,
        arguments: call.function.arguments,
    }
}

fn stream_to_python(
    mut stream: std::pin::Pin<
        Box<
            dyn futures_util::Stream<Item = Result<StreamChunk, ::querymt::error::LLMError>> + Send,
        >,
    >,
) -> PyChatStream {
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    tokio::spawn(async move {
        while let Some(item) = stream.next().await {
            let mapped = item
                .map(stream_chunk_to_python)
                .map_err(|err| err.to_string());
            if tx.send(mapped).await.is_err() {
                break;
            }
        }
    });
    PyChatStream {
        rx: Arc::new(tokio::sync::Mutex::new(rx)),
    }
}

fn stream_chunk_to_python(chunk: StreamChunk) -> PyStreamChunk {
    let (kind, data) = match chunk {
        StreamChunk::Structured(event) => (
            "structured",
            // Serialization failure must not panic across the FFI boundary.
            serde_json::to_value(event).unwrap_or(serde_json::Value::Null),
        ),
        StreamChunk::Text(text) => ("text", serde_json::json!({ "text": text })),
        StreamChunk::Thinking(text) => ("thinking", serde_json::json!({ "text": text })),
        StreamChunk::ThinkingSignature(signature) => (
            "thinking_signature",
            serde_json::json!({ "signature": signature }),
        ),
        StreamChunk::RedactedThinking(data) => {
            ("redacted_thinking", serde_json::json!({ "data": data }))
        }
        StreamChunk::ToolUseStart { index, id, name } => (
            "tool_use_start",
            serde_json::json!({ "index": index, "id": id, "name": name }),
        ),
        StreamChunk::ToolUseInputDelta {
            index,
            partial_json,
        } => (
            "tool_use_input_delta",
            serde_json::json!({ "index": index, "partial_json": partial_json }),
        ),
        StreamChunk::ToolUseComplete {
            index, tool_call, ..
        } => (
            "tool_use_complete",
            serde_json::json!({
                "index": index,
                "tool_call": {
                    "id": tool_call.id,
                    "call_type": tool_call.call_type,
                    "function": {
                        "name": tool_call.function.name,
                        "arguments": tool_call.function.arguments,
                    }
                }
            }),
        ),
        StreamChunk::Usage(usage) => (
            "usage",
            serde_json::json!({
                "input_tokens": usage.input_tokens,
                "output_tokens": usage.output_tokens,
                "reasoning_tokens": usage.reasoning_tokens,
                "cache_read": usage.cache_read,
                "cache_write": usage.cache_write,
                "cache_write_5m_tokens": usage.cache_write_tiers.and_then(|t| t.five_minute),
                "cache_write_1h_tokens": usage.cache_write_tiers.and_then(|t| t.one_hour),
            }),
        ),
        StreamChunk::Done { finish_reason } => (
            "done",
            serde_json::json!({ "finish_reason": finish_reason_to_string(finish_reason) }),
        ),
    };

    PyStreamChunk {
        kind: kind.to_string(),
        data,
    }
}

fn json_to_python<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    match value {
        Value::Null => Ok(py.None().into_bound(py)),
        Value::Bool(v) => Ok(<pyo3::Bound<'_, pyo3::types::PyBool> as Clone>::clone(
            &pyo3::types::PyBool::new(py, *v),
        )
        .into_any()),
        Value::Number(v) => {
            if let Some(i) = v.as_i64() {
                Ok(i.into_pyobject(py)?.into_any())
            } else if let Some(u) = v.as_u64() {
                Ok(u.into_pyobject(py)?.into_any())
            } else if let Some(f) = v.as_f64() {
                Ok(f.into_pyobject(py)?.into_any())
            } else {
                Ok(py.None().into_bound(py))
            }
        }
        Value::String(v) => Ok(v.into_pyobject(py)?.into_any()),
        Value::Array(items) => {
            let out = PyList::empty(py);
            for item in items {
                out.append(json_to_python(py, item)?)?;
            }
            Ok(out.into_any())
        }
        Value::Object(map) => {
            let out = PyDict::new(py);
            for (key, value) in map {
                out.set_item(key, json_to_python(py, value)?)?;
            }
            Ok(out.into_any())
        }
    }
}

async fn default_registry() -> Result<PluginRegistry> {
    if let Err(err) = ::querymt::providers::update_providers_if_stale().await {
        log::warn!("Failed to update providers metadata cache: {}", err);
    }

    let cfg_path = querymt_utils::providers::get_providers_config(None).await?;
    let mut registry = PluginRegistry::from_path(&cfg_path)?;
    registry.register_dynamic_loaders();
    Ok(registry)
}

async fn build_provider(
    registry: &PluginRegistry,
    provider: &str,
    model: &str,
    params: Option<Value>,
    api_key: Option<String>,
    base_url: Option<String>,
) -> Result<Arc<dyn LLMProvider>> {
    let mut builder = LLMBuilder::new().provider(provider).model(model);
    if let Some(params) = params.as_ref() {
        builder = builder.parameters_from_value(params);
    }
    if let Some(api_key) = api_key {
        builder = builder.api_key(api_key);
    }
    if let Some(base_url) = base_url {
        builder = builder.base_url(base_url);
    }
    let provider = builder.build_with(registry).await?;
    Ok(Arc::from(provider))
}

fn python_tools_to_rust(tools: Option<&Bound<'_, PyAny>>) -> Result<Option<Vec<Tool>>> {
    let Some(tools) = tools else {
        return Ok(None);
    };

    let seq = tools
        .cast::<PySequence>()
        .map_err(|_| anyhow!("tools must be a sequence"))?;
    let mut out = Vec::with_capacity(seq.len()?);
    for item in seq.try_iter()? {
        let item = item?;
        let value = python_to_json(&item)?;
        let tool: Tool = serde_json::from_value(value)?;
        out.push(tool);
    }
    Ok(Some(out))
}

fn py_messages_to_rust(messages: &Bound<'_, PyAny>) -> Result<Vec<ChatMessage>> {
    let seq = messages
        .cast::<PySequence>()
        .map_err(|_| anyhow!("messages must be a sequence"))?;
    let mut out = Vec::with_capacity(seq.len()?);
    for item in seq.try_iter()? {
        let item = item?;
        let dict = item
            .cast::<PyDict>()
            .map_err(|_| anyhow!("each message must be a dict"))?;

        out.push(py_message_to_rust(dict)?);
    }
    Ok(out)
}

fn py_message_to_rust(message: &Bound<'_, PyDict>) -> Result<ChatMessage> {
    let role = message
        .get_item("role")?
        .ok_or_else(|| anyhow!("message.role is required"))?
        .extract::<String>()?;

    // Optional canonical structured output, passed through as JSON so Python
    // callers can replay item-aware history losslessly. An assistant turn
    // carries exactly one authoritative payload, so `output` takes precedence
    // over any portable `content` projection.
    let output = match message.get_item("output")? {
        Some(value) if !value.is_none() => {
            let json = python_to_json(&value)?;
            Some(
                serde_json::from_value::<::querymt::chat::ChatOutput>(json)
                    .map_err(|e| anyhow!("message.output is not valid structured output: {e}"))?,
            )
        }
        _ => None,
    };

    let input = match message.get_item("input")? {
        Some(value) if !value.is_none() => {
            let json = python_to_json(&value)?;
            Some(
                serde_json::from_value::<Vec<ChatInputPart>>(json)
                    .map_err(|e| anyhow!("message.input is not valid canonical input: {e}"))?,
            )
        }
        _ => None,
    };
    let content = message.get_item("content")?;

    if output.is_some() && (input.is_some() || content.is_some()) {
        return Err(anyhow!(
            "message cannot mix canonical output with input or legacy content"
        ));
    }
    if input.is_some() && content.is_some() {
        return Err(anyhow!(
            "message cannot mix canonical input with legacy content"
        ));
    }

    match role.as_str() {
        "assistant" => {
            if let Some(output) = output {
                return ChatMessage::try_from_assistant_output(output).map_err(Into::into);
            }
            if let Some(input) = input {
                return Ok(ChatMessage::from_user_parts(input).with_role(ChatRole::Assistant));
            }
            let content = content.ok_or_else(|| anyhow!("assistant message requires output"))?;
            let input_parts = py_content_to_rust(&content)?;
            Ok(ChatMessage::from_user_parts(input_parts).with_role(ChatRole::Assistant))
        }
        "user" => {
            if output.is_some() {
                return Err(anyhow!("user messages cannot carry structured output"));
            }
            if let Some(input) = input {
                return Ok(ChatMessage::from_user_parts(input));
            }
            let content = content.ok_or_else(|| anyhow!("user message requires input"))?;
            let parts = py_content_to_rust(&content)?;
            Ok(ChatMessage::from_user_parts(parts))
        }
        "tool" => {
            if output.is_some() {
                return Err(anyhow!("tool messages cannot carry structured output"));
            }
            if let Some(input) = input {
                return Ok(ChatMessage::from_user_parts(input).with_role(ChatRole::Assistant));
            }
            let content = content.ok_or_else(|| anyhow!("tool message requires input"))?;
            let parts = py_content_to_rust(&content)?;
            Ok(ChatMessage::from_user_parts(parts).with_role(ChatRole::Assistant))
        }
        other => Err(anyhow!("unsupported role '{}'", other)),
    }
}

/// Read a legacy Python `content` value into canonical input parts.
fn py_content_to_rust(content: &Bound<'_, PyAny>) -> Result<Vec<ChatInputPart>> {
    if let Ok(text) = content.extract::<String>() {
        return Ok(vec![ChatInputPart::text(text)]);
    }

    if let Ok(blocks) = content.cast::<PyList>() {
        let mut parts = Vec::new();
        for item in blocks.iter() {
            let dict = item
                .cast::<PyDict>()
                .map_err(|_| anyhow!("each content block must be a dict"))?;
            parts.push(py_block_to_rust(dict)?);
        }
        return Ok(parts);
    }

    Err(anyhow!(
        "message.content must be a string or a list of content block dicts"
    ))
}

fn py_block_to_rust(block: &Bound<'_, PyDict>) -> Result<ChatInputPart> {
    let kind = block
        .get_item("type")?
        .ok_or_else(|| anyhow!("content block type is required"))?
        .extract::<String>()?;

    match kind.as_str() {
        "text" => Ok(ChatInputPart::text(
            block
                .get_item("text")?
                .ok_or_else(|| anyhow!("text block requires 'text'"))?
                .extract::<String>()?,
        )),
        "image" => Ok(inline_media_part(
            MediaKind::Image,
            &block
                .get_item("mime_type")?
                .ok_or_else(|| anyhow!("image block requires 'mime_type'"))?
                .extract::<String>()?,
            decode_bytes(block, "data")?,
        )?),
        "image_url" => Ok(url_media_part(
            MediaKind::Image,
            block
                .get_item("url")?
                .ok_or_else(|| anyhow!("image_url block requires 'url'"))?
                .extract::<String>()?,
            None,
        )?),
        "pdf" => Ok(inline_media_part(
            MediaKind::Document,
            "application/pdf",
            decode_bytes(block, "data")?,
        )?),
        "audio" => Ok(inline_media_part(
            MediaKind::Audio,
            &block
                .get_item("mime_type")?
                .ok_or_else(|| anyhow!("audio block requires 'mime_type'"))?
                .extract::<String>()?,
            decode_bytes(block, "data")?,
        )?),
        "resource_link" => Ok(url_media_part(
            MediaKind::Other,
            block
                .get_item("uri")?
                .ok_or_else(|| anyhow!("resource_link block requires 'uri'"))?
                .extract::<String>()?,
            optional_string(block, "name")?,
        )?),
        // Generated semantics: no ordinary-input representation. Rejected in a
        // plain `content` list and only meaningful via `output`.
        "thinking" | "tool_use" => Err(anyhow!(
            "'{kind}' is generated content and cannot appear in message.content; \
             pass it in the assistant message's structured 'output' instead"
        )),
        "tool_result" => py_tool_result_to_rust(block),
        other => Err(anyhow!("unsupported content block type '{}'", other)),
    }
}

/// Convert a `tool_result` block into a bounded correlated input part.
///
/// The inner parts are [`ToolResultPart`]s, which cannot nest another result, so
/// nesting is rejected explicitly instead of recursing.
fn py_tool_result_to_rust(block: &Bound<'_, PyDict>) -> Result<ChatInputPart> {
    let mut result = ::querymt::chat::ToolResult::new(
        block
            .get_item("id")?
            .ok_or_else(|| anyhow!("tool_result block requires 'id'"))?
            .extract::<String>()?,
    );
    result.name = optional_string(block, "name")?;
    result.is_error = optional_bool(block, "is_error")?.unwrap_or(false);

    let content = block
        .get_item("content")?
        .ok_or_else(|| anyhow!("tool_result block requires 'content'"))?;

    if let Ok(text) = content.extract::<String>() {
        result
            .parts
            .push(::querymt::chat::ToolResultPart::text(text));
        return Ok(ChatInputPart::tool_result(result));
    }

    let blocks = content
        .cast::<PyList>()
        .map_err(|_| anyhow!("tool_result content must be a string or a list of block dicts"))?;

    for item in blocks.iter() {
        let dict = item
            .cast::<PyDict>()
            .map_err(|_| anyhow!("each tool_result content block must be a dict"))?;
        let kind = block_type_name(dict)?;
        match kind.as_str() {
            "text" => result.parts.push(::querymt::chat::ToolResultPart::text(
                dict.get_item("text")?
                    .ok_or_else(|| anyhow!("text block requires 'text'"))?
                    .extract::<String>()?,
            )),
            "image" | "pdf" | "audio" => {
                let (kind, mime) = match kind.as_str() {
                    "image" => (
                        MediaKind::Image,
                        Some(
                            dict.get_item("mime_type")?
                                .ok_or_else(|| anyhow!("image block requires 'mime_type'"))?
                                .extract::<String>()?,
                        ),
                    ),
                    "pdf" => (MediaKind::Document, Some("application/pdf".to_string())),
                    _ => (
                        MediaKind::Audio,
                        Some(
                            dict.get_item("mime_type")?
                                .ok_or_else(|| anyhow!("audio block requires 'mime_type'"))?
                                .extract::<String>()?,
                        ),
                    ),
                };
                result
                    .parts
                    .push(::querymt::chat::ToolResultPart::Attachment(Box::new(
                        block_attachment(kind, mime, decode_bytes(dict, "data")?)?,
                    )));
            }
            other => {
                return Err(anyhow!(
                    "tool_result content cannot contain '{other}' blocks; \
                     a tool result holds only text and media parts"
                ));
            }
        }
    }

    Ok(ChatInputPart::tool_result(result))
}

/// Build a validated inline media input part.
fn inline_media_part(kind: MediaKind, mime_type: &str, data: Vec<u8>) -> Result<ChatInputPart> {
    Ok(ChatInputPart::attachment(block_attachment(
        kind,
        Some(mime_type.to_string()),
        data,
    )?))
}

/// Build a validated URL-sourced media input part.
fn url_media_part(kind: MediaKind, url: String, filename: Option<String>) -> Result<ChatInputPart> {
    let mut media =
        ::querymt::chat::MediaPart::new(kind, None, ::querymt::chat::MediaSource::Url { url })
            .map_err(|e| anyhow!("invalid media attachment: {e}"))?;
    media.filename = filename;
    Ok(ChatInputPart::attachment(media))
}

/// Build a validated inline attachment.
fn block_attachment(
    kind: MediaKind,
    mime_type: Option<String>,
    data: Vec<u8>,
) -> Result<::querymt::chat::MediaPart> {
    let media_type = mime_type
        .map(|mime| mime.parse::<::querymt::chat::MediaType>())
        .transpose()
        .map_err(|e| anyhow!("invalid media type: {e}"))?;
    ::querymt::chat::MediaPart::new(
        kind,
        media_type,
        ::querymt::chat::MediaSource::Inline { data },
    )
    .map_err(|e| anyhow!("invalid media attachment: {e}"))
}

fn block_type_name(block: &Bound<'_, PyDict>) -> Result<String> {
    block
        .get_item("type")?
        .ok_or_else(|| anyhow!("content block type is required"))?
        .extract::<String>()
        .map_err(Into::into)
}

fn optional_string(block: &Bound<'_, PyDict>, key: &str) -> Result<Option<String>> {
    block
        .get_item(key)?
        .map(|v| v.extract::<String>())
        .transpose()
        .map_err(Into::into)
}

fn optional_bool(block: &Bound<'_, PyDict>, key: &str) -> Result<Option<bool>> {
    block
        .get_item(key)?
        .map(|v| v.extract::<bool>())
        .transpose()
        .map_err(Into::into)
}

fn decode_bytes(block: &Bound<'_, PyDict>, key: &str) -> Result<Vec<u8>> {
    let block_type = block_type_name(block)?;
    let value = block
        .get_item(key)?
        .ok_or_else(|| anyhow!("{} block requires '{}'", block_type, key))?;

    if let Ok(data) = value.extract::<Vec<u8>>() {
        return Ok(data);
    }

    let encoded = value.extract::<String>()?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|err| anyhow!("invalid base64 for '{}': {}", key, err))
}

fn python_opt_to_json(value: Option<&Bound<'_, PyAny>>) -> Result<Option<Value>> {
    value.map(python_to_json).transpose()
}

fn python_to_json(value: &Bound<'_, PyAny>) -> Result<Value> {
    if value.is_none() {
        return Ok(Value::Null);
    }
    if let Ok(v) = value.extract::<bool>() {
        return Ok(Value::Bool(v));
    }
    if let Ok(v) = value.extract::<i64>() {
        return Ok(Value::Number(v.into()));
    }
    if let Ok(v) = value.extract::<f64>() {
        return Ok(Value::Number(
            Number::from_f64(v).ok_or_else(|| anyhow!("invalid float value"))?,
        ));
    }
    if let Ok(v) = value.extract::<String>() {
        return Ok(Value::String(v));
    }
    if let Ok(list) = value.cast::<PyList>() {
        let mut out = Vec::with_capacity(list.len());
        for item in list.iter() {
            out.push(python_to_json(&item)?);
        }
        return Ok(Value::Array(out));
    }
    if let Ok(dict) = value.cast::<PyDict>() {
        let mut out = Map::new();
        for (k, v) in dict.iter() {
            out.insert(k.extract::<String>()?, python_to_json(&v)?);
        }
        return Ok(Value::Object(out));
    }
    Err(anyhow!("value is not JSON-serializable"))
}

fn into_py_err(err: impl std::fmt::Display) -> PyErr {
    PyRuntimeError::new_err(err.to_string())
}

#[pyfunction]
#[pyo3(signature = (input))]
fn user_message<'py>(py: Python<'py>, input: Py<PyAny>) -> PyResult<Bound<'py, PyDict>> {
    message_dict(py, "user", "input", input.bind(py))
}

#[pyfunction]
#[pyo3(signature = (output))]
fn assistant_message<'py>(py: Python<'py>, output: Py<PyAny>) -> PyResult<Bound<'py, PyDict>> {
    message_dict(py, "assistant", "output", output.bind(py))
}

#[pyfunction]
#[pyo3(signature = (text))]
fn text_part<'py>(py: Python<'py>, text: String) -> PyResult<Bound<'py, PyDict>> {
    block_dict(py, [("type", "text"), ("text", &text)])
}

#[pyfunction]
#[pyo3(signature = (kind, mime_type, data, filename=None, detail=None))]
fn inline_attachment<'py>(
    py: Python<'py>,
    kind: String,
    mime_type: String,
    data: Py<PyAny>,
    filename: Option<String>,
    detail: Option<String>,
) -> PyResult<Bound<'py, PyDict>> {
    let source = PyDict::new(py);
    source.set_item("type", "inline")?;
    source.set_item("data", data.bind(py).extract::<Vec<u8>>()?)?;
    attachment_part(py, kind, Some(mime_type), source.as_any(), filename, detail)
}

#[pyfunction]
#[pyo3(signature = (kind, url, media_type=None, filename=None, detail=None))]
fn url_attachment<'py>(
    py: Python<'py>,
    kind: String,
    url: String,
    media_type: Option<String>,
    filename: Option<String>,
    detail: Option<String>,
) -> PyResult<Bound<'py, PyDict>> {
    let source = PyDict::new(py);
    source.set_item("type", "url")?;
    source.set_item("url", url)?;
    attachment_part(py, kind, media_type, source.as_any(), filename, detail)
}

#[pyfunction]
#[pyo3(signature = (call_id, parts, name=None, is_error=false))]
fn tool_result<'py>(
    py: Python<'py>,
    call_id: String,
    parts: Py<PyAny>,
    name: Option<String>,
    is_error: bool,
) -> PyResult<Bound<'py, PyDict>> {
    let part = PyDict::new(py);
    part.set_item("type", "tool_result")?;
    part.set_item("call_id", call_id)?;
    if let Some(name) = name {
        part.set_item("name", name)?;
    }
    part.set_item("is_error", is_error)?;
    part.set_item("parts", parts.bind(py))?;
    Ok(part)
}

#[pyfunction]
#[pyo3(signature = (name, description, parameters, tool_type="function".to_string()))]
fn function_tool<'py>(
    py: Python<'py>,
    name: String,
    description: String,
    parameters: Py<PyAny>,
    tool_type: String,
) -> PyResult<Bound<'py, PyDict>> {
    let function = PyDict::new(py);
    function.set_item("name", name)?;
    function.set_item("description", description)?;
    function.set_item("parameters", parameters.bind(py))?;

    let tool = PyDict::new(py);
    tool.set_item("type", tool_type)?;
    tool.set_item("function", function)?;
    Ok(tool)
}

fn message_dict<'py>(
    py: Python<'py>,
    role: &str,
    payload_key: &str,
    payload: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let msg = PyDict::new(py);
    msg.set_item("role", role)?;
    msg.set_item(payload_key, payload)?;
    Ok(msg)
}

fn block_dict<'py, const N: usize>(
    py: Python<'py>,
    entries: [(&str, &str); N],
) -> PyResult<Bound<'py, PyDict>> {
    let block = PyDict::new(py);
    for (key, value) in entries {
        block.set_item(key, value)?;
    }
    Ok(block)
}

fn attachment_part<'py>(
    py: Python<'py>,
    kind: String,
    media_type: Option<String>,
    source: &Bound<'py, PyAny>,
    filename: Option<String>,
    detail: Option<String>,
) -> PyResult<Bound<'py, PyDict>> {
    let part = PyDict::new(py);
    part.set_item("type", "attachment")?;
    part.set_item("kind", kind)?;
    if let Some(media_type) = media_type {
        part.set_item("media_type", media_type)?;
    }
    part.set_item("source", source)?;
    if let Some(filename) = filename {
        part.set_item("filename", filename)?;
    }
    if let Some(detail) = detail {
        part.set_item("detail", detail)?;
    }
    Ok(part)
}

#[pymodule]
fn querymt(_py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyRegistry>()?;
    module.add_class::<PyProvider>()?;
    module.add_class::<PyChatStream>()?;
    module.add_class::<PyMeshRuntime>()?;
    module.add_class::<PyProviderShare>()?;
    module.add_class::<PyChatResponse>()?;
    module.add_class::<PyUsage>()?;
    module.add_class::<PyToolCall>()?;
    module.add_class::<PyStreamChunk>()?;
    module.add_function(wrap_pyfunction!(user_message, module)?)?;
    module.add_function(wrap_pyfunction!(assistant_message, module)?)?;
    module.add_function(wrap_pyfunction!(text_part, module)?)?;
    module.add_function(wrap_pyfunction!(inline_attachment, module)?)?;
    module.add_function(wrap_pyfunction!(url_attachment, module)?)?;
    module.add_function(wrap_pyfunction!(tool_result, module)?)?;
    module.add_function(wrap_pyfunction!(function_tool, module)?)?;
    module.add(
        "__all__",
        vec![
            "Registry",
            "Provider",
            "ChatStream",
            "MeshRuntime",
            "ProviderShare",
            "ChatResponse",
            "Usage",
            "ToolCall",
            "StreamChunk",
            "user_message",
            "assistant_message",
            "text_part",
            "inline_attachment",
            "url_attachment",
            "tool_result",
            "function_tool",
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::Python;
    use pyo3::types::PyDict;
    use std::sync::Once;

    fn with_python(f: impl for<'py> FnOnce(Python<'py>)) {
        static INIT: Once = Once::new();
        INIT.call_once(Python::initialize);
        Python::attach(f);
    }

    /// Whether the calling test runs here, in a process of its own.
    ///
    /// A process holds one mesh runtime (the libp2p swarm is global) and one
    /// `log` logger, but `cargo test` runs every test of the crate in one
    /// process. A test that starts a runtime therefore begins with
    /// `if !own_process("tests::name") { return; }`: the first call re-runs
    /// that test alone in a child process and checks its outcome, the call in
    /// the child returns `true`.
    fn own_process(test: &str) -> bool {
        const ISOLATED: &str = "QMT_PY_TEST_ISOLATED";
        if std::env::var(ISOLATED).is_ok_and(|isolated| isolated == test) {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1"])
            .env(ISOLATED, test)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        // `--exact` with a misspelled name runs nothing and still succeeds.
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{test} in its own process: {}\n{stdout}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    #[test]
    fn invalid_lan_access_value() {
        with_python(|py| {
            let globals = PyDict::new(py);
            let module = PyModule::new(py, "querymt").unwrap();
            querymt(py, &module).unwrap();
            globals.set_item("querymt", module).unwrap();
            // The value is checked before a runtime starts: the call raises
            // synchronously, with no event loop running and nothing listening.
            py.run(
                c"
try:
    querymt.MeshRuntime.lan(lan_access='custom')
except ValueError as error:
    assert 'lan_access' in str(error), str(error)
else:
    raise AssertionError('an invalid lan_access must raise ValueError')
",
                Some(&globals),
                None,
            )
            .unwrap();
        });
        assert!(parse_lan_access(Some("custom")).is_err());
        assert!(parse_lan_access(Some("")).is_err());
        assert_eq!(parse_lan_access(None).unwrap(), PeerGrant::None);
        assert_eq!(parse_lan_access(Some("none")).unwrap(), PeerGrant::None);
        assert_eq!(parse_lan_access(Some("full")).unwrap(), PeerGrant::Full);
    }

    /// A provider that answers every chat with fixed usage and counts the calls.
    mod mesh_fixture {
        use super::super::*;
        use ::querymt::chat::{ChatCapabilities, ChatOutput, ChatProvider};
        use ::querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
        use ::querymt::embedding::EmbeddingProvider;
        use ::querymt::error::LLMError;
        use async_trait::async_trait;
        use querymt_remote::ProviderBuildRequest;
        use querymt_remote::peer_access::{
            GrantStore, ModelSelection, PeerGrantKey, ProviderGrant,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// Counts its calls in memory and, when `log` is set, as lines of a file
        /// (the host runs in another process).
        #[derive(Clone, Default)]
        pub struct Stub {
            pub calls: Arc<AtomicUsize>,
            pub log: Option<std::path::PathBuf>,
        }

        struct StubProvider(Arc<AtomicUsize>, Option<std::path::PathBuf>);

        #[async_trait]
        impl ChatProvider for StubProvider {
            fn capabilities(&self) -> ChatCapabilities {
                ChatCapabilities::NONE
            }

            async fn chat(&self, _: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                if let Some(log) = &self.1 {
                    use std::io::Write;
                    let mut file = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(log)
                        .unwrap();
                    writeln!(file, "chat").unwrap();
                }
                Ok(ChatOutput {
                    usage: Some(Usage {
                        input_tokens: 8,
                        output_tokens: 4,
                        ..Usage::default()
                    }),
                    ..ChatOutput::default()
                })
            }
        }

        #[async_trait]
        impl CompletionProvider for StubProvider {
            async fn complete(
                &self,
                _: &CompletionRequest,
            ) -> Result<CompletionResponse, LLMError> {
                unreachable!("chat only")
            }
        }

        #[async_trait]
        impl EmbeddingProvider for StubProvider {
            async fn embed(&self, _: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
                unreachable!("chat only")
            }
        }

        impl LLMProvider for StubProvider {}

        #[async_trait]
        impl RemoteProviderBackend for Stub {
            type Error = RemoteProviderHostError;

            async fn build_provider(
                &self,
                _: ProviderBuildRequest,
            ) -> Result<Arc<dyn LLMProvider>, Self::Error> {
                Ok(Arc::new(StubProvider(self.calls.clone(), self.log.clone())))
            }
        }

        pub const PROVIDER: &str = "stub";
        pub const MODELS: [&str; 2] = ["allowed", "other"];

        /// The config of a loopback node: no discovery beyond the given peers.
        pub fn loopback_config(
            dir: &std::path::Path,
            name: &str,
            port: u16,
            lan: PeerGrant,
            peers: Vec<String>,
        ) -> MeshRuntimeConfig {
            let mut config = lan_runtime_config(
                Some(name.into()),
                Some(format!("/ip4/127.0.0.1/tcp/{port}")),
                Duration::from_secs(5),
                Duration::from_secs(5),
                lan,
            );
            config.lan.as_mut().unwrap().discovery = LanDiscovery::None;
            config.iroh_gso = false;
            config.identity_file = Some(dir.join(format!("{name}.identity")));
            config.peers = peers;
            config
        }

        /// The identity the runtime of `config` will have.
        pub fn peer_id_of(config: &MeshRuntimeConfig) -> NodeId {
            NodeId::from_peer_id(
                querymt_remote::load_or_generate_keypair(config.identity_file.as_deref())
                    .unwrap()
                    .public()
                    .to_peer_id(),
            )
        }

        pub fn free_port() -> u16 {
            std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        }

        /// Save a Custom grant for `client` to the policy file at `path`.
        pub async fn save_grant(
            path: &std::path::Path,
            host: &NodeId,
            client: &NodeId,
            models: &[&str],
        ) {
            let store = MeshAccessStore::new(MeshStateStore::shared(path).unwrap());
            let key = PeerGrantKey {
                host: host.clone(),
                peer: client.clone(),
            };
            store
                .replace_grant(
                    &key,
                    uuid::Uuid::nil(),
                    PeerGrant::Custom {
                        sessions: false,
                        filesystem: false,
                        shell: false,
                        providers: vec![ProviderGrant {
                            provider_id: PROVIDER.into(),
                            models: ModelSelection::Selected {
                                model_ids: models.iter().map(|m| m.to_string()).collect(),
                            },
                        }],
                    },
                )
                .await
                .unwrap();
        }

        /// Kills the host process when dropped.
        struct HostProcess(std::process::Child);

        impl Drop for HostProcess {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        /// Start a host in a child process (a node of its own: the mesh runtime
        /// is one per process), share the stub's models from it, then start a
        /// client here on loopback and request each of `models`. Returns each
        /// outcome and the number of chats the host's stub served.
        pub async fn request_models(
            host_lan: Option<&str>,
            policy_file: Option<(std::path::PathBuf, &[&str])>,
            models: &[&str],
        ) -> (Vec<Result<(), String>>, usize) {
            let dir = tempfile::tempdir().unwrap();
            let host_port = free_port();
            let host_config = loopback_config(
                dir.path(),
                "host",
                host_port,
                parse_lan_access(host_lan).unwrap(),
                vec![],
            );
            let host_peer = peer_id_of(&host_config);
            let client_config = loopback_config(
                dir.path(),
                "client",
                free_port(),
                PeerGrant::None,
                vec![format!("/ip4/127.0.0.1/tcp/{host_port}/p2p/{host_peer}")],
            );
            let client_peer = peer_id_of(&client_config);
            // The host's policy file already holds the client's grant at startup.
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "tests::mesh_fixture_host", "--nocapture"])
                .env(HOST_DIR, dir.path())
                .env(HOST_PORT, host_port.to_string())
                .stdout(std::process::Stdio::null());
            if let Some(lan) = host_lan {
                command.env(HOST_LAN, lan);
            }
            if let Some((path, granted)) = policy_file {
                save_grant(&path, &host_peer, &client_peer, granted).await;
                command.env(HOST_STORE, path);
            }
            let _host = HostProcess(command.spawn().unwrap());
            let ready = dir.path().join("ready");
            tokio::time::timeout(Duration::from_secs(60), async {
                while !ready.exists() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("the host process shared its provider");

            let client = start_lan_runtime(&client_config, None).await.unwrap();
            let outcomes = tokio::time::timeout(Duration::from_secs(30), async {
                let mesh = client.as_mesh_handle();
                let mut events = mesh.subscribe_peer_events();
                while !mesh.is_peer_alive(host_peer.as_peer_id()) {
                    events.recv().await.unwrap();
                }
                let mut outcomes = Vec::new();
                for model in models {
                    let provider =
                        MeshChatProvider::from_node_id(mesh, &host_peer, PROVIDER, model);
                    let messages = [ChatMessage::user().text("hello").build()];
                    outcomes.push(
                        provider
                            .chat(&ChatCall::new(&messages))
                            .await
                            .map(|_| ())
                            .map_err(|error| error.to_string()),
                    );
                }
                outcomes
            })
            .await
            .expect("the client reached the host");
            client.shutdown().await;
            let calls = std::fs::read_to_string(dir.path().join("calls"))
                .map(|log| log.lines().count())
                .unwrap_or(0);
            (outcomes, calls)
        }

        pub const HOST_DIR: &str = "QMT_PY_TEST_HOST_DIR";
        pub const HOST_PORT: &str = "QMT_PY_TEST_HOST_PORT";
        pub const HOST_LAN: &str = "QMT_PY_TEST_HOST_LAN";
        pub const HOST_STORE: &str = "QMT_PY_TEST_HOST_STORE";

        /// The host node of `request_models`: the body of the child process.
        pub async fn run_host(dir: std::path::PathBuf) {
            let port = std::env::var(HOST_PORT).unwrap().parse().unwrap();
            let lan_value = std::env::var(HOST_LAN).ok();
            let lan = parse_lan_access(lan_value.as_deref()).unwrap();
            let config = loopback_config(&dir, "host", port, lan.clone(), vec![]);
            let store = std::env::var(HOST_STORE).ok().map(std::path::PathBuf::from);
            let host = start_lan_runtime(&config, store).await.unwrap();
            let stub = Stub {
                log: Some(dir.join("calls")),
                ..Stub::default()
            };
            let (_share, _) = share_models(
                &host,
                &lan,
                stub,
                PROVIDER.into(),
                MODELS.iter().map(|m| m.to_string()).collect(),
                None,
            )
            .await;
            std::fs::write(dir.join("ready"), "").unwrap();
            // The parent kills this process; the limit only bounds an orphan.
            tokio::time::sleep(Duration::from_secs(120)).await;
        }
    }

    /// Not a test: the host process of `mesh_fixture::request_models`.
    #[tokio::test]
    async fn mesh_fixture_host() {
        if let Ok(dir) = std::env::var(mesh_fixture::HOST_DIR) {
            mesh_fixture::run_host(dir.into()).await;
        }
    }

    fn assert_access_error(outcome: &Result<(), String>) {
        let message = outcome.as_ref().expect_err("the request must be refused");
        assert!(
            message.to_lowercase().contains("access"),
            "not an access error: {message}"
        );
    }

    #[tokio::test]
    async fn python_share_with_default_arguments() {
        if !own_process("tests::python_share_with_default_arguments") {
            return;
        }
        let (outcomes, calls) = mesh_fixture::request_models(None, None, &["allowed"]).await;
        assert_access_error(&outcomes[0]);
        assert_eq!(calls, 0, "no upstream request was made");
    }

    #[tokio::test]
    async fn python_share_on_a_trusted_network() {
        if !own_process("tests::python_share_on_a_trusted_network") {
            return;
        }
        let (outcomes, calls) =
            mesh_fixture::request_models(Some("full"), None, &["allowed", "unlisted"]).await;
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
        assert_eq!(calls, 1);
        // The allowlist bounds even a Full peer.
        assert!(outcomes[1].is_err(), "{:?}", outcomes[1]);
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn python_share_with_a_policy_file() {
        if !own_process("tests::python_share_with_a_policy_file") {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("mesh_state.json");
        // The grant lists a model the host's allowlist does not: it narrows
        // `allowed_models` and never widens them.
        let (outcomes, calls) = mesh_fixture::request_models(
            None,
            Some((path, &["allowed", "unlisted"])),
            &["allowed", "other", "unlisted"],
        )
        .await;
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
        assert_access_error(&outcomes[1]);
        assert!(outcomes[2].is_err(), "{:?}", outcomes[2]);
        assert_eq!(calls, 1);
    }

    /// Collects the warnings logged by this process.
    struct WarningLog(std::sync::Mutex<Vec<String>>);

    impl log::Log for WarningLog {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Warn
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                self.0.lock().unwrap().push(record.args().to_string());
            }
        }

        fn flush(&self) {}
    }

    #[tokio::test]
    async fn share_without_any_access_warns() {
        if !own_process("tests::share_without_any_access_warns") {
            return;
        }
        use querymt_remote::peer_access::PeerGrantKey;

        static LOG: WarningLog = WarningLog(std::sync::Mutex::new(Vec::new()));
        log::set_logger(&LOG).unwrap();
        log::set_max_level(log::LevelFilter::Warn);

        let dir = tempfile::tempdir().unwrap();
        let config = mesh_fixture::loopback_config(dir.path(), "solo", 0, PeerGrant::None, vec![]);
        let runtime = start_lan_runtime(&config, None).await.unwrap();
        let share = |lan: PeerGrant| {
            let runtime = &runtime;
            async move {
                share_models(
                    runtime,
                    &lan,
                    mesh_fixture::Stub::default(),
                    mesh_fixture::PROVIDER.into(),
                    vec!["allowed".into()],
                    None,
                )
                .await
            }
        };

        // No saved grant and no LAN access: the share reaches nobody.
        let (_none, warning) = share(PeerGrant::None).await;
        assert!(warning.is_some_and(|warning| warning.contains("lan_access")));
        {
            let warnings = LOG.0.lock().unwrap();
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            assert!(warnings[0].contains("lan_access"), "{}", warnings[0]);
            assert!(warnings[0].contains("stub"), "{}", warnings[0]);
        }

        // LAN access gives peers the share.
        let (_full, warning) = share(PeerGrant::Full).await;
        assert_eq!(warning, None);
        assert_eq!(LOG.0.lock().unwrap().len(), 1);

        // A saved grant does too.
        let host = NodeId::from_peer_id(*runtime.peer_id());
        let peer = NodeId::from_peer_id(
            querymt_remote::load_or_generate_keypair(Some(&dir.path().join("other")))
                .unwrap()
                .public()
                .to_peer_id(),
        );
        runtime
            .as_mesh_handle()
            .quota_store()
            .replace_grant(
                &PeerGrantKey { host, peer },
                uuid::Uuid::nil(),
                PeerGrant::Full,
            )
            .await
            .unwrap();
        let (_granted, warning) = share(PeerGrant::None).await;
        assert_eq!(warning, None);
        assert_eq!(LOG.0.lock().unwrap().len(), 1);
        runtime.shutdown().await;
    }

    #[test]
    fn lan_rejects_invalid_peer_access_store() {
        with_python(|py| {
            let globals = PyDict::new(py);
            let module = PyModule::new(py, "querymt").unwrap();
            querymt(py, &module).unwrap();
            globals.set_item("querymt", module).unwrap();
            py.run(
                c"
import asyncio
from pathlib import Path
from tempfile import TemporaryDirectory

async def start():
    with TemporaryDirectory() as tmp:
        store = Path(tmp) / 'mesh_state.json'
        store.write_text('not json', encoding='utf-8')
        try:
            await querymt.MeshRuntime.lan(peer_access_store=store)
        except RuntimeError as error:
            assert 'failed to parse' in str(error), str(error)
        else:
            raise AssertionError('invalid peer access store must prevent startup')

asyncio.run(start())
",
                Some(&globals),
                None,
            )
            .unwrap();
        });
    }

    #[test]
    fn converts_string_content_message() {
        with_python(|py| {
            let msg = PyDict::new(py);
            msg.set_item("role", "user").unwrap();
            msg.set_item("content", "hello").unwrap();
            let out = py_message_to_rust(&msg).unwrap();
            assert_eq!(out.role, ChatRole::User);
            assert_eq!(out.text(), "hello");

            let saved = serde_json::to_value(&out).unwrap();
            assert!(saved.get("content").is_none());
            assert_eq!(saved["input"][0]["type"], "text");
            assert_eq!(saved["input"][0]["text"], "hello");
        });
    }

    #[test]
    fn converts_block_content_message() {
        with_python(|py| {
            let msg = PyDict::new(py);
            let block = PyDict::new(py);
            block.set_item("type", "text").unwrap();
            block.set_item("text", "hello").unwrap();
            let blocks = PyList::new(py, [block]).unwrap();
            msg.set_item("role", "assistant").unwrap();
            msg.set_item("content", blocks).unwrap();
            let out = py_message_to_rust(&msg).unwrap();
            assert_eq!(out.role, ChatRole::Assistant);
            assert_eq!(out.text(), "hello");
        });
    }

    #[test]
    fn converts_tool_result_with_nested_blocks() {
        with_python(|py| {
            let msg = PyDict::new(py);
            let block = PyDict::new(py);
            let nested = PyDict::new(py);
            nested.set_item("type", "text").unwrap();
            nested.set_item("text", "tool output").unwrap();
            block.set_item("type", "tool_result").unwrap();
            block.set_item("id", "call-1").unwrap();
            block.set_item("name", "lookup").unwrap();
            block.set_item("is_error", true).unwrap();
            block
                .set_item("content", PyList::new(py, [nested]).unwrap())
                .unwrap();
            msg.set_item("role", "tool").unwrap();
            msg.set_item("content", PyList::new(py, [block]).unwrap())
                .unwrap();
            let out = py_message_to_rust(&msg).unwrap();
            assert_eq!(out.role, ChatRole::Assistant);
            assert!(out.has_tool_result());

            let saved = serde_json::to_value(&out).unwrap();
            assert!(saved.get("content").is_none());
            assert_eq!(saved["input"][0]["type"], "tool_result");
            assert_eq!(saved["input"][0]["parts"][0]["type"], "text");
        });
    }

    #[test]
    fn converts_binary_content_from_base64() {
        with_python(|py| {
            let image = PyDict::new(py);
            image.set_item("type", "image").unwrap();
            image.set_item("mime_type", "image/png").unwrap();
            image.set_item("data", "aGVsbG8=").unwrap();
            let content = py_block_to_rust(&image).unwrap();
            match content {
                ChatInputPart::Attachment(media) => {
                    let ::querymt::chat::MediaSource::Inline { data } = media.source() else {
                        panic!("expected inline media");
                    };
                    assert_eq!(media.media_type().map(|m| m.as_ref()), Some("image/png"));
                    assert_eq!(data, b"hello");
                }
                _ => panic!("expected an inline image input part"),
            }
        });
    }

    #[test]
    fn converts_stream_chunk_to_python() {
        let chunk = stream_chunk_to_python(StreamChunk::ToolUseStart {
            index: 2,
            id: "call-1".to_string(),
            name: "lookup".to_string(),
        });
        assert_eq!(chunk.kind, "tool_use_start");
        assert_eq!(chunk.data["index"], 2);
        assert_eq!(chunk.data["id"], "call-1");
        assert_eq!(chunk.data["name"], "lookup");
    }

    #[test]
    fn python_usage_projection_keeps_missing_tier_counts_distinct_from_zero() {
        let base = Usage {
            cache_write: 300,
            ..Usage::default()
        };
        let absent = usage_to_python(base.clone());
        assert_eq!(
            (absent.cache_write_5m_tokens, absent.cache_write_1h_tokens),
            (None, None)
        );

        let tiered = Usage {
            cache_write_tiers: Some(::querymt::CacheWriteTiers {
                five_minute: Some(300),
                one_hour: Some(0),
            }),
            ..base
        };
        let py_usage = usage_to_python(tiered.clone());
        assert_eq!(py_usage.cache_write, 300);
        assert_eq!(py_usage.cache_write_5m_tokens, Some(300));
        assert_eq!(py_usage.cache_write_1h_tokens, Some(0));

        let chunk = stream_chunk_to_python(StreamChunk::Usage(tiered));
        assert_eq!(chunk.kind, "usage");
        assert_eq!(chunk.data["cache_write_5m_tokens"], 300);
        assert_eq!(chunk.data["cache_write_1h_tokens"], 0);
        let chunk = stream_chunk_to_python(StreamChunk::Usage(Usage::default()));
        assert!(chunk.data["cache_write_5m_tokens"].is_null());
    }

    #[test]
    fn converts_python_tools_to_rust() {
        with_python(|py| {
            let params = PyDict::new(py);
            params.set_item("type", "object").unwrap();
            params.set_item("properties", PyDict::new(py)).unwrap();
            params.set_item("required", PyList::empty(py)).unwrap();

            let tool = function_tool(
                py,
                "lookup_weather".to_string(),
                "Look up weather".to_string(),
                params.into_any().unbind(),
                "function".to_string(),
            )
            .unwrap();
            let tools = PyList::empty(py);
            tools.append(tool).unwrap();

            let parsed = python_tools_to_rust(Some(&tools.into_any()))
                .unwrap()
                .unwrap();
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].function.name, "lookup_weather");
        });
    }
}
