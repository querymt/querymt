//! Agent-specific implementation of ToolContext

use async_trait::async_trait;
use serde_json::json;
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::event_sink::EventSink;
use crate::knowledge::{KnowledgeStore, ScopePolicy};
use crate::tools::context::{Question, ToolContext, ToolError};
use querymt_agent_core::elicitation::{ElicitationAction, ElicitationResponse};

/// `source` of the question forms built-in tools send.
pub const QUESTION_SOURCE: &str = "builtin:question";

/// A request to elicit information from the user, sent from tool context to the agent
pub struct ElicitationRequest {
    pub elicitation_id: String,
    pub message: String,
    pub requested_schema: serde_json::Value,
    pub source: String,
    pub response_tx: oneshot::Sender<ElicitationResponse>,
}

fn question_option_schema(label: &str, description: &str) -> serde_json::Value {
    json!({
        "const": label,
        "title": label,
        "_meta": {
            "querymt": {
                "description": description
            }
        }
    })
}

/// Content key of the question at `index` in a question form: `q0`, `q1`, …
pub fn question_key(index: usize) -> String {
    format!("q{index}")
}

/// Schema property of one question: a single choice (`string` with `oneOf`)
/// or a multiple choice (`array` with `items.anyOf`), titled by its header.
fn question_property(question: &Question) -> serde_json::Value {
    let choices: Vec<serde_json::Value> = question
        .options
        .iter()
        .map(|option| question_option_schema(&option.label, &option.description))
        .collect();
    if question.multiple {
        json!({
            "type": "array",
            "title": question.header,
            "description": question.question,
            "items": { "anyOf": choices }
        })
    } else {
        json!({
            "type": "string",
            "title": question.header,
            "description": question.question,
            "oneOf": choices
        })
    }
}

/// Requested schema of a question form: one required property per question,
/// keyed by [`question_key`], in the order of `questions`.
fn questions_schema(questions: &[Question]) -> serde_json::Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::with_capacity(questions.len());
    for (index, question) in questions.iter().enumerate() {
        let key = question_key(index);
        properties.insert(key.clone(), question_property(question));
        required.push(serde_json::Value::String(key));
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required
    })
}

/// Message of a question form: the question itself when there is one; each
/// question's text is in its property's `description` otherwise.
fn questions_message(questions: &[Question]) -> String {
    match questions {
        [only] => only.question.clone(),
        _ => format!("Please answer {} questions.", questions.len()),
    }
}

/// The answers of an accepted question form, one list of labels per question
/// in order. Each answer is a string or an array of strings.
fn answers_from_content(
    content: &serde_json::Value,
    count: usize,
) -> Result<Vec<Vec<String>>, ToolError> {
    (0..count)
        .map(|index| match content.get(question_key(index)) {
            Some(serde_json::Value::Array(items)) => Ok(items
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()),
            Some(serde_json::Value::String(answer)) => Ok(vec![answer.clone()]),
            _ => Err(ToolError::ProviderError(format!(
                "Invalid elicitation response format: no answer for question {}",
                index + 1
            ))),
        })
        .collect()
}

/// Implementation of ToolContext that provides access to agent services
pub struct AgentToolContext {
    session_id: String,
    cwd: Option<PathBuf>,
    elicitation_tx: Option<mpsc::Sender<ElicitationRequest>>,
    cancellation_token: CancellationToken,
    workspace_query_bridge: Option<Arc<dyn crate::workspace_query::WorkspaceQueryBridge>>,
    knowledge_store: Option<Arc<dyn KnowledgeStore>>,
    scope_policy: Arc<dyn ScopePolicy>,
    event_sink: Option<Arc<EventSink>>,
    task_service: Option<crate::session::TaskService>,
    mutation_gate: Option<Arc<crate::worktree::gate::CheckoutMutationGate>>,
    workspace_service: Option<Arc<crate::worktree::WorkspaceService>>,
    owner_host: Option<Arc<dyn crate::worktree::OwnerHost>>,
    session_store: Option<Arc<dyn crate::session::store::SessionStore>>,
    todo_store: Option<Arc<crate::tools::builtins::todo::TodoStore>>,
    repository_knowledge: Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>>,
    tool_call_id: Option<String>,
}

impl AgentToolContext {
    pub fn new(
        session_id: String,
        cwd: Option<PathBuf>,
        elicitation_tx: Option<mpsc::Sender<ElicitationRequest>>,
    ) -> Self {
        Self {
            session_id,
            cwd,
            elicitation_tx,
            cancellation_token: CancellationToken::new(),
            workspace_query_bridge: None,
            knowledge_store: None,
            scope_policy: Arc::new(crate::knowledge::PermissiveScopePolicy),
            event_sink: None,
            task_service: None,
            mutation_gate: None,
            workspace_service: None,
            owner_host: None,
            session_store: None,
            todo_store: None,
            repository_knowledge: None,
            tool_call_id: None,
        }
    }

