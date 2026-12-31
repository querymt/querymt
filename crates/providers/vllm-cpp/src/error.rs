//! `vllm_cpp::Error` and native finish values to `LLMError` (design D16).

use querymt::error::{LLMError, ProviderErrorKind, ProviderFailure};

/// Token-level refusal: `...the maximum model length of N` (`input_processor.cpp`).
pub(crate) const MAXIMUM_MODEL_LENGTH: &str = "maximum model length";
/// Byte-bound refusal: `This model's maximum context length is N tokens...`.
pub(crate) const MAXIMUM_CONTEXT_LENGTH: &str = "maximum context length";

fn failure(kind: ProviderErrorKind, message: String) -> LLMError {
    LLMError::ProviderResponseError(Box::new(ProviderFailure::new(kind, message)))
}

fn is_context_refusal(message: &str) -> bool {
    message.contains(MAXIMUM_MODEL_LENGTH) || message.contains(MAXIMUM_CONTEXT_LENGTH)
}

/// Map an error of a chat request.
pub(crate) fn request_error(error: &vllm_cpp::Error) -> LLMError {
    let text = error.to_string();
    if is_context_refusal(&text) {
        return failure(
            ProviderErrorKind::ContextWindowExceeded,
            format!("vllm_cpp: {text}"),
        );
    }
    match error {
        vllm_cpp::Error::InvalidArgument { .. } => failure(
            ProviderErrorKind::InvalidRequest,
            format!("vllm_cpp: {text}"),
        ),
        vllm_cpp::Error::Runtime { .. }
        | vllm_cpp::Error::NativeUnknown { .. }
        | vllm_cpp::Error::UnknownStatus { .. } => failure(
            ProviderErrorKind::UnknownPermanent,
            format!("vllm_cpp: {text}"),
        ),
        vllm_cpp::Error::InvalidUtf8 { .. } | vllm_cpp::Error::InvalidNativeOutput { .. } => {
            LLMError::ResponseFormatError {
                message: format!("vllm_cpp: {text}"),
                raw_response: String::new(),
            }
        }
        _ => LLMError::ProviderError(format!("vllm_cpp: {text}")),
    }
}

/// Map an error of model resolution or engine load.
pub(crate) fn load_error(error: &vllm_cpp::Error, offline: bool) -> LLMError {
    match error {
        vllm_cpp::Error::HuggingFace(vllm_cpp::HuggingFaceError::CacheMiss { .. }) if offline => {
            LLMError::InvalidRequest(format!(
                "vllm_cpp: the model is not in the Hugging Face cache and `offline` = true forbids a download: {error}"
            ))
        }
        _ => {
            let message = error.to_string();
            let lower = message.to_ascii_lowercase();
            let hint = if message
                .contains("KV cache is needed, which is larger than the available KV cache")
                || message.contains("No available memory for the cache blocks")
            {
                "; the cache groups may need more blocks. Increase `num_blocks` (cannot be combined with `kv_cache_memory_bytes`)"
            } else if message.contains("vulkan:")
                && message
                    .split_once("failed with VkResult ")
                    .is_some_and(|(_, code)| {
                        matches!(code.split_whitespace().next(), Some("-1" | "-2"))
                    })
                || [
                    "out of memory",
                    "bad_alloc",
                    "cannot allocate memory",
                    "allocation failed",
                ]
                .iter()
                .any(|needle| lower.contains(needle))
            {
                "; try a smaller `max_model_len` or reduce the explicit KV pool size"
            } else {
                ""
            };
            LLMError::ProviderError(format!("vllm_cpp: {message}{hint}"))
        }
    }
}

/// A native finish reason of `abort` or `error`.
pub(crate) fn native_finish_failure(reason: &str) -> LLMError {
    failure(
        ProviderErrorKind::UnknownPermanent,
        format!("vllm_cpp: the native engine ended the reply with finish reason `{reason}`"),
    )
}

