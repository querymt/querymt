//! Quotes of agent replies waiting to go with the next prompt (change
//! `add-message-quotes`, design D1): each is sent as a Markdown blockquote,
//! followed by its comment, after the typed text.

/// A selection of an agent reply the user quoted, with their comment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PendingQuote {
    pub(crate) id: u64,
    pub(crate) text: String,
    /// As typed; trimmed when sent, and a blank one is no comment.
    pub(crate) comment: String,
}

/// The prompt text: the trimmed typed `text`, then each quote in order, its
/// lines prefixed with `> ` (an empty line with `>`), then its trimmed
/// comment after a blank line; parts are separated by one blank line.
pub(crate) fn compose_prompt(text: &str, quotes: &[PendingQuote]) -> String {
    let mut parts = Vec::new();
    let text = text.trim();
    if !text.is_empty() {
        parts.push(text.to_string());
    }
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
            "See below\n\n> Use SQLite?\n\nNo, Postgres\n\n> Step 2\n> Step 3"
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
            "Hi\n\n> A"
        );
    }
}
