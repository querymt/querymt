//! A prompt that failed, read from the `session/prompt` error: what kind of
//! failure, the provider's own words, which provider and model, whether a
//! retry may help, and the raw error for "Copy with details". Its card sits
//! under the failed prompt (`Overlay::failures`). The agent sends the
//! provider's message, kind and retryability in the error's `data`
//! (`agent-runtime` `error.rs`, code -32010); the error's own `message` is
//! only "Provider request failed". UI-free.

use serde_json::Value;

/// What went wrong, as the card's title names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    QuotaExceeded,
    RateLimited,
    Authentication,
    ContextWindowExceeded,
    InvalidRequest,
    Provider,
    Unknown,
}

impl FailureKind {
    fn of(kind: Option<&str>) -> Option<Self> {
        Some(match kind? {
            "quota_exceeded" => Self::QuotaExceeded,
            "rate_limited" => Self::RateLimited,
            "authentication" => Self::Authentication,
            "context_window_exceeded" => Self::ContextWindowExceeded,
            "invalid_request" => Self::InvalidRequest,
            _ => return None,
        })
    }

    /// From a message without data: the words providers use for each kind.
    fn guess(text: &str) -> Self {
        let t = text.to_lowercase();
        let any = |words: &[&str]| words.iter().any(|w| t.contains(w));
        if any(&[
            "quota_exceeded",
            "usage_limit_reached",
            "usage limit",
            "insufficient_quota",
        ]) {
            Self::QuotaExceeded
        } else if any(&["rate_limited", "rate limit", "too many requests"]) {
            Self::RateLimited
        } else if any(&[
            "authentication",
            "auth error",
            "invalid api key",
            "no api key",
            "missing api key",
            "no credentials",
            "unauthorized",
            "forbidden",
        ]) {
            Self::Authentication
        } else if any(&["context_window_exceeded", "context length"]) {
            Self::ContextWindowExceeded
        } else {
            Self::Unknown
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::QuotaExceeded => "Usage limit reached",
            Self::RateLimited => "Provider is rate limiting requests",
            Self::Authentication => "Provider authentication required",
            Self::ContextWindowExceeded => "Context window exceeded",
            Self::InvalidRequest => "Provider rejected the request",
            Self::Provider => "Provider request failed",
            Self::Unknown => "Prompt failed",
        }
    }

    /// What to do next, when the kind says.
    pub fn hint(self) -> Option<&'static str> {
        match self {
            Self::QuotaExceeded => {
                Some("Choose another model or provider, or wait until the limit resets.")
            }
            Self::Authentication => Some("Sign in to the provider again, or check its key."),
            Self::ContextWindowExceeded => Some("Compact the session, or continue in a new one."),
            _ => None,
        }
    }
}

/// A failed prompt and what is needed to send it again.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptFailure {
    pub kind: FailureKind,
    /// The provider's own words, else the error's message.
    pub message: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// The agent says sending it again may work.
    pub retryable: bool,
    /// The raw error: `{code, message, data}` as indented JSON, or the text.
    pub details: String,
    /// The prompt's content blocks, to send again as they were.
    pub prompt: Vec<Value>,
}

