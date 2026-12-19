//! Write file tool implementation using ToolContext

use async_trait::async_trait;
use querymt::chat::{FunctionTool, Tool, ToolResultPart};
use serde_json::{Value, json};

use crate::tools::{
    AfterCallCx, AfterCallError, CapabilityRequirement, FileAccess, Tool as ToolTrait, ToolContext,
    ToolError, WaitTicket, single_path_write_access,
};

pub struct WriteFileTool;

impl Default for WriteFileTool {
    fn default() -> Self {
        Self::new()
    }
}

impl WriteFileTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ToolTrait for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn definition(&self) -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: self.name().to_string(),
                description: "Write content to a file, creating parent directories if needed."
                    .to_string(),
                parameters: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "File path to write."
                        },
                        "content": {
                            "type": "string",
                            "description": "Content to write."
                        },
                        "create_dirs": {
                            "type": "boolean",
                            "description": "Create parent directories if missing.",
                            "default": true
                        }
                    },
                    "required": ["path", "content"]
                }),
                strict: None,
            },
        }
    }

    fn required_capabilities(&self) -> &'static [CapabilityRequirement] {
        &[CapabilityRequirement::Filesystem]
    }

    fn file_access(&self, args: &Value, cwd: Option<&std::path::Path>) -> FileAccess {
        single_path_write_access(args, "path", cwd)
    }

    /// Records the written file as an artifact of the session. A failed
    /// record is not an error of the call.
    async fn after_call(
        &self,
        cx: &mut dyn AfterCallCx,
    ) -> Result<Option<WaitTicket>, AfterCallError> {
        let path = cx
            .stored_args()
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Ok(artifact) = cx
            .records()
            .record_artifact(
                "file".to_string(),
                None,
                path,
                Some(format!("Produced by {}", self.name())),
            )
            .await
        {
            cx.emit(querymt_agent_core::events::AgentEventKind::ArtifactRecorded { artifact })
                .await;
        }
        Ok(None)
    }

    async fn call(
        &self,
        args: Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        let path_arg = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidRequest("path is required".to_string()))?;

        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidRequest("content is required".to_string()))?;

        let create_dirs = args
            .get("create_dirs")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let path = context.resolve_path_arg("path", path_arg)?;

        // Mutating phase runs under the checkout mutation gate when the
        // session has one (see `run_under_mutation_gate`).
        crate::tools::run_under_mutation_gate(context, async {
            if create_dirs && let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| ToolError::ProviderError(format!("mkdir failed: {}", e)))?;
            }

            tokio::fs::write(&path, content)
                .await
                .map_err(|e| ToolError::ProviderError(format!("write failed: {}", e)))?;

            let result = json!({
                "path": path.display().to_string(),
                "bytes": content.len()
            });

            serde_json::to_string(&result)
                .map(|s| vec![ToolResultPart::text(s)])
                .map_err(|e| ToolError::ProviderError(format!("serialize failed: {}", e)))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_text_block(blocks: Vec<querymt::chat::ToolResultPart>) -> String {
        blocks
            .into_iter()
            .find_map(|b| match b {
                querymt::chat::ToolResultPart::Text { text } => Some(text),
                _ => None,
            })
            .unwrap_or_default()
    }
    use crate::tools::AgentToolContext;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn file_access_writes_normalised_path() {
        let temp_dir = TempDir::new().unwrap();
        let root = dunce::canonicalize(temp_dir.path()).unwrap();
        let tool = WriteFileTool::new();

        // Target does not exist yet and its parent directory does not either.
        let access = tool.file_access(&json!({"path": "new/dir/a.md"}), Some(&root));

        assert_eq!(access, FileAccess::writes([root.join("new/dir/a.md")]));
    }

    #[test]
    fn file_access_is_none_for_invalid_args() {
        let tool = WriteFileTool::new();
        let cwd = std::env::temp_dir();

        assert_eq!(tool.file_access(&json!({}), Some(&cwd)), FileAccess::None);
        assert_eq!(
            tool.file_access(&json!({"path": ["a.md"]}), Some(&cwd)),
            FileAccess::None
        );
    }

    #[tokio::test]
    async fn test_write_file() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let tool = WriteFileTool::new();

        let path = "test.txt";
        let content = "Hello, world!";
        let args = json!({
            "path": path,
            "content": content
        });

        let result = first_text_block(tool.call(args, &context).await.unwrap());
        let parsed: Value = serde_json::from_str(&result).unwrap();

        assert_eq!(parsed["bytes"], content.len());

        let written_content = fs::read_to_string(temp_dir.path().join(path)).unwrap();
        assert_eq!(written_content, content);
    }

    #[tokio::test]
    async fn test_write_file_create_dirs() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let tool = WriteFileTool::new();

        let path = "subdir/test.txt";
        let content = "Hello in subdir!";
        let args = json!({
            "path": path,
            "content": content
        });

        let result = first_text_block(tool.call(args, &context).await.unwrap());
        let parsed: Value = serde_json::from_str(&result).unwrap();

        assert_eq!(parsed["bytes"], content.len());

        let written_content = fs::read_to_string(temp_dir.path().join(path)).unwrap();
        assert_eq!(written_content, content);
    }
}
