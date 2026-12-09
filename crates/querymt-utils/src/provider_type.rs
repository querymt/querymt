//! Provider types: what a provider plugin reports as its name.
//!
//! A type is `<base>` or `<base>+<build>`, for example `llama_cpp` and
//! `llama_cpp+club3090`. A patched build names itself this way, and code whose
//! behaviour depends on the kind of provider compares the base.
//!
//! - `<base>` is 1–32 characters from `a-z`, `0-9`, `_`.
//! - `<build>` is 1–32 characters from `a-z`, `0-9`, `.`, `_`, `-`.

use std::fmt;

/// A provider type split into its base and optional build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderType<'a> {
    pub base: &'a str,
    pub build: Option<&'a str>,
}

/// Why a text is not a provider type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTypeError(String);

impl fmt::Display for ProviderTypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProviderTypeError {}

const MAX_PART: usize = 32;

fn base_ok(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
}

fn build_ok(c: char) -> bool {
    base_ok(c) || c == '.' || c == '-'
}

fn check(part: &str, what: &str, ok: fn(char) -> bool, allowed: &str) -> Result<(), String> {
    if part.is_empty() || part.chars().count() > MAX_PART {
        return Err(format!(
            "the {what} must be 1 to {MAX_PART} characters from {allowed}"
        ));
    }
    if !part.chars().all(ok) {
        return Err(format!("the {what} may only use {allowed}"));
    }
    Ok(())
}

/// Split a provider type into base and build, checking the character rules.
///
/// The error names the form `<base>+<build>`.
pub fn split_provider_type(text: &str) -> Result<ProviderType<'_>, ProviderTypeError> {
    let (base, build) = match text.split_once('+') {
        Some((base, build)) => (base, Some(build)),
        None => (text, None),
    };
    let fail = |reason: String| {
        ProviderTypeError(format!(
            "'{text}' is not a provider type of the form <base> or <base>+<build>: {reason}"
        ))
    };
    check(base, "base", base_ok, "a-z, 0-9 and _").map_err(fail)?;
    if let Some(build) = build {
        check(build, "build", build_ok, "a-z, 0-9, '.', '_' and '-'").map_err(fail)?;
    }
    Ok(ProviderType { base, build })
}

/// The base of a provider type, whatever its build. A text that is not a valid
/// provider type is returned whole, so a literal comparison still behaves as before.
pub fn provider_base(text: &str) -> &str {
    match split_provider_type(text) {
        Ok(parsed) => parsed.base,
        Err(_) => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_type_splits_base_and_build() {
        let parsed = split_provider_type("llama_cpp+club3090").unwrap();
        assert_eq!(parsed.base, "llama_cpp");
        assert_eq!(parsed.build, Some("club3090"));
        let parsed = split_provider_type("llama_cpp+club.3090_a-b").unwrap();
        assert_eq!(parsed.build, Some("club.3090_a-b"));
        assert_eq!(provider_base("llama_cpp+club3090"), "llama_cpp");
    }

    #[test]
    fn provider_type_without_build_has_no_build() {
        let parsed = split_provider_type("mistralrs").unwrap();
        assert_eq!(parsed.base, "mistralrs");
        assert_eq!(parsed.build, None);
        assert_eq!(provider_base("mistralrs"), "mistralrs");
    }

    #[test]
    fn provider_type_rejects_empty_build() {
        for bad in [
            "llama_cpp+",
            "+club",
            "",
            "Llama",
            "llama cpp",
            "llama_cpp+a+b",
            "llama_cpp+Club",
        ] {
            let error = split_provider_type(bad).unwrap_err().to_string();
            assert!(error.contains("<base>+<build>"), "{bad}: {error}");
        }
        assert!(split_provider_type(&"a".repeat(33)).is_err());
        assert!(split_provider_type(&format!("a+{}", "b".repeat(33))).is_err());
        assert!(split_provider_type(&"a".repeat(32)).is_ok());
    }
}
