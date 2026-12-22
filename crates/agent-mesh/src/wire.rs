//! The mesh session wire (design D8, G2, G3).
//!
//! Every message a peer can send to a session has a type here, with the id
//! `querymt::session::<Name>`. The kernel's messages (`agent/messages.rs`)
//! carry no serde and no authority from the wire: a peer's request is decoded
//! into one of these types, and the gateway builds the kernel message from it,
//! attaching the authenticated peer's authority. A node that receives the id of
//! the form used before this change (`querymt::<Name>`) answers "unknown
//! message", which the attaching agent reports as an incompatible build.
//!
//! Each message names its session (`session_id`): the owner refuses a request
//! for another session than the one the addressed gateway serves, and a request
//! that carries no session id does not decode and reaches no handler.
//!
//! Access of each route is set where the route is registered
//! (`session_gateway::register_session_routes`).

use crate::session_gateway::SessionGateway;
use querymt::LLMParams;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::protocol::PromptRequest;
use querymt_agent_kernel::agent::core::AgentMode;
use querymt_agent_kernel::agent::messages;
use querymt_agent_kernel::agent::session_control::SessionModelSelection;
use serde::{Deserialize, Serialize};

/// A message of the session wire.
pub trait WireMessage {
    /// The kernel message the owner handles for it. Its reply is the reply of
    /// the wire message.
    type Local: Send + 'static;

    /// The session the request is for.
    fn session_id(&self) -> &str;
}

/// A kernel message that a peer can send, and the wire message it is sent as.
pub trait ToWire: Send + 'static {
    type Wire: WireMessage;

    /// The wire message that asks for this message on the session `session_id`.
    fn to_wire(&self, session_id: &str) -> Self::Wire;
}

/// A wire message whose kernel message needs nothing from the connection.
pub trait PlainWire: WireMessage {
    fn into_local(self) -> Self::Local;
}

macro_rules! wire_id {
    ($name:ident) => {
        impl kameo::remote::RemoteMessage<$name> for SessionGateway {
            const REMOTE_ID: &'static str = concat!("querymt::session::", stringify!($name));
        }

        impl WireMessage for $name {
            type Local = messages::$name;

            fn session_id(&self) -> &str {
                &self.session_id
            }
        }
    };
}

