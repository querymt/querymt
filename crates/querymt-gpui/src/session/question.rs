//! The `question` tool: the agent asks the user structured questions and
//! waits. Its arguments hold the questions (header, text, options with
//! descriptions, single or multiple choice); its result is
//! `{"answers": [{"question", "answers": [...]}]}` (`question.rs` in
//! `agent-services`), an answer being an option's label or text the user
//! typed instead. A decline or cancel fails the call with "User declined
//! question" / "User cancelled question". Read once here: the questions in
//! `ArgsView::of`, the outcome in `ResultView::of`. UI-free.

use serde_json::Value;

/// The tool's name.
pub const TOOL: &str = "question";

/// One option of a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub description: Option<String>,
}

/// One question as the agent asked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub header: String,
    pub text: String,
    pub options: Vec<Choice>,
    pub multiple: bool,
}

/// The questions of a call's arguments; empty when they are not the
/// `question` tool's shape.
pub fn questions(input: &Value) -> Vec<Question> {
    let Some(items) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    items
        .iter()
        .filter(|q| q.get("question").is_some_and(Value::is_string))
        .map(|q| Question {
            header: text(q, "header"),
            text: text(q, "question"),
            options: q
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|o| {
                    let label = o.get("label")?.as_str()?.trim().to_owned();
                    let description = o
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|d| !d.is_empty())
                        .map(str::to_owned);
                    Some(Choice { label, description })
                })
                .collect(),
            multiple: q.get("multiple").and_then(Value::as_bool).unwrap_or(false),
        })
        .collect()
}

/// How the questions ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswersView {
    /// Per question of the result, in order: its text and the answers.
    Answered(Vec<(String, Vec<String>)>),
    Declined,
    Cancelled,
}

impl AnswersView {
    /// The result text, `None` when it is neither the answers nor a decline
    /// or cancel (the generic card shows it).
    pub fn parse(text: &str, failed: bool) -> Option<Self> {
        if failed || !text.trim_start().starts_with('{') {
            let lower = text.to_lowercase();
            return if lower.contains("user declined question") {
                Some(Self::Declined)
            } else if lower.contains("user cancelled question") {
                Some(Self::Cancelled)
            } else {
                None
            };
        }
        let value: Value = serde_json::from_str(text.trim()).ok()?;
        let answers = value
            .get("answers")?
            .as_array()?
            .iter()
            .map(|a| {
                let question = a
                    .get("question")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let picked = a
                    .get("answers")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                (question, picked)
            })
            .collect();
        Some(Self::Answered(answers))
    }

    /// The answers to `questions`, one list per question: matched by
    /// position when the texts agree, else by text (an empty list for a
    /// question without one).
    pub fn per_question(&self, questions: &[Question]) -> Vec<Vec<String>> {
        let Self::Answered(answers) = self else {
            return vec![Vec::new(); questions.len()];
        };
        questions
            .iter()
            .enumerate()
            .map(|(ix, q)| {
                answers
                    .get(ix)
                    .filter(|(text, _)| text.trim() == q.text)
                    .or_else(|| answers.iter().find(|(text, _)| text.trim() == q.text))
                    .or_else(|| answers.get(ix).filter(|_| answers.len() == questions.len()))
                    .map(|(_, picked)| picked.clone())
                    .unwrap_or_default()
            })
            .collect()
    }
}

/// `answer` is text the user typed, not one of `question`'s options.
pub fn is_typed(question: &Question, answer: &str) -> bool {
    !question.options.iter().any(|o| o.label == answer)
}

/// What the row says: each question's header (or a short question) and its
/// answers, `Header: A, B · Header: "typed"`; without answers, the headers.
pub fn row_summary(questions: &[Question], answers: Option<&AnswersView>) -> String {
    let name = |q: &Question| {
        if q.header.is_empty() {
            q.text.clone()
        } else {
            q.header.clone()
        }
    };
    let per = answers.map(|a| a.per_question(questions));
    questions
        .iter()
        .enumerate()
        .map(|(ix, q)| {
            let picked = per
                .as_ref()
                .and_then(|p| p.get(ix))
                .filter(|p| !p.is_empty());
            match picked {
                Some(picked) => {
                    let shown: Vec<String> = picked
                        .iter()
                        .map(|a| {
                            if is_typed(q, a) {
                                format!("\"{a}\"")
                            } else {
                                a.clone()
                            }
                        })
                        .collect();
                    format!("{}: {}", name(q), shown.join(", "))
                }
                None => name(q),
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn asked() -> Vec<Question> {
        questions(&json!({ "questions": [
            { "header": "Deploy", "question": "Ship to staging first?", "options": [
                { "label": "Staging", "description": "Run it there for a day." },
                { "label": "Production", "description": "Go straight to users." } ] },
            { "header": "Notify", "question": "Who should hear about it?", "multiple": true,
              "options": [ { "label": "Email", "description": "" }, { "label": "Chat" } ] }
        ]}))
    }

    #[test]
    fn questions_keep_their_options_and_choice_kind() {
        let q = asked();
        assert_eq!(q.len(), 2);
        assert_eq!(
            q[0].options[0].description.as_deref(),
            Some("Run it there for a day.")
        );
        assert_eq!(
            q[1].options[0].description, None,
            "empty descriptions are dropped"
        );
        assert!(!q[0].multiple && q[1].multiple);
        assert!(questions(&json!({ "path": "a.rs" })).is_empty());
    }

    #[test]
    fn answers_match_their_questions_and_typed_ones_are_quoted() {
        let q = asked();
        let text = json!({ "answers": [
            { "question": "Ship to staging first?", "answers": ["only after the demo"] },
            { "question": "Who should hear about it?", "answers": ["Email", "Chat"] }
        ]})
        .to_string();
        let view = AnswersView::parse(&text, false).expect("answers");
        assert_eq!(
            view.per_question(&q),
            [
                vec!["only after the demo".to_owned()],
                vec!["Email".into(), "Chat".into()]
            ]
        );
        assert_eq!(
            row_summary(&q, Some(&view)),
            "Deploy: \"only after the demo\" · Notify: Email, Chat"
        );
        assert!(is_typed(&q[0], "only after the demo") && !is_typed(&q[0], "Staging"));
    }

    #[test]
    fn a_decline_or_cancel_is_not_an_error() {
        let declined =
            AnswersView::parse("Error: Provider error: User declined question", true).unwrap();
        assert_eq!(declined, AnswersView::Declined);
        assert_eq!(
            AnswersView::parse("Error: Provider error: User cancelled question", true),
            Some(AnswersView::Cancelled)
        );
        assert_eq!(AnswersView::parse("Error: boom", true), None);
        assert_eq!(row_summary(&asked(), Some(&declined)), "Deploy · Notify");
        assert_eq!(
            declined.per_question(&asked()),
            [Vec::<String>::new(), Vec::new()]
        );
    }
}