    /// Attach the agent's per-session todo store.
    pub fn with_todo_store(mut self, store: Arc<crate::tools::builtins::todo::TodoStore>) -> Self {
        self.todo_store = Some(store);
        self
    }

    /// Attach repository knowledge (only when the host enabled it).
    pub fn with_repository_knowledge(
        mut self,
        registry: Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>>,
    ) -> Self {
        self.repository_knowledge = registry;
        self
    }

    /// Record the tool call this context serves.
    pub fn with_tool_call_id(mut self, id: impl Into<String>) -> Self {
        self.tool_call_id = Some(id.into());
        self
    }

    /// Attach the managed worktree workspace service (when configured).
    pub fn with_workspace_service(
        mut self,
        service: Option<Arc<crate::worktree::WorkspaceService>>,
    ) -> Self {
        self.workspace_service = service;
        self
    }

    /// Attach the session layer worktree operations act through.
    pub fn with_owner_host(mut self, host: Option<Arc<dyn crate::worktree::OwnerHost>>) -> Self {
        self.owner_host = host;
        self
    }

    /// Attach the durable session store.
    pub fn with_session_store(
        mut self,
        store: Arc<dyn crate::session::store::SessionStore>,
    ) -> Self {
        self.session_store = Some(store);
        self
    }

    /// Create a context with an explicit cancellation token.
    pub fn with_cancellation_token(mut self, token: CancellationToken) -> Self {
        self.cancellation_token = token;
        self
    }

    /// Set the workspace query bridge for language intelligence queries.
    ///
    /// When set, the `language_query` tool can access VS Code's language APIs
    /// (diagnostics, references, definitions, etc.) through this bridge.
    pub fn with_workspace_query_bridge(
        mut self,
        bridge: Arc<dyn crate::workspace_query::WorkspaceQueryBridge>,
    ) -> Self {
        self.workspace_query_bridge = Some(bridge);
        self
    }

    /// Attach a knowledge store to this context.
    pub fn with_knowledge_store(&mut self, knowledge_store: Arc<dyn KnowledgeStore>) {
        self.knowledge_store = Some(knowledge_store);
    }

    /// Set the scope policy for knowledge tools.
    pub fn with_scope_policy(&mut self, policy: Arc<dyn ScopePolicy>) {
        self.scope_policy = policy;
    }

    /// Attach an event sink so tools can emit agent events.
    pub fn with_event_sink(&mut self, sink: Arc<EventSink>) {
        self.event_sink = Some(sink);
    }

    pub fn with_task_service(mut self, service: crate::session::TaskService) -> Self {
        self.task_service = Some(service);
        self
    }

    /// Attach the checkout-scoped cooperative mutation gate for this
    /// session's workspace. Mutating built-ins then serialize their file
    /// writes with baseline capture and undo/redo.
    pub fn with_mutation_gate(
        mut self,
        gate: Arc<crate::worktree::gate::CheckoutMutationGate>,
    ) -> Self {
        self.mutation_gate = Some(gate);
        self
    }

    /// Create a basic context for testing or simple operations
    pub fn basic(session_id: String, cwd: Option<PathBuf>) -> Self {
        Self::new(session_id, cwd, None)
    }
}

#[async_trait]
impl ToolContext for AgentToolContext {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    fn tool_call_id(&self) -> Option<&str> {
        self.tool_call_id.as_deref()
    }

    fn session_public_id(&self) -> Option<String> {
        Some(self.session_id.clone())
    }

    fn task_service(&self) -> Option<crate::session::TaskService> {
        self.task_service.clone()
    }

    fn knowledge_store(&self) -> Option<Arc<dyn KnowledgeStore>> {
        self.knowledge_store.clone()
    }

    fn todo_store(&self) -> Option<Arc<crate::tools::builtins::todo::TodoStore>> {
        self.todo_store.clone()
    }

    fn scope_policy(&self) -> Arc<dyn ScopePolicy> {
        self.scope_policy.clone()
    }

    fn emit_event(&self, kind: querymt_agent_core::events::AgentEventKind) {
        if let Some(ref sink) = self.event_sink {
            sink.session_stream(&self.session_id).emit(kind);
        }
    }

    async fn record_progress(
        &self,
        _kind: &str,
        _content: String,
        _metadata: Option<serde_json::Value>,
    ) -> Result<String, ToolError> {
        Ok(format!("progress_{}", uuid::Uuid::new_v4()))
    }

