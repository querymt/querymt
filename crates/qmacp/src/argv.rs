//! One argument splitter for every place qmacp reads a command line from text: `exec` lines,
//! `stdio:` addresses, `--spawn` and `--reply-exec`.
//!
//! - Single quotes are literal.
//! - Inside double quotes `\"` produces `"` and `\\` produces `\`; any other backslash is kept.
//! - Outside quotes backslashes are literal, so Windows paths need no escaping.
//! - Unquoted whitespace separates arguments. A quoted empty string is an empty argument.
//! - An unterminated quote is an error.

use std::fmt;

/// An unterminated quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitError {
    quote: char,
}

impl fmt::Display for SplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unterminated {} quote", self.quote)
    }
}

impl std::error::Error for SplitError {}

/// Split `line` into arguments.
pub fn split(line: &str) -> Result<Vec<String>, SplitError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote = None::<char>;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('"'), '\\') if matches!(chars.peek(), Some('"' | '\\')) => {
                current.push(chars.next().unwrap_or('\\'));
            }
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(ch);
                in_token = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            (None, c) => {
                current.push(c);
                in_token = true;
            }
        }
    }
    if let Some(quote) = quote {
        return Err(SplitError { quote });
    }
    if in_token {
        args.push(current);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn quotes_group_words() {
        assert_eq!(
            split(r#"prompt --new "fix the build" 'a b'"#).unwrap(),
            ["prompt", "--new", "fix the build", "a b"]
        );
    }

    #[test]
    fn double_quote_escapes_are_quote_and_backslash_only() {
        assert_eq!(
            split(r#"call _x/echo "{\"a\": \"b c\"}""#).unwrap(),
            ["call", "_x/echo", r#"{"a": "b c"}"#]
        );
        assert_eq!(split(r#""a\\b" "c\d""#).unwrap(), [r"a\b", r"c\d"]);
    }

    #[test]
    fn backslashes_are_literal_outside_double_quotes() {
        assert_eq!(
            split(r"--cwd C:\work\repo 'a\b'").unwrap(),
            ["--cwd", r"C:\work\repo", r"a\b"]
        );
    }

    #[test]
    fn an_empty_quoted_string_is_an_argument() {
        assert_eq!(split(r#"a "" b"#).unwrap(), ["a", "", "b"]);
    }

    #[test]
    fn an_unterminated_quote_is_an_error() {
        assert!(split(r#"prompt "x"#).is_err());
        assert!(split("prompt 'x").is_err());
    }
}
