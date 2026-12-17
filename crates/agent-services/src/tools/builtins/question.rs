//! Question tool for asking users structured questions

use async_trait::async_trait;
use querymt::chat::{FunctionTool, Tool as ChatTool, ToolResultPart};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tools::{Question, Tool, ToolContext, ToolError, ToolExecutionClass};

pub use crate::tools::context::QuestionOption;

#[derive(Debug, Serialize, Deserialize)]
struct QuestionAnswer {
    question: String,
    answers: Vec<String>,
}

/// Longest header shown to the user, in Unicode scalar values.
const MAX_HEADER_CHARS: usize = 12;

/// Shorten `header` to its first [`MAX_HEADER_CHARS`] Unicode scalar values.
///
/// Cuts on scalar boundaries, so the result is always valid UTF-8. Applies to
/// the header only; no other argument is truncated.
fn truncate_header(header: &str) -> &str {
    match header.char_indices().nth(MAX_HEADER_CHARS) {
        Some((end, _)) => &header[..end],
        None => header,
    }
}

/// Question tool for interactive Q&A with users
pub struct QuestionTool;

impl QuestionTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for QuestionTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for QuestionTool {
    fn name(&self) -> &str {
        "question"
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn definition(&self) -> ChatTool {
        ChatTool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: self.name().to_string(),
                description: "Ask the user one or more structured questions and wait for answers. This tool blocks until the user responds. Use this when you need to gather user preferences, requirements, or decisions during execution. The user is not limited to the listed options: they may reply with free-form text instead of picking a choice."
                    .to_string(),
                parameters: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "questions": {
                            "type": "array",
                            "description": "Questions to ask the user",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "question": {
                                        "type": "string",
                                        "description": "The complete question to ask"
                                    },
                                    "header": {
                                        "type": "string",
                                        "description": "Short header label (keep it concise: at most 12 characters; longer values are shortened)"
                                    },
                                    "options": {
                                        "type": "array",
                                        "description": "Available choices",
                                        "items": {
                                            "type": "object",
                                            "additionalProperties": false,
                                            "properties": {
                                                "label": {
                                                    "type": "string",
                                                    "description": "Display text (1-5 words, concise)"
                                                },
                                                "description": {
                                                    "type": "string",
                                                    "description": "Explanation of this choice"
                                                }
                                            },
                                            "required": ["label", "description"]
                                        }
                                    },
                                    "multiple": {
                                        "type": "boolean",
                                        "description": "Allow selecting multiple choices (default false)",
                                        "default": false
                                    }
                                },
                                "required": ["question", "header", "options"]
                            }
                        }
                    },
                    "required": ["questions"]
                }),
                strict: None,
            },
        }
    }

    fn execution_class(&self) -> ToolExecutionClass {
        ToolExecutionClass::ClarificationBoundary
    }

    async fn call(
        &self,
        args: Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        let questions_val = args
            .get("questions")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolError::InvalidRequest("questions array is required".to_string()))?;

        let mut questions: Vec<Question> = questions_val
            .iter()
            .map(Question::deserialize)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| ToolError::InvalidRequest(format!("Invalid question format: {}", e)))?;
        for question in &mut questions {
            let len = truncate_header(&question.header).len();
            question.header.truncate(len);
        }

        // One form for all questions: the user answers (and may revise) every
        // question before any answer reaches the agent.
        let form_id = format!("question_{}", uuid::Uuid::new_v4());
        let answers = context.ask_questions(&form_id, &questions).await?;
        if answers.len() != questions.len() {
            return Err(ToolError::ProviderError(format!(
                "Invalid elicitation response: {} answers for {} questions",
                answers.len(),
                questions.len()
            )));
        }

        let all_answers: Vec<QuestionAnswer> = questions
            .into_iter()
            .zip(answers)
            .map(|(question, answers)| QuestionAnswer {
                question: question.question,
                answers,
            })
            .collect();

        let result = json!({
            "answers": all_answers,
        });

        serde_json::to_string_pretty(&result)
            .map(|s| vec![ToolResultPart::text(s)])
            .map_err(|e| ToolError::ProviderError(format!("Failed to serialize result: {}", e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::AgentToolContext;
    use querymt_agent_core::elicitation::{ElicitationAction, ElicitationResponse};
    use tokio::sync::mpsc;

    /// What the user was shown: the requests' message, schema and source.
    #[derive(Debug, Clone)]
    struct Shown {
        message: String,
        schema: Value,
        source: String,
    }

    /// Run the tool against a context that answers every elicitation with
    /// `answer`, returning the tool result and every request it sent.
    async fn run_with(
        args: Value,
        answer: ElicitationResponse,
    ) -> (Result<Vec<ToolResultPart>, ToolError>, Vec<Shown>) {
        let (tx, mut rx) = mpsc::channel(4);
        let context = AgentToolContext::new("test".to_string(), None, Some(tx));
        let responder = tokio::spawn(async move {
            let mut shown = Vec::new();
            while let Some(request) = rx.recv().await {
                shown.push(Shown {
                    message: request.message.clone(),
                    schema: request.requested_schema.clone(),
                    source: request.source.clone(),
                });
                let _ = request.response_tx.send(answer.clone());
            }
            shown
        });
        let result = QuestionTool::new().call(args, &context).await;
        drop(context);
        (result, responder.await.unwrap())
    }

    fn accept(content: Value) -> ElicitationResponse {
        ElicitationResponse {
            action: ElicitationAction::Accept,
            content: Some(content),
        }
    }

    fn result_json(result: Result<Vec<ToolResultPart>, ToolError>) -> Value {
        let parts = result.expect("tool succeeds");
        let text = match &parts[..] {
            [ToolResultPart::Text { text, .. }] => text.clone(),
            other => panic!("expected one text part, got {other:?}"),
        };
        serde_json::from_str(&text).unwrap()
    }

    /// Run the tool against a context that answers every elicitation, returning
    /// the headers the user would have been shown.
    async fn shown_headers(args: Value) -> Vec<String> {
        let (result, shown) = run_with(args, accept(json!({"q0": "A"}))).await;
        result.unwrap();
        shown
            .iter()
            .map(|s| {
                s.schema["properties"]["q0"]["title"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    fn question_args(header: &str) -> Value {
        json!({"questions": [{
            "question": "Which one?",
            "header": header,
            "options": [{"label": "A", "description": "first"}],
        }]})
    }

    fn three_questions() -> Value {
        json!({"questions": [
            {
                "question": "Which database?",
                "header": "Database",
                "options": [
                    {"label": "Postgres", "description": "relational"},
                    {"label": "SQLite", "description": "embedded"},
                ],
            },
            {
                "question": "Which targets?",
                "header": "Targets",
                "options": [
                    {"label": "Linux", "description": "l"},
                    {"label": "macOS", "description": "m"},
                    {"label": "Windows", "description": "w"},
                ],
                "multiple": true,
            },
            {
                "question": "Which licence?",
                "header": "Licence",
                "options": [{"label": "MIT", "description": "permissive"}],
            },
        ]})
    }

    #[test]
    fn truncate_header_cuts_on_scalar_boundaries() {
        assert_eq!(truncate_header(""), "");
        assert_eq!(truncate_header("short"), "short");
        assert_eq!(truncate_header("exactly12chr"), "exactly12chr");
        assert_eq!(truncate_header("Deployability"), "Deployabilit");
        // 13 three-byte scalars: cut after the 12th, never inside a character.
        let wide = "日".repeat(13);
        assert_eq!(truncate_header(&wide), "日".repeat(12));
        // Combining marks and emoji count as scalar values, not grapheme clusters.
        let mixed = "e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}";
        assert_eq!(truncate_header(mixed).chars().count(), 12);
    }

    #[test]
    fn schema_accepts_overlong_headers_but_still_requires_a_string() {
        let schema = QuestionTool::new().definition().function.parameters;
        assert!(
            !schema.to_string().contains("maxLength"),
            "header length must not be a validation rule: {schema}"
        );
        let validator = jsonschema::validator_for(&schema).unwrap();
        for header in ["Deployability", &"x".repeat(500), &"日".repeat(13)] {
            assert!(validator.is_valid(&question_args(header)), "{header}");
        }
        let mut bad = question_args("ok");
        bad["questions"][0]["header"] = json!(5);
        assert!(!validator.is_valid(&bad));
    }

    #[tokio::test]
    async fn overlong_ascii_header_is_shortened_before_presentation() {
        let headers = shown_headers(question_args("Deployability")).await;
        assert_eq!(headers, vec!["Deployabilit"]);
    }

    #[tokio::test]
    async fn overlong_multibyte_header_keeps_valid_utf8() {
        let header = "日本語日本語日本語日本語日";
        assert_eq!(header.chars().count(), 13);
        let headers = shown_headers(question_args(header)).await;
        assert_eq!(headers, vec!["日本語日本語日本語日本語"]);
        assert_eq!(headers[0].chars().count(), 12);
    }

    #[tokio::test]
    async fn short_header_and_other_strings_are_untouched() {
        let long_question = "q".repeat(300);
        let args = json!({"questions": [{
            "question": long_question,
            "header": "Short",
            "options": [{"label": "A label that is quite long indeed", "description": "d"}],
        }]});
        let (result, shown) = run_with(args, accept(json!({"q0": "x"}))).await;
        result.unwrap();
        let q0 = &shown[0].schema["properties"]["q0"];
        assert_eq!(shown[0].message.len(), 300);
        assert_eq!(q0["title"], json!("Short"));
        assert_eq!(
            q0["oneOf"][0]["const"],
            json!("A label that is quite long indeed")
        );
    }

    #[tokio::test]
    async fn several_questions_are_asked_as_one_form_with_ordered_properties() {
        let (result, shown) = run_with(
            three_questions(),
            accept(json!({"q0": "SQLite", "q1": ["Linux", "Windows"], "q2": "Apache-2.0"})),
        )
        .await;
        result.unwrap();
        assert_eq!(shown.len(), 1, "one elicitation for all questions");
        let form = &shown[0];
        assert_eq!(form.source, "builtin:question");
        let properties = form.schema["properties"].as_object().unwrap();
        let keys: Vec<&String> = properties.keys().collect();
        assert_eq!(keys, ["q0", "q1", "q2"]);
        assert_eq!(form.schema["required"], json!(["q0", "q1", "q2"]));
        let titles: Vec<&str> = properties
            .values()
            .map(|p| p["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Database", "Targets", "Licence"]);
        assert_eq!(properties["q0"]["type"], "string");
        assert_eq!(properties["q0"]["description"], "Which database?");
        assert_eq!(properties["q0"]["oneOf"][1]["const"], "SQLite");
        assert_eq!(
            properties["q0"]["oneOf"][1]["_meta"]["querymt"]["description"],
            "embedded"
        );
        assert_eq!(properties["q1"]["type"], "array");
        assert_eq!(properties["q1"]["items"]["anyOf"][2]["const"], "Windows");
        assert_eq!(properties["q2"]["oneOf"][0]["const"], "MIT");
    }

    #[tokio::test]
    async fn accepted_answers_map_to_the_result_in_question_order() {
        // Single choice, multiple choice and a typed (custom) answer.
        let (result, _) = run_with(
            three_questions(),
            accept(json!({"q2": "Apache-2.0", "q0": "SQLite", "q1": ["Linux", "Windows"]})),
        )
        .await;
        assert_eq!(
            result_json(result),
            json!({"answers": [
                {"question": "Which database?", "answers": ["SQLite"]},
                {"question": "Which targets?", "answers": ["Linux", "Windows"]},
                {"question": "Which licence?", "answers": ["Apache-2.0"]},
            ]})
        );
    }

    #[tokio::test]
    async fn a_typed_answer_to_a_multiple_choice_question_is_kept() {
        let (result, _) = run_with(
            three_questions(),
            accept(json!({"q0": "Postgres", "q1": ["FreeBSD"], "q2": "MIT"})),
        )
        .await;
        assert_eq!(
            result_json(result)["answers"][1],
            json!({"question": "Which targets?", "answers": ["FreeBSD"]})
        );
    }

    #[tokio::test]
    async fn an_incomplete_accepted_form_is_an_error() {
        let (result, _) = run_with(three_questions(), accept(json!({"q0": "SQLite"}))).await;
        let error = result.unwrap_err();
        assert!(error.to_string().contains("question 2"), "{error}");
    }

    #[tokio::test]
    async fn declining_or_cancelling_the_form_fails_the_tool() {
        for (action, expected) in [
            (ElicitationAction::Decline, "User declined question"),
            (ElicitationAction::Cancel, "User cancelled question"),
        ] {
            let (result, shown) = run_with(
                three_questions(),
                ElicitationResponse {
                    action,
                    content: None,
                },
            )
            .await;
            assert_eq!(shown.len(), 1);
            let error = result.unwrap_err();
            assert!(matches!(error, ToolError::ProviderError(_)), "{error:?}");
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    /// A context that answers every form with one list too few.
    struct ShortAnswers;

    #[async_trait]
    impl ToolContext for ShortAnswers {
        fn session_id(&self) -> &str {
            "test"
        }

        fn cwd(&self) -> Option<&std::path::Path> {
            None
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }

        async fn record_progress(
            &self,
            _kind: &str,
            _content: String,
            _metadata: Option<Value>,
        ) -> Result<String, ToolError> {
            Ok(String::new())
        }

        async fn ask_questions(
            &self,
            _form_id: &str,
            questions: &[Question],
        ) -> Result<Vec<Vec<String>>, ToolError> {
            Ok(vec![
                vec!["A".to_string()];
                questions.len().saturating_sub(1)
            ])
        }
    }

    #[tokio::test]
    async fn too_few_answers_are_an_error_not_a_shorter_result() {
        let error = QuestionTool::new()
            .call(three_questions(), &ShortAnswers)
            .await
            .unwrap_err();
        assert!(matches!(error, ToolError::ProviderError(_)), "{error:?}");
        assert!(
            error.to_string().contains("2 answers for 3 questions"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn without_a_question_channel_the_tool_fails_clearly() {
        let context = AgentToolContext::basic("test".to_string(), None);
        let error = QuestionTool::new()
            .call(three_questions(), &context)
            .await
            .unwrap_err();
        assert!(matches!(error, ToolError::SessionError(_)), "{error:?}");
        assert!(
            error.to_string().contains("no channel for questions"),
            "{error}"
        );
    }
}