    async fn ask_questions(
        &self,
        form_id: &str,
        questions: &[Question],
    ) -> Result<Vec<Vec<String>>, ToolError> {
        let Some(tx) = &self.elicitation_tx else {
            return Err(crate::tools::tool_context::no_question_channel());
        };
        if questions.is_empty() {
            return Ok(Vec::new());
        }

        // All questions go out as one form, so the user sees (and can revise)
        // every answer before any of them reaches the agent.
        let (response_tx, response_rx) = oneshot::channel();
        let request = ElicitationRequest {
            elicitation_id: form_id.to_string(),
            message: questions_message(questions),
            requested_schema: questions_schema(questions),
            source: QUESTION_SOURCE.to_string(),
            response_tx,
        };

        tx.send(request)
            .await
            .map_err(|_| ToolError::Other(anyhow::anyhow!("Elicitation channel closed")))?;

        let response = response_rx.await.map_err(|_| {
            ToolError::Other(anyhow::anyhow!("Elicitation response channel dropped"))
        })?;

        match response.action {
            ElicitationAction::Accept => match response.content {
                Some(content) => answers_from_content(&content, questions.len()),
                None => Err(ToolError::ProviderError(
                    "No content in accepted elicitation response".into(),
                )),
            },
            ElicitationAction::Decline => {
                Err(ToolError::ProviderError("User declined question".into()))
            }
            ElicitationAction::Cancel => {
                Err(ToolError::ProviderError("User cancelled question".into()))
            }
        }
    }

    fn workspace_query_bridge(&self) -> Option<&dyn crate::workspace_query::WorkspaceQueryBridge> {
        self.workspace_query_bridge.as_deref()
    }

    fn cancellation_token(&self) -> CancellationToken {
        self.cancellation_token.clone()
    }

    fn checkout_mutation_gate(&self) -> Option<Arc<crate::worktree::gate::CheckoutMutationGate>> {
        self.mutation_gate.clone()
    }

    fn workspace_service(&self) -> Option<Arc<crate::worktree::WorkspaceService>> {
        self.workspace_service.clone()
    }

    fn owner_host(&self) -> Option<Arc<dyn crate::worktree::OwnerHost>> {
        self.owner_host.clone()
    }

    fn session_store(&self) -> Option<Arc<dyn crate::session::store::SessionStore>> {
        self.session_store.clone()
    }

    fn repository_knowledge(
        &self,
    ) -> Option<Arc<crate::knowledge::repository::RepositoryKnowledgeRegistry>> {
        self.repository_knowledge.clone()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::context::QuestionOption;
    use tempfile::TempDir;

    #[test]
    fn test_path_resolution() {
        let temp_dir = TempDir::new().unwrap();
        let context = AgentToolContext::basic(
            "test_session".to_string(),
            Some(temp_dir.path().to_path_buf()),
        );

        // Test relative path resolution
        let resolved = context.resolve_path("test.txt").unwrap();
        assert_eq!(resolved, temp_dir.path().join("test.txt"));

        // Test absolute path passthrough
        let abs_path = "/absolute/path.txt";
        let resolved = context.resolve_path(abs_path).unwrap();
        assert_eq!(resolved, PathBuf::from(abs_path));
    }

    #[test]
    fn tilde_path_arguments_resolve_against_the_home_directory() {
        let temp_dir = TempDir::new().unwrap();
        let context = AgentToolContext::basic(
            "test_session".to_string(),
            Some(temp_dir.path().to_path_buf()),
        );

        let Some(home) = dirs::home_dir() else {
            let error = context.resolve_path_arg("path", "~/data").unwrap_err();
            assert!(error.to_string().contains("path"), "{error}");
            return;
        };
        assert_eq!(
            context.resolve_path("~/.local/share").unwrap(),
            home.join(".local/share")
        );
        assert_eq!(context.resolve_path("~").unwrap(), home);
        // `resolve_path_arg` gives the same result and names the argument on failure.
        assert_eq!(
            context.resolve_path_arg("root", "~/src").unwrap(),
            home.join("src")
        );
    }

    #[test]
    fn tilde_with_a_user_name_or_inside_a_path_is_resolved_against_the_cwd() {
        let temp_dir = TempDir::new().unwrap();
        let cwd = temp_dir.path().to_path_buf();
        let context = AgentToolContext::basic("test_session".to_string(), Some(cwd.clone()));

        assert_eq!(
            context.resolve_path("~alice/notes.md").unwrap(),
            cwd.join("~alice/notes.md")
        );
        assert_eq!(
            context.resolve_path("backup/~old/notes.md").unwrap(),
            cwd.join("backup/~old/notes.md")
        );
    }

    #[test]
    fn tilde_needs_no_working_directory() {
        let context = AgentToolContext::basic("test_session".to_string(), None);
        if let Some(home) = dirs::home_dir() {
            assert_eq!(context.resolve_path("~/x").unwrap(), home.join("x"));
        }
    }

    #[test]
    fn test_path_resolution_without_cwd() {
        let context = AgentToolContext::basic("test_session".to_string(), None);

        // Test that relative path fails without cwd
        let result = context.resolve_path("test.txt");
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("no working directory")
        );

        // Test that absolute path still works
        let abs_path = "/absolute/path.txt";
        let resolved = context.resolve_path(abs_path).unwrap();
        assert_eq!(resolved, PathBuf::from(abs_path));
    }

