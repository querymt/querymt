//! Wire types of the native plugin ABI (version 3).
//!
//! A native plugin exports two C functions, `querymt_native_plugin_abi` and
//! `querymt_native_plugin`. The second returns a static [`QmtNativePlugin`]
//! table of `extern "C"` function pointers. Only integers, raw pointers and
//! function pointers cross the boundary; requests and results travel as
//! MessagePack bytes (named fields) that are borrowed for the duration of one
//! call or callback. No allocator, `std` type layout or async runtime is shared
//! between host and plugin, so the compiler that built either side does not
//! matter.
//!
//! The module is compiled for the host loader (`native` feature) and for the
//! plugin shim (`native-plugin` feature). The bump rule for
//! [`NATIVE_PLUGIN_ABI`](crate::plugin::NATIVE_PLUGIN_ABI) is: change it
//! whenever the table, an operation, status or emit code, or the meaning of a
//! payload changes so that an existing peer can no longer decode it. The test
//! `native_wire_encoding_snapshot` forces that decision.
#![deny(clippy::undocumented_unsafe_blocks, unsafe_op_in_unsafe_fn)]

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::chat::{
    ChatCapabilities, ChatMessage, ChatOutputProvenance, GenerationOptions, StreamChunk, Tool,
};
use crate::error::{LLMError, LLMErrorPayload};

/// Raw bytes borrowed from the caller for the duration of one call or callback.
///
/// The receiver never frees them and must copy whatever it keeps.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct QmtBytes {
    /// First byte, or null when `len` is zero.
    pub ptr: *const u8,
    /// Number of bytes at `ptr`.
    pub len: usize,
}

impl QmtBytes {
    /// An empty buffer.
    pub const EMPTY: QmtBytes = QmtBytes {
        ptr: std::ptr::null(),
        len: 0,
    };

    /// Borrows `slice`. The result must not outlive it.
    #[must_use]
    pub fn from_slice(slice: &[u8]) -> Self {
        Self {
            ptr: slice.as_ptr(),
            len: slice.len(),
        }
    }

    /// Views the bytes as a slice. A null pointer yields an empty slice.
    ///
    /// # Safety
    ///
    /// When `ptr` is not null it must point at `len` initialized bytes that
    /// stay valid and unmodified for the lifetime `'a` the caller picks.
    #[must_use]
    pub unsafe fn as_slice<'a>(&self) -> &'a [u8] {
        if self.ptr.is_null() || self.len == 0 {
            return &[];
        }
        // SAFETY: the caller guarantees `ptr` points at `len` valid bytes for `'a`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// Where a call delivers its stream items and its single completion.
///
/// The plugin owns `ctx` until `done` returns. `done` is called exactly once on
/// every path; `emit` and `done` are never called concurrently for one sink and
/// may run on any plugin thread.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct QmtSink {
    /// Opaque host pointer handed back to both callbacks.
    pub ctx: *mut c_void,
    /// Delivers one stream item. Returns an [`EmitControl`] code.
    pub emit: unsafe extern "C" fn(ctx: *mut c_void, item: QmtBytes) -> u32,
    /// Completes the call with a [`CallStatus`] code and a payload.
    pub done: unsafe extern "C" fn(ctx: *mut c_void, status: u32, payload: QmtBytes),
}

// SAFETY: `ctx` points at host state that is `Send + Sync` (an
// `Arc<CallState<T>>` on the host side), and the callbacks are thread-safe.
unsafe impl Send for QmtSink {}
// SAFETY: see the `Send` impl; the sink is never mutated through a shared reference.
unsafe impl Sync for QmtSink {}

/// Host services handed to the plugin in `init`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct QmtHost {
    /// `size_of::<QmtHost>()` as the host knows it.
    pub size: u32,
    /// Highest log level the plugin should forward (`log::LevelFilter as u32`).
    pub max_log_level: u32,
    /// Forwards one log record (`log::Level as u32`, target, message).
    pub log: unsafe extern "C" fn(level: u32, target: QmtBytes, message: QmtBytes),
}

