//! Recipe references (URL, `qmt://recipe/` link, id), links and fetching by URL.

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::document::{MAX_DOCUMENT_BYTES, Recipe, RecipeError, valid_id};

/// Prefix of a recipe link.
pub const LINK_PREFIX: &str = "qmt://recipe/";
/// How long a recipe URL may take to answer.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// What a reference text names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    Url(String),
    Link(String),
    Id(String),
}

impl Reference {
    /// Classify `text`. Anything but an `https://` URL, a `qmt://recipe/` link or a recipe id is
    /// not a reference.
    pub fn parse(text: &str) -> Result<Reference, RecipeError> {
        let text = text.trim();
        if text.starts_with("https://") {
            return Ok(Reference::Url(text.to_string()));
        }
        if text.starts_with("http://") {
            return Err(RecipeError::general(
                "plain http:// is not accepted; give an https:// URL",
            ));
        }
        if text.starts_with(LINK_PREFIX) {
            return Ok(Reference::Link(text.to_string()));
        }
        if valid_id(text) {
            return Ok(Reference::Id(text.to_string()));
        }
        Err(RecipeError::general(format!(
            "`{}` is not a recipe reference; give an https:// URL, a qmt://recipe/ link or a recipe id",
            truncate(text, 60)
        )))
    }

    /// Whether `text` looks like a URL or link (as opposed to an id or anything else). Used by
    /// callers that decide whether to try resolving a pasted text.
    pub fn looks_remote(text: &str) -> bool {
        let text = text.trim();
        text.starts_with("https://") || text.starts_with("http://") || text.starts_with(LINK_PREFIX)
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max).collect();
        format!("{cut}…")
    }
}

/// A recipe read from a URL or a link.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    pub recipe: Recipe,
    /// The host the recipe came from (`github.com/<owner>/<repo>` for a GitHub file page), or
    /// `link` for a link.
    pub origin: String,
}

/// Why a fetch failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// No answer within the time limit.
    Timeout,
    /// The host answered with this status.
    Status(u16),
    /// Anything else (DNS, TLS, a redirect to a non-HTTPS URL ...).
    Other(String),
}

/// HTTP access for recipes and catalogs. Real code uses [`HttpTransport`]; tests pass a fake.
#[async_trait]
pub trait Transport: Send + Sync {
    /// GET `url` over HTTPS and return at most `limit` bytes of the body (reading stops there),
    /// within `timeout`.
    async fn get(&self, url: &str, limit: usize, timeout: Duration) -> Result<Vec<u8>, FetchError>;
}

/// [`Transport`] over `reqwest`: HTTPS-only redirects, a total time limit and a body cap.
#[derive(Debug, Clone, Default)]
pub struct HttpTransport;

#[async_trait]
impl Transport for HttpTransport {
    async fn get(&self, url: &str, limit: usize, timeout: Duration) -> Result<Vec<u8>, FetchError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.url().scheme() != "https" {
                    attempt.error("redirect to a URL that is not https://")
                } else if attempt.previous().len() >= 5 {
                    attempt.error("too many redirects")
                } else {
                    attempt.follow()
                }
            }))
            .user_agent(concat!("querymt-recipes/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| FetchError::Other(e.to_string()))?;
        let read = async {
            let mut response = client
                .get(url)
                .send()
                .await
                .map_err(|e| FetchError::Other(error_chain(&e)))?;
            if !response.status().is_success() {
                return Err(FetchError::Status(response.status().as_u16()));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| FetchError::Other(error_chain(&e)))?
            {
                body.extend_from_slice(&chunk);
                if body.len() >= limit {
                    body.truncate(limit);
                    break;
                }
            }
            Ok(body)
        };
        match tokio::time::timeout(timeout, read).await {
            Ok(result) => result,
            Err(_) => Err(FetchError::Timeout),
        }
    }
}

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

/// `(host, path)` of an `https://` URL; the path starts with `/` or is empty.
pub fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    (!host.is_empty()).then_some((host, path))
}