/// Output the provider cannot decode.
pub(crate) fn format_error(message: impl Into<String>, raw: impl Into<String>) -> LLMError {
    LLMError::ResponseFormatError {
        message: format!("vllm_cpp: {}", message.into()),
        raw_response: raw.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(error: &LLMError) -> Option<ProviderErrorKind> {
        match error {
            LLMError::ProviderResponseError(failure) => Some(failure.kind()),
            _ => None,
        }
    }

    #[test]
    fn prompt_over_the_context_is_a_context_window_error() {
        for message in [
            "prompt of 300 tokens reaches the maximum model length of 128",
            "This model's maximum context length is 128 tokens. However, you requested 300 tokens",
        ] {
            for error in [
                vllm_cpp::Error::InvalidArgument {
                    message: message.to_owned(),
                },
                vllm_cpp::Error::Runtime {
                    message: message.to_owned(),
                },
            ] {
                let mapped = request_error(&error);
                assert_eq!(
                    kind(&mapped),
                    Some(ProviderErrorKind::ContextWindowExceeded)
                );
                assert!(mapped.to_string().contains(message), "{mapped}");
            }
        }
    }

    #[test]
    fn multiple_cache_groups_need_more_blocks() {
        let reason = "To serve at least one request with the model's max seq len (8192), (2 GiB KV cache is needed, which is larger than the available KV cache memory (1 GiB).";
        let err = load_error(
            &vllm_cpp::Error::InvalidArgument {
                message: reason.into(),
            },
            false,
        )
        .to_string();
        for part in [reason, "num_blocks", "kv_cache_memory_bytes"] {
            assert!(err.contains(part), "{err}");
        }
        assert!(!err.contains("max_model_len = 4096"));
    }

    #[test]
    fn allocation_failure_keeps_native_reason() {
        for reason in [
            "CUDA out of memory",
            "vulkan: vkAllocateMemory failed with VkResult -1",
            "vulkan: vkAllocateMemory failed with VkResult -2",
        ] {
            let err = load_error(
                &vllm_cpp::Error::Runtime {
                    message: reason.into(),
                },
                false,
            )
            .to_string();
            assert!(
                err.contains(reason) && err.contains("`max_model_len`"),
                "{err}"
            );
        }
    }

    #[test]
    fn operator_prompt_limit_is_an_invalid_request() {
        let error = vllm_cpp::Error::InvalidArgument {
            message: "prompt exceeds VT_SERVER_MAX_PROMPT_CHARS (1000)".to_owned(),
        };
        let mapped = request_error(&error);
        assert_eq!(kind(&mapped), Some(ProviderErrorKind::InvalidRequest));
        assert!(mapped.to_string().contains("VT_SERVER_MAX_PROMPT_CHARS"));
    }

    #[test]
    fn unknown_parser_name_is_an_invalid_request() {
        let error = vllm_cpp::Error::InvalidArgument {
            message: r#"unknown tool parser "nope" (not a registered parser)"#.to_owned(),
        };
        let mapped = request_error(&error);
        assert_eq!(kind(&mapped), Some(ProviderErrorKind::InvalidRequest));
        assert!(mapped.to_string().contains(r#"unknown tool parser "nope""#));
    }

    #[test]
    fn native_runtime_failure_is_a_permanent_provider_error() {
        for error in [
            vllm_cpp::Error::Runtime {
                message: "device lost".to_owned(),
            },
            vllm_cpp::Error::NativeUnknown {
                message: "device lost".to_owned(),
            },
            vllm_cpp::Error::UnknownStatus {
                status: 99,
                message: "device lost".to_owned(),
            },
        ] {
            let mapped = request_error(&error);
            assert_eq!(kind(&mapped), Some(ProviderErrorKind::UnknownPermanent));
            assert!(mapped.to_string().contains("device lost"));
        }
        let finish = native_finish_failure("abort");
        assert_eq!(kind(&finish), Some(ProviderErrorKind::UnknownPermanent));
    }

    #[test]
    fn malformed_native_output_error_is_a_response_format_error() {
        for error in [
            vllm_cpp::Error::InvalidUtf8 {
                field: "stream delta",
            },
            vllm_cpp::Error::InvalidNativeOutput {
                field: "chat response",
                message: "null pointer",
            },
        ] {
            let mapped = request_error(&error);
            assert!(
                matches!(&mapped, LLMError::ResponseFormatError { message, .. } if message.contains(&error.to_string())),
                "{mapped:?}"
            );
        }
    }

    #[test]
    fn unlisted_native_error_is_a_provider_error() {
        let error = vllm_cpp::Error::RequestCallbackThread {
            operation: "chat_stream_json",
        };
        let mapped = request_error(&error);
        match mapped {
            LLMError::ProviderError(message) => {
                assert!(message.starts_with("vllm_cpp:"));
                assert!(message.contains(&error.to_string()));
            }
            other => panic!("expected a provider error, got {other:?}"),
        }
    }
}