/// A message that reaches the kernel message of the same name unchanged.
macro_rules! plain {
    ($(#[$meta:meta])* $name:ident { $($(#[$fmeta:meta])* $field:ident : $ty:ty),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            pub session_id: String,
            $($(#[$fmeta])* pub $field: $ty,)*
        }

        wire_id!($name);

        impl PlainWire for $name {
            fn into_local(self) -> messages::$name {
                messages::$name { $($field: self.$field,)* }
            }
        }

        impl ToWire for messages::$name {
            type Wire = $name;

            #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
            #[allow(clippy::redundant_clone, reason = "needed in some feature sets")]
            fn to_wire(&self, session_id: &str) -> $name {
                $name {
                    session_id: session_id.to_owned(),
                    $($field: self.$field.clone(),)*
                }
            }
        }
    };
}

// ── Reads ───────────────────────────────────────────────────────────────

plain!(GetHistory {});
plain!(GetUserPrompts {
    #[serde(default)]
    message_ids: Option<Vec<String>>,
});
plain!(GetToolImage { call_id: String });
plain!(GetEventStreamChunk {
    #[serde(default)]
    after_source_seq: Option<i64>,
    #[serde(default)]
    before_source_seq: Option<i64>,
    #[serde(default)]
    tail: bool,
    max_events: usize,
    max_bytes: usize,
});
plain!(SessionDeliveryBarrier {});
plain!(GetSessionControl {});
plain!(GetMode {});
plain!(GetSessionLimits {});
plain!(GetLlmConfig {});
plain!(GetReasoningEffort {});

// ── Controls ────────────────────────────────────────────────────────────

plain!(SetMode { mode: AgentMode });
/// Sets the session's reasoning effort. Effort `none` travels as
/// `effort_none` with no `effort` ([`ReasoningEffort::split_legacy`]): an owner
/// built before the level existed decodes it as "auto" instead of rejecting it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetReasoningEffort {
    pub session_id: String,
    pub effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub effort_none: bool,
}

wire_id!(SetReasoningEffort);

impl PlainWire for SetReasoningEffort {
    fn into_local(self) -> messages::SetReasoningEffort {
        messages::SetReasoningEffort {
            effort: ReasoningEffort::join_legacy(self.effort, self.effort_none),
        }
    }
}

impl ToWire for messages::SetReasoningEffort {
    type Wire = SetReasoningEffort;

    fn to_wire(&self, session_id: &str) -> SetReasoningEffort {
        let (effort, effort_none) = ReasoningEffort::split_legacy(self.effort);
        SetReasoningEffort {
            session_id: session_id.to_owned(),
            effort,
            effort_none,
        }
    }
}
plain!(SetLlmConfig {
    config: LLMParams,
    #[serde(default)]
    provider_node_id: Option<String>,
});
plain!(SetPlanningContext { summary: String });
plain!(Undo { message_id: String });
plain!(Redo {});
plain!(SetSessionModel {
    selection: SessionModelSelection,
});

// ── Workspace files ─────────────────────────────────────────────────────

plain!(GetFileIndex {});
plain!(ReadRemoteFile {
    path: String,
    offset: usize,
    limit: usize,
});

// ── Interactions ────────────────────────────────────────────────────────

plain!(ListPendingInteractions {
    #[serde(default)]
    assign_authority: Option<String>,
});
plain!(ClaimInteractionDelivery {
    interaction_id: Option<String>,
    connection_id: String,
    authority: Option<String>,
});
plain!(ResolveInteraction {
    interaction_id: String,
    connection_id: String,
    delivery_generation: Option<u64>,
    response: querymt_agent_kernel::elicitation::ElicitationResponse,
});

// ── Turns ───────────────────────────────────────────────────────────────

/// Run a prompt. `pass` is a model pass the submitting node signed for a
/// session bound to a third node's model; the owner honors it only for a
/// remote caller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prompt {
    pub session_id: String,
    pub req: PromptRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<querymt_remote::ModelPass>,
}

wire_id!(Prompt);

impl ToWire for messages::Prompt {
    type Wire = Prompt;

    fn to_wire(&self, session_id: &str) -> Prompt {
        Prompt {
            session_id: session_id.to_owned(),
            req: self.req.clone(),
            pass: None,
        }
    }
}

/// Submit steered or queued input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitInput {
    pub session_id: String,
    pub input: querymt_agent_kernel::agent::turn_control::SubmitInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<querymt_remote::ModelPass>,
}

impl kameo::remote::RemoteMessage<SubmitInput> for SessionGateway {
    const REMOTE_ID: &'static str = "querymt::session::SubmitInput";
}

impl WireMessage for SubmitInput {
    type Local = messages::SubmitSessionInput;

    fn session_id(&self) -> &str {
        &self.session_id
    }
}

impl ToWire for messages::SubmitSessionInput {
    type Wire = SubmitInput;

    fn to_wire(&self, session_id: &str) -> SubmitInput {
        SubmitInput {
            session_id: session_id.to_owned(),
            input: self.input.clone(),
            pass: None,
        }
    }
}

/// Remove an input that has not started from the session queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscardQueuedInput {
    pub session_id: String,
    pub input_id: String,
}

wire_id!(DiscardQueuedInput);

impl ToWire for messages::DiscardQueuedInput {
    type Wire = DiscardQueuedInput;

    fn to_wire(&self, session_id: &str) -> DiscardQueuedInput {
        DiscardQueuedInput {
            session_id: session_id.to_owned(),
            input_id: self.input_id.clone(),
        }
    }
}

/// Cancel the running prompt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cancel {
    pub session_id: String,
}

wire_id!(Cancel);

impl ToWire for messages::Cancel {
    type Wire = Cancel;