/// The function table a plugin exports through `querymt_native_plugin`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct QmtNativePlugin {
    /// `size_of::<QmtNativePlugin>()` as the plugin knows it.
    pub size: u32,
    /// One-time initialization. Returns 0 on success.
    pub init: unsafe extern "C" fn(host: *const QmtHost) -> u32,
    /// Starts one operation on `target` (0 is the factory). Decodes `request`
    /// before returning; completes through `sink`.
    pub call:
        unsafe extern "C" fn(target: u64, op: u32, call_id: u64, request: QmtBytes, sink: QmtSink),
    /// Cancels a running call. Unknown IDs are ignored.
    pub cancel: unsafe extern "C" fn(call_id: u64),
    /// Resumes a call paused by `emit` returning 2. Unknown IDs are ignored.
    pub resume: unsafe extern "C" fn(call_id: u64),
    /// Releases a provider handle without waiting for its destructor.
    ///
    /// `close(0)` releases the factory instead: it waits for the destructors of
    /// the providers closed earlier, then drops the factory and returns after its
    /// destructor ran. The next factory call creates a new factory. The host calls
    /// it when it drops its last factory proxy of the library.
    pub close: unsafe extern "C" fn(provider: u64),
    /// Sets the highest log level the plugin forwards.
    pub set_max_log_level: unsafe extern "C" fn(level: u32),
}

// Layout guards: a field added by accident fails the build. Sizes are counted
// in pointer units so they hold on 32-bit and 64-bit targets.
const PTR: usize = std::mem::size_of::<usize>();
const _: () = assert!(std::mem::size_of::<QmtBytes>() == 2 * PTR);
const _: () = assert!(std::mem::size_of::<QmtSink>() == 3 * PTR);
const _: () = assert!(std::mem::size_of::<QmtHost>() == 2 * std::mem::size_of::<u32>() + PTR);
const _: () = assert!(std::mem::size_of::<QmtNativePlugin>() == 7 * PTR);

/// A code received from the other side that is not in the ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown native plugin {kind} code {code}")]
pub struct UnknownCode {
    /// Which code space (`operation`, `status` or `emit`).
    pub kind: &'static str,
    /// The rejected value.
    pub code: u32,
}

/// Operation codes of [`QmtNativePlugin::call`].
///
/// Codes cross as `u32` and are converted with [`TryFrom`]: reading an
/// out-of-range value straight into a `#[repr(u32)]` enum would be undefined
/// behavior.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOp {
    /// Factory: name, config schema, custom-model support.
    Describe = 1,
    /// Factory: list models for a config.
    ListModels = 2,
    /// Factory: create a provider from a config.
    Open = 3,
    /// Provider: chat.
    Chat = 10,
    /// Provider: streamed chat.
    ChatStream = 11,
    /// Provider: completion.
    Complete = 12,
    /// Provider: embeddings.
    Embed = 13,
    /// Provider: transcription.
    Transcribe = 14,
    /// Provider: speech.
    Speech = 15,
    /// Provider: tool call.
    CallTool = 16,
}

impl TryFrom<u32> for NativeOp {
    type Error = UnknownCode;

    fn try_from(code: u32) -> Result<Self, UnknownCode> {
        Ok(match code {
            1 => Self::Describe,
            2 => Self::ListModels,
            3 => Self::Open,
            10 => Self::Chat,
            11 => Self::ChatStream,
            12 => Self::Complete,
            13 => Self::Embed,
            14 => Self::Transcribe,
            15 => Self::Speech,
            16 => Self::CallTool,
            code => {
                return Err(UnknownCode {
                    kind: "operation",
                    code,
                });
            }
        })
    }
}

/// Status codes of [`QmtSink::done`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallStatus {
    /// The payload is the operation's result.
    Ok = 0,
    /// The payload is an [`LLMErrorPayload`].
    Error = 1,
    /// The payload is the panic message as UTF-8.
    Panic = 2,
    /// The call was cancelled; the payload is empty.
    Cancelled = 3,
}

impl TryFrom<u32> for CallStatus {
    type Error = UnknownCode;

    fn try_from(code: u32) -> Result<Self, UnknownCode> {
        Ok(match code {
            0 => Self::Ok,
            1 => Self::Error,
            2 => Self::Panic,
            3 => Self::Cancelled,
            code => {
                return Err(UnknownCode {
                    kind: "status",
                    code,
                });
            }
        })
    }
}

/// Return codes of [`QmtSink::emit`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitControl {
    /// Keep producing.
    Continue = 0,
    /// Stop: the plugin cancels the call.
    Stop = 1,
    /// The item was accepted; deliver nothing more until `resume`.
    Pause = 2,
}

impl TryFrom<u32> for EmitControl {
    type Error = UnknownCode;