/// The raw-content URL of a `github.com` file page, with its origin.
fn rewrite_github(host: &str, path: &str) -> Option<(String, String)> {
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if parts.len() >= 5 && parts[2] == "blob" && parts[..2].iter().all(|p| !p.is_empty()) {
        let (owner, repo) = (parts[0], parts[1]);
        let rest = parts[3..].join("/");
        return Some((
            format!("https://raw.githubusercontent.com/{owner}/{repo}/{rest}"),
            format!("github.com/{owner}/{repo}"),
        ));
    }
    None
}

/// Fetch and validate the recipe at `url`.
pub async fn fetch(transport: &dyn Transport, url: &str) -> Result<Fetched, RecipeError> {
    let (host, path) = split_url(url)
        .ok_or_else(|| RecipeError::general(format!("`{url}` is not an https:// URL")))?;
    let (target, origin) = match rewrite_github(host, path) {
        Some(pair) => pair,
        None => (url.to_string(), host.to_ascii_lowercase()),
    };
    let fetch_host = split_url(&target).map_or(host, |(h, _)| h).to_string();
    let body = transport
        .get(&target, MAX_DOCUMENT_BYTES + 1, FETCH_TIMEOUT)
        .await
        .map_err(|e| match e {
            FetchError::Timeout => RecipeError::general(format!(
                "{origin} did not answer within {} seconds",
                FETCH_TIMEOUT.as_secs()
            )),
            FetchError::Status(status) => {
                RecipeError::general(format!("{origin} answered with HTTP status {status}"))
            }
            FetchError::Other(cause) => {
                RecipeError::general(format!("could not read from {fetch_host}: {cause}"))
            }
        })?;
    let not_a_recipe = || RecipeError::general(format!("the content at {origin} is not a recipe"));
    if body.len() > MAX_DOCUMENT_BYTES {
        return Err(RecipeError::general(format!(
            "the recipe at {origin} is larger than the {} KiB limit",
            MAX_DOCUMENT_BYTES / 1024
        )));
    }
    let text = String::from_utf8(body).map_err(|_| not_a_recipe())?;
    if toml::from_str::<toml::Table>(&text).is_err() {
        return Err(not_a_recipe());
    }
    let recipe = Recipe::parse(&text)?;
    Ok(Fetched { recipe, origin })
}

/// `qmt://recipe/<payload>` for `document`: the document as unpadded base64url.
pub fn encode_link(document: &str) -> String {
    format!(
        "{LINK_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(document.as_bytes())
    )
}

/// The recipe a link carries. Any failure says the link is damaged or incomplete.
pub fn decode_link(link: &str) -> Result<Recipe, RecipeError> {
    let damaged =
        |cause: &str| RecipeError::general(format!("the link is damaged or incomplete ({cause})"));
    let payload = link
        .trim()
        .strip_prefix(LINK_PREFIX)
        .ok_or_else(|| damaged("it does not start with qmt://recipe/"))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload.as_bytes())
        .map_err(|e| damaged(&e.to_string()))?;
    let text = String::from_utf8(bytes).map_err(|_| damaged("the payload is not text"))?;
    Recipe::parse(&text).map_err(|e| damaged(&e.to_string()))
}

/// Resolve a URL or link. An id is not remote: `Ok(None)`.
pub async fn resolve_remote(
    transport: &dyn Transport,
    reference: &Reference,
) -> Result<Option<Fetched>, RecipeError> {
    match reference {
        Reference::Url(url) => fetch(transport, url).await.map(Some),
        Reference::Link(link) => Ok(Some(Fetched {
            recipe: decode_link(link)?,
            origin: "link".to_string(),
        })),
        Reference::Id(_) => Ok(None),
    }
}

/// A scripted [`Transport`] for tests in this crate and its consumers.
#[cfg(any(test, feature = "test-support"))]
pub mod fake {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    /// Answers by URL and records every request.
    #[derive(Default)]
    pub struct FakeTransport {
        pub answers: Mutex<HashMap<String, Result<Vec<u8>, FetchError>>>,
        pub requests: Mutex<Vec<String>>,
    }