    fn to_wire(&self, session_id: &str) -> Cancel {
        Cancel {
            session_id: session_id.to_owned(),
        }
    }
}

/// Query the runtime status of the session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetRuntimeStatus {
    pub session_id: String,
}

wire_id!(GetRuntimeStatus);

impl ToWire for messages::GetRuntimeStatus {
    type Wire = GetRuntimeStatus;

    fn to_wire(&self, session_id: &str) -> GetRuntimeStatus {
        GetRuntimeStatus {
            session_id: session_id.to_owned(),
        }
    }
}

// ── Event subscription (handled by the gateway) ─────────────────────────

/// Subscribe the sender's event relay to the session's live events. The
/// relay reference and its name are required, and the owner installs live
/// delivery to that relay: it does not look the relay up by name, and it
/// refuses a reference that does not belong to the requesting peer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscribe {
    pub session_id: String,
    /// The relay's actor id: with its name, the subscription's identity.
    pub relay_actor_id: u64,
    pub relay_ref: kameo::actor::RemoteActorRef<crate::event_relay::EventRelayActor>,
    /// The peer-scoped name of the relay.
    pub relay_dht_name: String,
}

impl kameo::remote::RemoteMessage<Subscribe> for SessionGateway {
    const REMOTE_ID: &'static str = "querymt::session::Subscribe";
}

/// End the delivery to the relay `(relay_actor_id, relay_dht_name)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Unsubscribe {
    pub session_id: String,
    pub relay_actor_id: u64,
    pub relay_dht_name: String,
}

impl kameo::remote::RemoteMessage<Unsubscribe> for SessionGateway {
    const REMOTE_ID: &'static str = "querymt::session::Unsubscribe";
}

/// Ask whether delivery to the relay `(relay_actor_id, relay_dht_name)` is
/// live.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyAttachment {
    pub session_id: String,
    pub relay_actor_id: u64,
    pub relay_dht_name: String,
}

impl kameo::remote::RemoteMessage<VerifyAttachment> for SessionGateway {
    const REMOTE_ID: &'static str = "querymt::session::VerifyAttachment";
}

/// The subscription messages are handled by the gateway and have no kernel
/// message.
macro_rules! gateway_handled {
    ($($name:ident),+) => {$(
        impl WireMessage for $name {
            type Local = ();

            fn session_id(&self) -> &str {
                &self.session_id
            }
        }
    )+};
}

gateway_handled!(Subscribe, Unsubscribe, VerifyAttachment);

/// The subscription messages are built as wire messages already; asking for
/// one on a session re-addresses it.
macro_rules! readdress {
    ($($name:ident),+) => {$(
        impl ToWire for $name {
            type Wire = $name;

            fn to_wire(&self, session_id: &str) -> $name {
                $name {
                    session_id: session_id.to_owned(),
                    ..self.clone()
                }
            }
        }
    )+};
}

readdress!(Subscribe, Unsubscribe, VerifyAttachment);

#[cfg(test)]
mod tests {
    use super::*;
    use kameo::remote::RemoteMessage;

    #[test]
    fn every_id_is_in_the_session_namespace() {
        fn id<W>() -> &'static str
        where
            SessionGateway: RemoteMessage<W>,
        {
            <SessionGateway as RemoteMessage<W>>::REMOTE_ID
        }
        for id in [
            id::<GetHistory>(),
            id::<GetEventStreamChunk>(),
            id::<SetMode>(),
            id::<Undo>(),
            id::<Redo>(),
            id::<SetPlanningContext>(),
            id::<Prompt>(),
            id::<SubmitInput>(),
            id::<Cancel>(),
            id::<Subscribe>(),
            id::<VerifyAttachment>(),
        ] {
            assert!(id.starts_with("querymt::session::"), "{id}");
        }
        assert_eq!(id::<Undo>(), "querymt::session::Undo");
        assert_eq!(id::<SubmitInput>(), "querymt::session::SubmitInput");
    }