    fn try_from(code: u32) -> Result<Self, UnknownCode> {
        Ok(match code {
            0 => Self::Continue,
            1 => Self::Stop,
            2 => Self::Pause,
            code => return Err(UnknownCode { kind: "emit", code }),
        })
    }
}

/// Identifies one running call across every provider of a library.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CallId(pub u64);

/// A provider the plugin created. Target 0 is the factory, so a handle is never 0.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProviderHandle(NonZeroU64);

impl ProviderHandle {
    /// Wraps a raw handle; `None` for 0.
    #[must_use]
    pub fn new(raw: u64) -> Option<Self> {
        NonZeroU64::new(raw).map(Self)
    }

    /// The raw `target` value.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

/// Target value that addresses the factory.
pub const FACTORY_TARGET: u64 = 0;

/// Chat request as the host encodes it: borrows the history.
#[derive(Serialize)]
pub struct ChatRequestRef<'a> {
    /// The conversation.
    pub messages: &'a [ChatMessage],
    /// Tools offered for this call.
    pub tools: Option<&'a [Tool]>,
    /// Per-request options.
    pub options: &'a GenerationOptions,
}

/// Chat request as the plugin decodes it.
#[derive(Deserialize)]
pub struct ChatRequestOwned {
    /// The conversation.
    pub messages: Vec<ChatMessage>,
    /// Tools offered for this call.
    #[serde(default)]
    pub tools: Option<Vec<Tool>>,
    /// Per-request options.
    pub options: GenerationOptions,
}

/// Request of [`NativeOp::CallTool`].
#[derive(Debug, Serialize, Deserialize)]
pub struct CallToolRequest {
    /// Tool name.
    pub name: String,
    /// Tool arguments.
    pub args: serde_json::Value,
}

/// Result of [`NativeOp::Open`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenResult {
    /// The provider handle (never 0).
    pub provider: u64,
    /// Chat capabilities the provider stated when it was created.
    pub capabilities: ChatCapabilities,
    /// Tools the provider exposes.
    #[serde(default)]
    pub tools: Option<Vec<Tool>>,
    /// Tool name to server name.
    #[serde(default)]
    pub tool_servers: BTreeMap<String, String>,
    /// Output provenance the provider stated when it was created.
    #[serde(default)]
    pub output_provenance: Option<ChatOutputProvenance>,
}

/// Result of [`NativeOp::Describe`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Describe {
    /// Factory name.
    pub name: String,
    /// JSON config schema.
    pub config_schema: String,
    /// Whether user-managed custom models are supported.
    pub supports_custom_models: bool,
}

/// One item of a chat stream.
pub type StreamItem = Result<StreamChunk, LLMErrorPayload>;

/// Failure to encode or decode a native payload.
#[derive(Debug, thiserror::Error)]
pub enum NativeCodecError {
    /// A payload could not be encoded.
    #[error("native plugin payload encode failed (ABI {abi}): {source}", abi = crate::plugin::NATIVE_PLUGIN_ABI)]
    Encode {
        /// Underlying encoder error.
        #[source]
        source: rmp_serde::encode::Error,
    },
    /// A payload could not be decoded.
    #[error("native plugin payload decode failed (ABI {abi}): {source}", abi = crate::plugin::NATIVE_PLUGIN_ABI)]
    Decode {
        /// Underlying decoder error.
        #[source]
        source: rmp_serde::decode::Error,
    },
}

impl From<NativeCodecError> for LLMError {
    fn from(err: NativeCodecError) -> Self {
        LLMError::PluginError(err.to_string())
    }
}

/// Encodes `value` as MessagePack with named fields.
///
/// # Errors
///
/// Returns [`NativeCodecError::Encode`] when serialization fails.
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, NativeCodecError> {
    let mut buf = Vec::new();
    encode_into(&mut buf, value)?;
    Ok(buf)
}

/// Encodes `value` into `buf`, replacing its content and keeping its capacity.
///
/// # Errors
///
/// Returns [`NativeCodecError::Encode`] when serialization fails.
pub fn encode_into<T: Serialize + ?Sized>(
    buf: &mut Vec<u8>,
    value: &T,
) -> Result<(), NativeCodecError> {
    buf.clear();
    rmp_serde::encode::write_named(buf, value).map_err(|source| NativeCodecError::Encode { source })
}