    impl FakeTransport {
        pub fn with(url: &str, answer: Result<Vec<u8>, FetchError>) -> Self {
            let fake = Self::default();
            fake.set(url, answer);
            fake
        }

        pub fn set(&self, url: &str, answer: Result<Vec<u8>, FetchError>) {
            self.answers.lock().unwrap().insert(url.to_string(), answer);
        }

        pub fn requested(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn get(
            &self,
            url: &str,
            limit: usize,
            _timeout: Duration,
        ) -> Result<Vec<u8>, FetchError> {
            self.requests.lock().unwrap().push(url.to_string());
            match self.answers.lock().unwrap().get(url) {
                Some(Ok(body)) => Ok(body[..body.len().min(limit)].to_vec()),
                Some(Err(e)) => Err(e.clone()),
                None => Err(FetchError::Status(404)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeTransport;
    use super::*;
    use crate::document::fixtures::doc;

    #[test]
    fn plain_http_refused() {
        let error = Reference::parse("http://example.com/r.toml").unwrap_err();
        assert!(error.message.contains("https://"), "{error}");
    }

    #[test]
    fn references_are_classified() {
        assert_eq!(
            Reference::parse("qwen4-q4").unwrap(),
            Reference::Id("qwen4-q4".into())
        );
        assert!(matches!(
            Reference::parse("https://example.com/a.toml").unwrap(),
            Reference::Url(_)
        ));
        assert!(matches!(
            Reference::parse("qmt://recipe/abc").unwrap(),
            Reference::Link(_)
        ));
        assert!(Reference::parse("Not A Reference").is_err());
    }

    #[tokio::test]
    async fn recipe_fetched_from_a_url() {
        let url = "https://example.com/qwen4.toml";
        let transport = FakeTransport::with(url, Ok(doc("").into_bytes()));
        let fetched = fetch(&transport, url).await.unwrap();
        assert_eq!(fetched.recipe.id, "qwen4-q4");
        assert_eq!(fetched.origin, "example.com");
        assert_eq!(transport.requested(), [url]);
    }

    #[tokio::test]
    async fn github_file_page_is_read_as_the_file() {
        let raw = "https://raw.githubusercontent.com/acme/recipes/main/qwen4.toml";
        let transport = FakeTransport::with(raw, Ok(doc("").into_bytes()));
        let fetched = fetch(
            &transport,
            "https://github.com/acme/recipes/blob/main/qwen4.toml",
        )
        .await
        .unwrap();
        assert_eq!(transport.requested(), [raw]);
        assert_eq!(fetched.origin, "github.com/acme/recipes");
    }

    #[tokio::test]
    async fn response_is_not_a_recipe() {
        let url = "https://example.com/page";
        let transport = FakeTransport::with(url, Ok(b"<html><body>hi</body></html>".to_vec()));
        let error = fetch(&transport, url).await.unwrap_err();
        assert!(error.message.contains("example.com"), "{error}");
        assert!(error.message.contains("not a recipe"), "{error}");
    }

    #[tokio::test]
    async fn host_does_not_answer_in_time() {
        let url = "https://slow.example.org/r.toml";
        let transport = FakeTransport::with(url, Err(FetchError::Timeout));
        let error = fetch(&transport, url).await.unwrap_err();
        assert!(error.message.contains("slow.example.org"), "{error}");
        assert!(error.message.contains("10 seconds"), "{error}");
    }

    #[test]
    fn link_round_trip() {
        let document = doc("[config]\ntemperature = 0.5\n");
        let link = encode_link(&document);
        assert!(link.starts_with("qmt://recipe/"));
        assert!(!link[LINK_PREFIX.len()..].contains(['=', '+', '/']));
        let recipe = decode_link(&link).unwrap();
        assert_eq!(recipe.raw, document);
    }

    #[test]
    fn truncated_link() {
        let link = encode_link(&doc(""));
        let cut = &link[..link.len() - 40];
        let error = decode_link(cut).unwrap_err();
        assert!(error.message.contains("damaged or incomplete"), "{error}");
    }
}
