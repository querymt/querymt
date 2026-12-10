//! Read tool implementation using ToolContext

use async_trait::async_trait;
use querymt::chat::{FunctionTool, Tool, ToolResultPart};
use serde_json::{Value, json};

use crate::tools::{
    CapabilityRequirement, FileAccess, Tool as ToolTrait, ToolContext, ToolError, resolve_arg_path,
};

use super::read_shared::{DEFAULT_READ_LIMIT, render_read_output};

pub struct ReadTool;

impl Default for ReadTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ToolTrait for ReadTool {
    fn name(&self) -> &str {
        "read_tool"
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn definition(&self) -> Tool {
        Tool {
            tool_type: "function".to_string(),
            function: FunctionTool {
                name: self.name().to_string(),
                description: "Read a file or directory under the workspace. For text files, returns XML-like output with <path>, <type>, and <content> containing line-numbered lines like 00001| content. Supports numeric offset/limit pagination. For image files (PNG, JPEG, GIF, WebP), returns the image content directly. For other binary files, returns a descriptive error. Directories support non-recursive offset/limit pagination."
                    .to_string(),
                parameters: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Path to the target to read, relative to the workspace root or absolute."
                        },
                        "root": {
                            "type": "string",
                            "description": "Workspace root directory to resolve relative paths against.",
                            "default": "."
                        },
                        "offset": {
                            "type": "integer",
                            "description": "0-based pagination offset. For files, this is a line offset. For directories, this is an entry offset.",
                            "default": 0,
                            "minimum": 0
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum number of lines (files) or entries (directories) to return. Defaults to 2000.",
                            "default": 2000,
                            "minimum": 1
                        }
                    },
                    "required": ["path"]
                }),
                strict: None,
            },
        }
    }

    /// A restricted turn reads only under the session's workspace, so the
    /// `root` argument is not offered.
    fn restricted_definition(&self, _cx: &dyn crate::tools::RestrictedCx) -> Option<Tool> {
        let mut definition = self.definition();
        definition.function.description = "Read a visible regular file under this session's workspace. Use a relative path and optional offset and limit.".into();
        if let Some(properties) = definition.function.parameters["properties"].as_object_mut() {
            properties.remove("root");
        }
        Some(definition)
    }

    fn required_capabilities(&self) -> &'static [CapabilityRequirement] {
        &[CapabilityRequirement::Filesystem]
    }

    fn file_access(&self, args: &Value, cwd: Option<&std::path::Path>) -> FileAccess {
        args.get("path")
            .and_then(Value::as_str)
            .and_then(|raw| resolve_arg_path(raw, cwd))
            .map_or(FileAccess::None, |path| FileAccess::reads([path]))
    }

    fn truncation_hint(&self) -> Option<&'static str> {
        Some(
            "TIP: Use offset/limit to page through large files or directories, and use search_text when you only need specific content.",
        )
    }

    async fn call(
        &self,
        args: Value,
        context: &dyn ToolContext,
    ) -> Result<Vec<ToolResultPart>, ToolError> {
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidRequest("path is required".to_string()))?;

        let root = args
            .get("root")
            .and_then(Value::as_str)
            .map(|s| context.resolve_path_arg("root", s))
            .transpose()?
            .or_else(|| context.cwd().map(|p| p.to_path_buf()))
            .ok_or_else(|| ToolError::InvalidRequest("No working directory available".into()))?;

        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_READ_LIMIT as u64) as usize;

        if limit == 0 {
            return Err(ToolError::InvalidRequest("limit must be >= 1".to_string()));
        }

        let path = context.resolve_path_arg("path", path)?;
        let target = if path.is_absolute() {
            path
        } else {
            root.join(path)
        };

        render_read_output(&target, offset, limit)
            .await
            .map_err(ToolError::ProviderError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::AgentToolContext;
    use querymt::chat::ToolResultPart;
    use serde_json::json;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn file_access_reads_normalised_path() {
        let dir = TempDir::new().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let tool = ReadTool::new();

        let access = tool.file_access(&json!({"path": "./src/../a.rs"}), Some(&root));

        assert_eq!(access, FileAccess::reads([root.join("a.rs")]));
        assert!(!access.has_writes());
    }

    #[test]
    fn file_access_is_none_for_invalid_args() {
        let tool = ReadTool::new();
        let cwd = std::env::temp_dir();

        assert_eq!(tool.file_access(&json!({}), Some(&cwd)), FileAccess::None);
        assert_eq!(
            tool.file_access(&json!({"path": 1}), Some(&cwd)),
            FileAccess::None
        );
    }

    // ── helpers ──────────────────────────────────────────────────────────────

    async fn create_test_file(dir: &TempDir, name: &str, content: &str) -> PathBuf {
        let file_path = dir.path().join(name);
        let mut file = fs::File::create(&file_path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        file_path
    }

    /// Extract the text from the first text tool-result part, panicking if absent.
    fn first_text(blocks: &[ToolResultPart]) -> &str {
        for b in blocks {
            if let ToolResultPart::Text { text } = b {
                return text.as_str();
            }
        }
        panic!("no text tool-result part found in result: {:?}", blocks);
    }

    // ── text file tests ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_read_file_full() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let file_path = create_test_file(&temp_dir, "test.txt", "line 1\nline 2\nline 3").await;

        let tool = ReadTool::new();
        let args = json!({ "path": file_path.to_str().unwrap() });

        let result = tool.call(args, &context).await.unwrap();
        let text = first_text(&result);

        assert!(text.contains("<type>file</type>"));
        assert!(text.contains("00001| line 1"));
        assert!(text.contains("00002| line 2"));
        assert!(text.contains("00003| line 3"));
        assert!(text.contains("(End of file - total 3 lines)"));
    }

    #[tokio::test]
    async fn test_read_file_with_offset_limit() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));
        let file_path =
            create_test_file(&temp_dir, "test.txt", "line 1\nline 2\nline 3\nline 4").await;

        let tool = ReadTool::new();
        let args = json!({
            "path": file_path.to_str().unwrap(),
            "offset": 1,
            "limit": 2
        });

        let result = tool.call(args, &context).await.unwrap();
        let text = first_text(&result);

        assert!(text.contains("00002| line 2"));
        assert!(text.contains("00003| line 3"));
        assert!(!text.contains("00001| line 1"));
        assert!(text.contains("Use 'offset' parameter to read beyond line 3"));
    }

    #[tokio::test]
    async fn test_read_directory_non_recursive_with_pagination() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));

        fs::write(temp_dir.path().join("a.txt"), "a").unwrap();
        fs::write(temp_dir.path().join("b.txt"), "b").unwrap();
        fs::create_dir(temp_dir.path().join("src")).unwrap();
        fs::write(temp_dir.path().join("src").join("nested.txt"), "nested").unwrap();

        let tool = ReadTool::new();
        let args = json!({
            "path": temp_dir.path().to_str().unwrap(),
            "offset": 1,
            "limit": 2
        });

        let result = tool.call(args, &context).await.unwrap();
        let text = first_text(&result);

        assert!(text.contains("<type>directory</type>"));
        assert!(text.contains("<entries>"));
        assert!(!text.contains("nested.txt"));
        assert!(text.contains("(2 entries)"));
    }

    #[tokio::test]
    async fn test_read_directory_truncation_hint() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));

        fs::write(temp_dir.path().join("a.txt"), "a").unwrap();
        fs::write(temp_dir.path().join("b.txt"), "b").unwrap();
        fs::write(temp_dir.path().join("c.txt"), "c").unwrap();

        let tool = ReadTool::new();
        let args = json!({
            "path": temp_dir.path().to_str().unwrap(),
            "offset": 0,
            "limit": 2
        });

        let result = tool.call(args, &context).await.unwrap();
        let text = first_text(&result);

        assert!(text.contains("(2 entries)"));
        assert!(text.contains("(More entries available. Use a higher offset.)"));
    }

    // ── new image / unsupported-binary tests ─────────────────────────────────

    /// Minimal valid 1×1 red PNG (67 bytes).
    const MINIMAL_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, // IHDR length + type
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1×1
        0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, // 8-bit RGB, CRC
        0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, // IDAT length + type
        0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, // IDAT data
        0x00, 0x00, 0x02, 0x00, 0x01, 0xE2, 0x21, 0xBC, // IDAT CRC
        0x33, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, // IEND length + type
        0x44, 0xAE, 0x42, 0x60, 0x82, // IEND CRC
    ];

    #[tokio::test]
    async fn test_read_png_returns_image_content() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));

        let file_path = temp_dir.path().join("image.png");
        fs::write(&file_path, MINIMAL_PNG).unwrap();

        let tool = ReadTool::new();
        let args = json!({ "path": file_path.to_str().unwrap() });

        let result = tool.call(args, &context).await.unwrap();

        assert_eq!(result.len(), 1, "expected exactly one tool-result part");
        match &result[0] {
            ToolResultPart::Attachment(media) => {
                assert_eq!(
                    media.media_type().map(ToString::to_string),
                    Some("image/png".to_string())
                );
                match media.source() {
                    querymt::chat::MediaSource::Inline { data } => {
                        assert_eq!(data, MINIMAL_PNG)
                    }
                    other => panic!("expected inline image source, got {:?}", other),
                }
            }
            other => panic!("expected image attachment part, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_read_jpeg_returns_image_content() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));

        // Minimal JPEG: SOI marker + EOI marker
        let jpeg_bytes: &[u8] = &[
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00,
            0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xD9,
        ];
        let file_path = temp_dir.path().join("image.jpg");
        fs::write(&file_path, jpeg_bytes).unwrap();

        let tool = ReadTool::new();
        let args = json!({ "path": file_path.to_str().unwrap() });

        let result = tool.call(args, &context).await.unwrap();

        assert_eq!(result.len(), 1);
        match &result[0] {
            ToolResultPart::Attachment(media) => assert_eq!(
                media.media_type().map(ToString::to_string),
                Some("image/jpeg".to_string())
            ),
            other => panic!("expected image attachment part, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_read_unsupported_binary_returns_error_text() {
        let temp_dir = TempDir::new().unwrap();
        let context =
            AgentToolContext::basic("test".to_string(), Some(temp_dir.path().to_path_buf()));

        // Random binary bytes that are not a valid image.
        let binary: &[u8] = &[0x00, 0x01, 0x02, 0x03, 0xFF, 0xFE, 0xFD, 0xFC];
        let file_path = temp_dir.path().join("random.bin");
        fs::write(&file_path, binary).unwrap();

        let tool = ReadTool::new();
        let args = json!({ "path": file_path.to_str().unwrap() });

        let result = tool.call(args, &context).await.unwrap();
        let text = first_text(&result);

        assert!(
            text.contains("Binary file"),
            "expected a 'Binary file' message, got: {}",
            text
        );
    }
}