/// Decodes a MessagePack payload. The decoder borrows from `bytes`.
///
/// # Errors
///
/// Returns [`NativeCodecError::Decode`] when the bytes are not a valid `T`.
pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, NativeCodecError> {
    rmp_serde::from_slice(bytes).map_err(|source| NativeCodecError::Decode { source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;
    use crate::Usage;
    use crate::chat::{ChatOutput, FinishReason, MediaSource, ToolResultPart};
    use crate::completion::CompletionRequest;
    use crate::stt::{SttRequest, SttResponse};
    use crate::tts::{TtsRequest, TtsResponse, VoiceConfig};
    use serde_json::json;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn sample_messages() -> Vec<ChatMessage> {
        vec![
            ChatMessage::user().text("hello").build(),
            ChatMessage::assistant()
                .text("calling")
                .tool_use("call-1", "lookup", json!({"q": "x"}))
                .build(),
            ChatMessage::user()
                .tool_result(
                    "call-1".into(),
                    Some("lookup".into()),
                    false,
                    vec![ToolResultPart::text("found")],
                )
                .build(),
        ]
    }

    fn sample_output() -> ChatOutput {
        ChatOutput::from_projections(
            Some("thinking".into()),
            Some("answer".into()),
            Some(vec![ToolCall {
                id: "call-2".into(),
                call_type: "function".into(),
                function: crate::FunctionCall {
                    name: "lookup".into(),
                    arguments: "{\"q\":\"y\"}".into(),
                },
            }]),
            Some(Usage {
                input_tokens: 3,
                output_tokens: 5,
                ..Usage::default()
            }),
            Some(FinishReason::ToolCalls),
        )
    }

    fn snapshot_fixtures() -> Vec<(&'static str, Vec<u8>)> {
        let messages = sample_messages();
        let tools: Vec<Tool> = Vec::new();
        let options = GenerationOptions::NONE;
        let request = ChatRequestRef {
            messages: &messages,
            tools: Some(&tools),
            options: &options,
        };
        let open = OpenResult {
            provider: 7,
            capabilities: ChatCapabilities::NONE,
            tools: None,
            tool_servers: BTreeMap::from([("lookup".to_string(), "srv".to_string())]),
            output_provenance: Some(ChatOutputProvenance {
                provider: "p".into(),
                protocol: "proto".into(),
                model: "m".into(),
                endpoint: "e".into(),
            }),
        };
        let describe = Describe {
            name: "fixture".into(),
            config_schema: "{}".into(),
            supports_custom_models: true,
        };
        let text_chunk: StreamItem = Ok(StreamChunk::Text("hi".into()));
        let error_item: StreamItem = Err(LLMError::RateLimited {
            message: "slow down".into(),
            retry_after_secs: Some(30),
        }
        .to_payload());
        vec![
            ("chat_request", encode(&request).expect("encode")),
            ("chat_output", encode(&sample_output()).expect("encode")),
            ("open_result", encode(&open).expect("encode")),
            ("describe", encode(&describe).expect("encode")),
            ("stream_text_chunk", encode(&text_chunk).expect("encode")),
            ("stream_error", encode(&error_item).expect("encode")),
            (
                "completion_request",
                encode(&CompletionRequest::new("p")).expect("encode"),
            ),
            (
                "stt_request",
                encode(&SttRequest::default().audio(vec![1, 2, 3])).expect("encode"),
            ),
            (
                "tts_response",
                encode(&TtsResponse {
                    audio: vec![4, 5],
                    mime_type: Some("audio/wav".into()),
                })
                .expect("encode"),
            ),
            (
                "inline_media",
                encode(&MediaSource::Inline { data: vec![9, 8] }).expect("encode"),
            ),
            (
                "call_tool_request",
                encode(&CallToolRequest {
                    name: "t".into(),
                    args: json!({"a": 1}),
                })
                .expect("encode"),
            ),
        ]
    }

    #[test]
    fn native_wire_encoding_snapshot() {
        let rendered: String = snapshot_fixtures()
            .into_iter()
            .map(|(name, bytes)| format!("{name}: {}\n", hex(&bytes)))
            .collect();
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/plugin/testdata/native_wire_v3.txt"
        );
        if std::env::var_os("QMT_UPDATE_WIRE_SNAPSHOT").is_some() {
            std::fs::write(path, &rendered).expect("write snapshot");
        }
        let expected = include_str!("testdata/native_wire_v3.txt");
        assert_eq!(
            rendered, expected,
            "the native wire encoding changed: update testdata/native_wire_v3.txt \
             (QMT_UPDATE_WIRE_SNAPSHOT=1) and bump NATIVE_PLUGIN_ABI if peers can no longer decode it"
        );
    }

    #[test]
    fn native_payload_decode_failure_names_abi() {
        let err = decode::<Describe>(&[0xc1, 0x00, 0x01]).expect_err("garbage must not decode");
        let message = LLMError::from(err).to_string();
        assert!(
            message.contains("payload decode failed (ABI 3)"),
            "{message}"
        );
    }

    #[test]
    fn error_payloads_round_trip_through_native_encoding() {
        let error = LLMError::RateLimited {
            message: "slow down".into(),
            retry_after_secs: Some(30),
        };
        let bytes = encode(&error.to_payload()).expect("encode");
        let restored = LLMError::from_payload(decode::<LLMErrorPayload>(&bytes).expect("decode"));
        assert!(matches!(
            restored,
            LLMError::RateLimited { retry_after_secs: Some(30), ref message } if message == "slow down"
        ));
        let item: StreamItem = Err(error.to_payload());
        let bytes = encode(&item).expect("encode");
        let restored: StreamItem = decode(&bytes).expect("decode");
        assert_eq!(restored.expect_err("error item"), error.to_payload());
    }

    #[test]
    fn unknown_codes_are_rejected_not_transmuted() {
        assert!(NativeOp::try_from(0).is_err());
        assert!(NativeOp::try_from(9999).is_err());
        assert_eq!(NativeOp::try_from(11), Ok(NativeOp::ChatStream));
        assert!(CallStatus::try_from(4).is_err());
        assert_eq!(CallStatus::try_from(3), Ok(CallStatus::Cancelled));
        assert!(EmitControl::try_from(3).is_err());
        assert_eq!(EmitControl::try_from(2), Ok(EmitControl::Pause));
    }

    #[test]
    fn null_bytes_with_zero_length_are_an_empty_slice() {
        let bytes = QmtBytes {
            ptr: std::ptr::null(),
            len: 0,
        };
        // SAFETY: a null pointer is documented to yield an empty slice.
        assert!(unsafe { bytes.as_slice() }.is_empty());
        let data = [1u8, 2, 3];
        let borrowed = QmtBytes::from_slice(&data);
        // SAFETY: `borrowed` points into `data`, which outlives the slice.
        assert_eq!(unsafe { borrowed.as_slice() }, &data);
    }

    #[test]
    fn inline_media_bytes_keep_json_shape() {
        let media = serde_json::to_value(MediaSource::Inline { data: vec![1, 2] }).unwrap();
        assert_eq!(media, json!({"type": "inline", "data": [1, 2]}));
        let stt = serde_json::to_value(SttRequest::default().audio(vec![3])).unwrap();
        assert_eq!(stt["audio"], json!([3]));
        let tts = serde_json::to_value(TtsResponse {
            audio: vec![4],
            mime_type: None,
        })
        .unwrap();
        assert_eq!(tts["audio"], json!([4]));
        let voice = serde_json::to_value(VoiceConfig::clone_voice(vec![5, 6], "t")).unwrap();
        assert_eq!(voice["reference_audio"], json!([5, 6]));
    }

    /// Whether `needle` appears in `haystack` preceded by a MessagePack `bin 8`
    /// header (`0xc4 len`).
    fn has_bin8(haystack: &[u8], needle: &[u8]) -> bool {
        let mut pattern = vec![0xc4, needle.len() as u8];
        pattern.extend_from_slice(needle);
        haystack.windows(pattern.len()).any(|w| w == pattern)
    }

    #[test]
    fn binary_fields_encode_as_msgpack_bin() {
        let data = [0xAA, 0xBB, 0xCC, 0xDD];
        let media = encode(&MediaSource::Inline {
            data: data.to_vec(),
        })
        .unwrap();
        assert!(has_bin8(&media, &data), "inline media: {}", hex(&media));
        let stt = encode(&SttRequest::default().audio(data.to_vec())).unwrap();
        assert!(has_bin8(&stt, &data), "stt audio: {}", hex(&stt));
        let tts = encode(&TtsResponse {
            audio: data.to_vec(),
            mime_type: None,
        })
        .unwrap();
        assert!(has_bin8(&tts, &data), "tts audio: {}", hex(&tts));
        let voice = encode(&VoiceConfig::clone_voice(data.to_vec(), "t")).unwrap();
        assert!(has_bin8(&voice, &data), "voice: {}", hex(&voice));
    }

    #[test]
    fn tagged_enum_bytes_round_trip_through_msgpack() {
        let media = MediaSource::Inline {
            data: vec![0, 1, 2, 255],
        };
        let back: MediaSource = decode(&encode(&media).unwrap()).unwrap();
        assert_eq!(back, media);
        let from_json: MediaSource =
            serde_json::from_value(json!({"type": "inline", "data": [0, 1, 2, 255]})).unwrap();
        assert_eq!(from_json, media);

        let voice = VoiceConfig::clone_voice(vec![7, 8, 9], "text");
        let back: VoiceConfig = decode(&encode(&voice).unwrap()).unwrap();
        assert_eq!(back, voice);
        let from_json: VoiceConfig = serde_json::from_value(
            json!({"type": "clone", "reference_audio": [7, 8, 9], "reference_text": "text"}),
        )
        .unwrap();
        assert_eq!(from_json, voice);
        // The number-array form also decodes from MessagePack.
        let array_form =
            rmp_serde::to_vec_named(&json!({"type": "inline", "data": [0, 1, 2, 255]})).unwrap();
        let decoded: MediaSource = decode(&array_form).unwrap();
        assert_eq!(decoded, media);
    }

    #[test]
    fn encode_into_reuses_the_buffer() {
        let mut buf = Vec::with_capacity(64);
        encode_into(&mut buf, &SttResponse::default()).unwrap();
        let first = buf.clone();
        encode_into(&mut buf, &SttResponse::default()).unwrap();
        assert_eq!(buf, first);
        let _ = TtsRequest::default();
    }

    /// A native plugin built before reasoning effort `none` decodes a chat
    /// request whose options the host gated with the plugin's capabilities
    /// (it keeps its configured effort), and fails on an ungated one.
    #[test]
    fn old_plugin_decodes_a_request_gated_for_it() {
        use crate::chat::ReasoningEffort;

        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        #[allow(dead_code)]
        enum OldEffort {
            Low,
            Medium,
            High,
            Max,
        }
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct OldOptions {
            #[serde(default)]
            max_tokens: Option<u32>,
            #[serde(default)]
            reasoning_effort: Option<OldEffort>,
        }
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct OldChatRequest {
            messages: Vec<ChatMessage>,
            #[serde(default)]
            tools: Option<Vec<Tool>>,
            options: OldOptions,
        }

        let messages = sample_messages();
        let requested = GenerationOptions::NONE
            .with_max_tokens(32)
            .with_reasoning_effort(ReasoningEffort::None);
        let encode_with = |options: &GenerationOptions| {
            encode(&ChatRequestRef {
                messages: &messages,
                tools: None,
                options,
            })
            .unwrap()
        };

        // What the plugin stated at `Open`: an old shim sets no `none` flag.
        let old_caps = ChatCapabilities::NONE;
        let gated = old_caps.options_for_peer(requested);
        let old: OldChatRequest = decode(&encode_with(&gated)).expect("old plugin decodes");
        assert!(old.options.reasoning_effort.is_none());
        assert_eq!(old.options.max_tokens, Some(32));
        assert!(decode::<OldChatRequest>(&encode_with(&requested)).is_err());

        // A plugin built with the level gets it.
        let new_caps = ChatCapabilities::NONE.with_reasoning_effort_none();
        let request: ChatRequestOwned =
            decode(&encode_with(&new_caps.options_for_peer(requested))).unwrap();
        assert_eq!(
            request.options.reasoning_effort,
            Some(ReasoningEffort::None)
        );
    }

    /// An `OpenResult` of a plugin built before the new capability fields
    /// decodes without them; the host then gates `none` for it.
    #[test]
    fn open_result_of_an_old_plugin_has_no_none_flag() {
        #[derive(Serialize)]
        struct OldOpenResult {
            provider: u64,
            capabilities: OldCaps,
        }
        #[derive(Serialize)]
        struct OldCaps {
            streaming: bool,
        }
        let bytes = encode(&OldOpenResult {
            provider: 3,
            capabilities: OldCaps { streaming: true },
        })
        .unwrap();
        let open: OpenResult = decode(&bytes).unwrap();
        assert!(open.capabilities.streaming);
        assert!(!open.capabilities.reasoning_effort_none);
        assert_eq!(open.capabilities.reasoning_effort_levels, None);
    }
}
