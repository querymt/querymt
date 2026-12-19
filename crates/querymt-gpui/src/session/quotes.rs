//! Quotes of messages waiting to go with the next prompt (change
//! `add-message-quotes`, design D1): each is sent as a Markdown blockquote
//! followed by its comment, before the typed text, which a `---` rule sets
//! apart.

/// A selection of a message the user quoted, with their comment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PendingQuote {
    pub(crate) id: u64,
    pub(crate) text: String,
    /// As typed; trimmed when sent, and a blank one is no comment.
    pub(crate) comment: String,
}

/// The prompt text: each quote in order, its lines prefixed with `> ` (an
/// empty line with `>`), then its trimmed comment after a blank line; then,
/// when there are quotes and typed `text`, a `---` rule and the trimmed text.
/// Parts are separated by one blank line (a `---` right under a line of text
/// would make it a heading instead).
pub(crate) fn compose_prompt(text: &str, quotes: &[PendingQuote]) -> String {
    let mut parts = Vec::new();
    for quote in quotes {
        let mut part = quote
            .text
            .lines()
            .map(|line| {
                if line.is_empty() {
                    ">".to_string()
                } else {
                    format!("> {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let comment = quote.comment.trim();
        if !comment.is_empty() {
            part.push_str("\n\n");
            part.push_str(comment);
        }
        parts.push(part);
    }
    let text = text.trim();
    if !text.is_empty() {
        if !parts.is_empty() {
            parts.push("---".to_string());
        }
        parts.push(text.to_string());
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::{PendingQuote, compose_prompt};

    fn quote(text: &str, comment: &str) -> PendingQuote {
        PendingQuote {
            id: 0,
            text: text.into(),
            comment: comment.into(),
        }
    }

    #[test]
    fn typed_text_with_a_plain_and_a_commented_quote() {
        let quotes = [
            quote("Use SQLite?", "No, Postgres"),
            quote("Step 2\nStep 3", ""),
        ];
        assert_eq!(
            compose_prompt("See below", &quotes),
            "> Use SQLite?\n\nNo, Postgres\n\n> Step 2\n> Step 3\n\n---\n\nSee below"
        );
    }

    #[test]
    fn send_only_quotes() {
        assert_eq!(
            compose_prompt("", &[quote("Why?", "Explain")]),
            "> Why?\n\nExplain"
        );
    }

    #[test]
    fn no_quotes_no_rule() {
        assert_eq!(compose_prompt(" Hi \n", &[]), "Hi");
    }

    #[test]
    fn an_empty_line_in_a_quote_keeps_the_quote_open() {
        assert_eq!(
            compose_prompt("", &[quote("One\n\nTwo", "")]),
            "> One\n>\n> Two"
        );
    }

    #[test]
    fn a_blank_comment_is_no_comment() {
        assert_eq!(
            compose_prompt("  Hi \n", &[quote("A", "  \n ")]),
            "> A\n\n---\n\nHi"
        );
    }
}