impl PromptFailure {
    /// From the error's text and its `error` object (`None` for a transport
    /// failure).
    pub fn of(text: &str, raw: Option<&Value>, prompt: Vec<Value>) -> Self {
        let data = raw.and_then(|r| r.get("data")).filter(|d| d.is_object());
        let field = |key: &str| {
            data.and_then(|d| d.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let details = raw
            .and_then(|r| serde_json::to_string_pretty(r).ok())
            .unwrap_or_else(|| text.to_owned());
        let from_provider = data.is_some_and(|d| {
            d.get("category").and_then(Value::as_str) == Some("provider")
                || FailureKind::of(d.get("kind").and_then(Value::as_str)).is_some()
        });
        if from_provider {
            let kind = FailureKind::of(field("kind").as_deref()).unwrap_or(FailureKind::Provider);
            return Self {
                kind,
                message: field("message")
                    .or_else(|| field("error"))
                    .unwrap_or_else(|| text.to_owned()),
                provider: field("provider"),
                model: field("model"),
                retryable: data
                    .and_then(|d| d.get("retryable"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                details,
                prompt,
            };
        }
        let message = raw
            .and_then(|r| r.get("message"))
            .and_then(Value::as_str)
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(text)
            .trim()
            .to_owned();
        let kind = FailureKind::guess(&message);
        Self {
            kind,
            message,
            provider: None,
            model: None,
            // A transport failure may well pass the next time.
            retryable: kind == FailureKind::RateLimited || raw.is_none(),
            details,
            prompt,
        }
    }

    pub fn title(&self) -> &'static str {
        self.kind.title()
    }

    /// The message, said by the provider when it is known: `OpenAI: …`.
    pub fn summary(&self) -> String {
        match &self.provider {
            Some(provider) => format!("{}: {}", provider_name(provider), self.message),
            None => self.message.clone(),
        }
    }

    /// What "Copy message" and "Copy with details" put on the clipboard.
    pub fn clipboard(&self, details: bool) -> String {
        let mut lines = vec![self.title().to_owned(), self.summary()];
        if details {
            if let Some(provider) = &self.provider {
                lines.push(format!("Provider: {provider}"));
            }
            if let Some(model) = &self.model {
                lines.push(format!("Model: {model}"));
            }
            lines.push(String::new());
            lines.push("Technical details:".into());
            lines.push(self.details.clone());
        }
        lines.join("\n")
    }
}

/// A provider id as its maker writes it.
pub fn provider_name(provider: &str) -> String {
    match provider.trim().to_lowercase().as_str() {
        "openai" => "OpenAI".into(),
        "azure-openai" | "azure_openai" => "Azure OpenAI".into(),
        "xai" => "xAI".into(),
        "openrouter" => "OpenRouter".into(),
        "deepseek" => "DeepSeek".into(),
        _ => provider
            .split(['-', '_', ' '])
            .filter(|p| !p.is_empty())
            .map(|p| {
                let mut c = p.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_provider_error_says_what_the_provider_said() {
        let raw = json!({ "code": -32010, "message": "Provider request failed", "data": {
            "category": "provider", "kind": "rate_limited",
            "message": "Too many requests, retry after 20s.",
            "provider": "openai", "model": "gpt-x", "retryable": true,
            "error": "HTTP 429" } });
        let f = PromptFailure::of(
            "Provider request failed",
            Some(&raw),
            vec![json!({"type": "text", "text": "hi"})],
        );
        assert_eq!(f.kind, FailureKind::RateLimited);
        assert_eq!(f.title(), "Provider is rate limiting requests");
        assert_eq!(f.summary(), "OpenAI: Too many requests, retry after 20s.");
        assert!(f.retryable);
        assert_eq!(f.model.as_deref(), Some("gpt-x"));
        let copied = f.clipboard(true);
        assert!(copied.starts_with("Provider is rate limiting requests\nOpenAI: Too many"));
        assert!(copied.contains("Model: gpt-x") && copied.contains("\"code\": -32010"));
        assert!(!f.clipboard(false).contains("Technical details"));
    }

    #[test]
    fn an_unknown_provider_kind_is_a_provider_failure() {
        let raw = json!({ "code": -32010, "message": "Provider request failed", "data": {
            "category": "provider", "kind": "server_error", "error": "HTTP 502 Bad Gateway",
            "provider": "codex", "retryable": false } });
        let f = PromptFailure::of("Provider request failed", Some(&raw), Vec::new());
        assert_eq!(f.kind, FailureKind::Provider);
        assert_eq!(f.summary(), "Codex: HTTP 502 Bad Gateway");
        assert!(!f.retryable);
    }

    #[test]
    fn an_error_without_data_is_read_from_its_words() {
        let f = PromptFailure::of("auth error: invalid api key", None, Vec::new());
        assert_eq!(f.kind, FailureKind::Authentication);
        assert_eq!(f.details, "auth error: invalid api key");
        // A transport failure: trying again may work.
        assert!(f.retryable);
        let raw = json!({ "code": -32603, "message": "run panicked: boom" });
        let f = PromptFailure::of("run panicked: boom", Some(&raw), Vec::new());
        assert_eq!((f.kind, f.title()), (FailureKind::Unknown, "Prompt failed"));
        assert!(!f.retryable);
    }
}