    #[test]
    fn a_request_without_a_session_id_does_not_decode() {
        #[derive(Serialize)]
        struct Bare {
            mode: AgentMode,
        }
        let bytes = rmp_serde::to_vec_named(&Bare {
            mode: AgentMode::Plan,
        })
        .unwrap();
        assert!(rmp_serde::from_slice::<SetMode>(&bytes).is_err());
    }

    fn msgpack_roundtrip<T: Serialize + serde::de::DeserializeOwned>(value: &T) -> T {
        let bytes = rmp_serde::to_vec_named(value).expect("encode");
        rmp_serde::from_slice(&bytes).expect("decode")
    }

    #[test]
    fn prompt_message_serializes() {
        // PromptRequest uses #[serde(rename_all = "camelCase")], so session_id -> sessionId
        // and the content field is called "prompt" in the protocol schema.
        let json = r#"{"session_id":"sess-1","req":{"sessionId":"sess-1","prompt":[]}}"#;
        let rt: Prompt = serde_json::from_str(json).unwrap();
        assert_eq!(rt.req.session_id.to_string(), "sess-1");
        assert!(serde_json::to_string(&rt).unwrap().contains("sess-1"));
    }

    #[test]
    fn unit_turn_messages_keep_their_session_id() {
        let cancel = msgpack_roundtrip(&Cancel {
            session_id: "s".into(),
        });
        let status = msgpack_roundtrip(&GetRuntimeStatus {
            session_id: "s".into(),
        });
        assert_eq!((cancel.session_id(), status.session_id()), ("s", "s"));
    }

    #[test]
    fn a_pass_is_optional_on_prompt_and_input_and_omitted_when_absent() {
        let request = PromptRequest::new("s-1".to_string(), vec!["hi".into()]);
        let prompt = Prompt {
            session_id: "s-1".into(),
            req: request,
            pass: None,
        };
        let json = serde_json::to_value(&prompt).unwrap();
        assert!(json.get("pass").is_none(), "an absent pass is not sent");
        assert!(
            serde_json::from_value::<Prompt>(json)
                .unwrap()
                .pass
                .is_none()
        );
    }

    #[test]
    fn unit_and_small_messages_round_trip() {
        macro_rules! round_trips {
            ($($ty:ident),+) => {$(
                let decoded = msgpack_roundtrip(&$ty { session_id: "s-1".into() });
                assert_eq!(decoded.session_id(), "s-1");
            )+};
        }
        round_trips!(
            GetHistory,
            SessionDeliveryBarrier,
            GetSessionControl,
            GetMode,
            GetSessionLimits,
            GetLlmConfig,
            GetReasoningEffort,
            Redo,
            GetFileIndex
        );
    }

    #[test]
    fn get_mode_message_serializes() {
        let decoded = msgpack_roundtrip(&GetMode {
            session_id: "s".into(),
        });
        assert_eq!(decoded.session_id, "s");
    }

    #[test]
    fn set_mode_message_serializes() {
        let decoded = msgpack_roundtrip(&SetMode {
            session_id: "s".into(),
            mode: AgentMode::Plan,
        });
        assert_eq!(decoded.mode, AgentMode::Plan);
    }

    #[test]
    fn set_reasoning_effort_message_serializes() {
        let decoded = msgpack_roundtrip(&SetReasoningEffort {
            session_id: "s".into(),
            effort: Some(ReasoningEffort::High),
            effort_none: false,
        });
        assert_eq!(decoded.effort, Some(ReasoningEffort::High));
    }

    #[test]
    fn set_reasoning_effort_none_serializes() {
        let decoded = msgpack_roundtrip(&SetReasoningEffort {
            session_id: "s".into(),
            effort: None,
            effort_none: false,
        });
        assert_eq!(decoded.effort, None);
    }