    #[test]
    fn test_session_id() {
        let context =
            AgentToolContext::basic("test_session_123".to_string(), Some(PathBuf::from("/tmp")));

        assert_eq!(context.session_id(), "test_session_123");
    }

    #[test]
    fn test_cwd() {
        let cwd = PathBuf::from("/workspace");
        let context = AgentToolContext::basic("session".to_string(), Some(cwd.clone()));

        assert_eq!(context.cwd(), Some(cwd.as_path()));
    }

    #[test]
    fn test_cwd_none() {
        let context = AgentToolContext::basic("session".to_string(), None);

        assert_eq!(context.cwd(), None);
    }

    #[test]
    fn question_schema_uses_labels_as_titles_and_preserves_descriptions() {
        let schema = questions_schema(&[Question::new(
            "Choose a deployment target",
            "Target",
            vec![QuestionOption::new(
                "Production",
                "Deploy to the customer-facing environment",
            )],
            false,
        )]);

        let option = &schema["properties"]["q0"]["oneOf"][0];
        assert_eq!(option["const"], "Production");
        assert_eq!(option["title"], "Production");
        assert_eq!(
            option["_meta"]["querymt"]["description"],
            "Deploy to the customer-facing environment"
        );
        serde_json::from_value::<querymt_agent_core::protocol::ElicitationSchema>(schema)
            .expect("question schema should be valid ACP elicitation schema");
    }

    #[test]
    fn multi_select_question_schema_uses_titled_any_of_options() {
        let schema = questions_schema(&[Question::new(
            "Choose environments",
            "Environments",
            vec![
                QuestionOption::new("Staging", "Internal validation"),
                QuestionOption::new("Production", "Customer traffic"),
            ],
            true,
        )]);

        let selection = &schema["properties"]["q0"];
        assert_eq!(selection["type"], "array");
        assert_eq!(selection["items"]["anyOf"][1]["const"], "Production");
        assert_eq!(selection["items"]["anyOf"][1]["title"], "Production");
        assert_eq!(
            selection["items"]["anyOf"][1]["_meta"]["querymt"]["description"],
            "Customer traffic"
        );
        serde_json::from_value::<querymt_agent_core::protocol::ElicitationSchema>(schema)
            .expect("multi-select schema should be valid ACP elicitation schema");
    }

    #[test]
    fn several_questions_make_one_schema_with_ordered_required_properties() {
        let questions: Vec<Question> = ["First", "Second", "Third"]
            .iter()
            .enumerate()
            .map(|(ix, header)| {
                Question::new(
                    format!("Question {ix}?"),
                    *header,
                    vec![QuestionOption::new("A", "a")],
                    ix == 1,
                )
            })
            .collect();
        let schema = questions_schema(&questions);
        let keys: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["q0", "q1", "q2"]);
        assert_eq!(schema["required"], json!(["q0", "q1", "q2"]));
        assert_eq!(schema["properties"]["q1"]["type"], "array");
        assert_eq!(schema["properties"]["q2"]["title"], "Third");
        assert_eq!(schema["properties"]["q2"]["description"], "Question 2?");
        assert_eq!(questions_message(&questions), "Please answer 3 questions.");
        assert_eq!(questions_message(&questions[..1]), "Question 0?");
        serde_json::from_value::<querymt_agent_core::protocol::ElicitationSchema>(schema)
            .expect("question form should be valid ACP elicitation schema");
    }

    #[test]
    fn answers_are_read_per_question_and_a_missing_one_is_an_error() {
        let content = json!({"q0": "A", "q1": ["B", "C"], "q2": "typed"});
        assert_eq!(
            answers_from_content(&content, 3).unwrap(),
            vec![vec!["A"], vec!["B", "C"], vec!["typed"]]
        );
        let error = answers_from_content(&json!({"q0": "A"}), 2).unwrap_err();
        assert!(error.to_string().contains("question 2"), "{error}");
    }

    #[tokio::test]
    async fn asking_without_a_channel_fails_clearly() {
        let context = AgentToolContext::basic("session".to_string(), None);
        let question = Question::new("Which?", "Pick", vec![QuestionOption::new("A", "a")], false);
        let error = context
            .ask_questions("form", &[question])
            .await
            .unwrap_err();
        assert!(matches!(error, ToolError::SessionError(_)), "{error:?}");
        assert!(
            error.to_string().contains("no channel for questions"),
            "{error}"
        );
    }
}