    /// The `none` level reaches a new owner as `none` and an owner built
    /// before it existed as "auto" (it decodes the message, it does not fail).
    #[test]
    fn set_reasoning_effort_level_none_reaches_old_and_new_owners() {
        /// The message as an owner built before the level decodes it.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        enum OldEffort {
            #[serde(rename = "low")]
            Low,
            #[serde(rename = "medium")]
            Medium,
            #[serde(rename = "high")]
            High,
            #[serde(rename = "max")]
            Max,
        }
        #[derive(Deserialize)]
        struct OldSetReasoningEffort {
            session_id: String,
            effort: Option<OldEffort>,
        }

        let wire = messages::SetReasoningEffort {
            effort: Some(ReasoningEffort::None),
        }
        .to_wire("s");
        let bytes = rmp_serde::to_vec_named(&wire).expect("encode");
        let old: OldSetReasoningEffort = rmp_serde::from_slice(&bytes).expect("old owner decodes");
        assert_eq!(old.session_id, "s");
        assert!(old.effort.is_none(), "an old owner reads auto");
        let new: SetReasoningEffort = rmp_serde::from_slice(&bytes).expect("decode");
        assert_eq!(new.into_local().effort, Some(ReasoningEffort::None));
    }

    #[test]
    fn set_session_model_serializes() {
        let decoded = msgpack_roundtrip(&SetSessionModel {
            session_id: "s".into(),
            selection: SessionModelSelection {
                model_id: "mock/model".into(),
                provider_node_id: Some("node".into()),
            },
        });
        assert_eq!(decoded.selection.model_id, "mock/model");
        assert_eq!(decoded.selection.provider_node_id.as_deref(), Some("node"));
    }

    #[test]
    fn undo_message_serializes() {
        let decoded = msgpack_roundtrip(&Undo {
            session_id: "s".into(),
            message_id: "m-1".into(),
        });
        assert_eq!(decoded.message_id, "m-1");
    }

    #[test]
    fn set_planning_context_message_serializes() {
        let decoded = msgpack_roundtrip(&SetPlanningContext {
            session_id: "s".into(),
            summary: "plan".into(),
        });
        assert_eq!(decoded.summary, "plan");
    }

    #[test]
    fn set_llm_config_message_serializes() {
        let decoded = msgpack_roundtrip(&SetLlmConfig {
            session_id: "s".into(),
            config: LLMParams::new().provider("openai").model("gpt-4"),
            provider_node_id: None,
        });
        assert!(decoded.provider_node_id.is_none());
    }

    #[test]
    fn read_remote_file_message_serializes() {
        let decoded = msgpack_roundtrip(&ReadRemoteFile {
            session_id: "s".into(),
            path: "/tmp/test.txt".into(),
            offset: 10,
            limit: 100,
        });
        assert_eq!(decoded.path, "/tmp/test.txt");
        assert_eq!((decoded.offset, decoded.limit), (10, 100));
    }

    #[test]
    fn get_event_stream_chunk_msgpack_roundtrip() {
        let decoded = msgpack_roundtrip(&GetEventStreamChunk {
            session_id: "s".into(),
            after_source_seq: Some(7),
            before_source_seq: None,
            tail: true,
            max_events: 5_000,
            max_bytes: 4 * 1024 * 1024,
        });
        assert_eq!(decoded.after_source_seq, Some(7));
        assert_eq!(decoded.before_source_seq, None);
        assert!(decoded.tail);
        assert_eq!(decoded.max_events, 5_000);
        assert_eq!(decoded.max_bytes, 4 * 1024 * 1024);
    }

    #[test]
    fn get_event_stream_chunk_defaults_optional_fields() {
        #[derive(Serialize)]
        struct Minimal {
            session_id: &'static str,
            max_events: usize,
            max_bytes: usize,
        }
        let bytes = rmp_serde::to_vec_named(&Minimal {
            session_id: "s",
            max_events: 10,
            max_bytes: 100,
        })
        .unwrap();
        let decoded: GetEventStreamChunk = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded.after_source_seq, None);
        assert_eq!(decoded.before_source_seq, None);
        assert!(!decoded.tail);
    }

    #[test]
    fn malformed_selector_fails_to_decode() {
        assert!(serde_json::from_str::<querymt_agent_config::config::ToolSpec>(r#""a.""#).is_err());
        assert!(
            serde_json::from_str::<querymt_agent_config::config::ToolSpec>(r#""a.*.b""#).is_err()
        );
    }

    #[test]
    fn unsubscribe_events_message_serializes() {
        let decoded = msgpack_roundtrip(&Unsubscribe {
            session_id: "s-1".into(),
            relay_actor_id: 9,
            relay_dht_name: "relay/a".into(),
        });
        assert_eq!(decoded.relay_actor_id, 9);
        assert_eq!(decoded.relay_dht_name, "relay/a");
    }

    #[test]
    fn subscribe_events_deserializes_legacy_payload() {
        // The form before this change named the relay by name alone (no
        // reference, no cursor): it is not a subscription any more.
        #[derive(Serialize)]
        struct NameOnly {
            session_id: &'static str,
            relay_actor_id: u64,
            relay_dht_name: &'static str,
        }
        let bytes = rmp_serde::to_vec_named(&NameOnly {
            session_id: "s",
            relay_actor_id: 1,
            relay_dht_name: "relay/a",
        })
        .unwrap();
        assert!(rmp_serde::from_slice::<Subscribe>(&bytes).is_err());
    }

    macro_rules! unit_round_trip {
        ($($test:ident => $ty:ident),+ $(,)?) => {$(
            #[test]
            fn $test() {
                let decoded = msgpack_roundtrip(&$ty { session_id: "s-1".into() });
                assert_eq!(decoded.session_id(), "s-1");
            }
        )+};
    }

    unit_round_trip!(
        get_file_index_message_serializes => GetFileIndex,
        get_history_message_serializes => GetHistory,
        get_llm_config_serializes => GetLlmConfig,
        get_reasoning_effort_message_serializes => GetReasoningEffort,
        get_session_limits_serializes => GetSessionLimits,
        redo_message_serializes => Redo,
    );

    #[test]
    fn unit_turn_messages_keep_legacy_wire_payloads() {
        // A unit message is a map with the session id on the wire (no longer
        // an empty array): the old payload does not decode.
        let legacy = [0x90]; // MessagePack empty array
        assert!(rmp_serde::from_slice::<Cancel>(&legacy).is_err());
        assert!(rmp_serde::from_slice::<GetRuntimeStatus>(&legacy).is_err());
    }

    #[test]
    fn subscribe_events_message_serializes() {
        // The reference is a direct capability: it needs a mesh to build one,
        // so this checks the shape the owner requires through the name-only form.
        #[derive(Serialize)]
        struct WithoutReference {
            session_id: &'static str,
            relay_actor_id: u64,
            relay_dht_name: &'static str,
        }
        let bytes = rmp_serde::to_vec_named(&WithoutReference {
            session_id: "s",
            relay_actor_id: 3,
            relay_dht_name: "relay/a",
        })
        .unwrap();
        assert!(
            rmp_serde::from_slice::<Subscribe>(&bytes).is_err(),
            "a subscription carries a relay reference"
        );
    }

    #[test]
    fn for_session_keeps_the_inner_message_id() {
        fn id<W>() -> &'static str
        where
            SessionGateway: RemoteMessage<W>,
        {
            <SessionGateway as RemoteMessage<W>>::REMOTE_ID
        }
        assert_eq!(id::<Cancel>(), "querymt::session::Cancel");
        assert_eq!(id::<GetMode>(), "querymt::session::GetMode");
    }

    #[test]
    fn for_session_round_trips_unit_and_struct_messages() {
        let decoded = msgpack_roundtrip(&SetMode {
            session_id: "s-2".into(),
            mode: AgentMode::Plan,
        });
        assert_eq!(decoded.session_id, "s-2");
        assert_eq!(decoded.mode, AgentMode::Plan);
        let decoded = msgpack_roundtrip(&GetMode {
            session_id: "s-1".into(),
        });
        assert_eq!(decoded.session_id, "s-1");
    }
}
