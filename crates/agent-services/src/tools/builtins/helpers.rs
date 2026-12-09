//! Shared helper utilities for builtin tools
use querymt_agent_core::config::execution::OverflowStorage;
use std::path::{Path, PathBuf};

use crate::tools::{ToolContext, ToolError};

/// Resolve the workspace root from args, falling back to the context cwd.
pub fn resolve_root(
    args: &serde_json::Value,
    context: &dyn ToolContext,
) -> Result<PathBuf, ToolError> {
    args.get("root")
        .and_then(serde_json::Value::as_str)
        .map(|s| context.resolve_path_arg("root", s))
        .transpose()?
        .or_else(|| context.cwd().map(|p| p.to_path_buf()))
        .ok_or_else(|| ToolError::InvalidRequest("No working directory available".into()))
}
/// Resolve a tool target path: a leading `~` or `~/` is the user's home
/// directory (an error naming `arg` when none is known), other absolute paths
/// are used as written, and relative paths are joined with `root` (the caller's
/// `root` argument, or the cwd).
///
/// Must stay in sync with the tools' `file_access`, which resolves targets
/// against `crate::tools::effective_root` to predict the same path.
pub fn resolve_target(arg: &str, path_str: &str, root: &Path) -> Result<PathBuf, ToolError> {
    let path = crate::tools::expand_tilde_arg(arg, path_str)?;
    Ok(if path.is_absolute() {
        path.into_owned()
    } else {
        root.join(path)
    })
}

/// Parse a required `"paths"` JSON array argument into a `Vec<String>`.
pub fn parse_paths(args: &serde_json::Value) -> Result<Vec<String>, ToolError> {
    let paths = args
        .get("paths")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| ToolError::InvalidRequest("paths must be an array".to_string()))?;
    let result: Vec<String> = paths
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if result.is_empty() {
        return Err(ToolError::InvalidRequest(
            "paths must include at least one path".to_string(),
        ));
    }
    Ok(result)
}

/// Maximum lines to return before truncation
pub fn display_path(path: &Path, cwd: Option<&Path>) -> String {
    if let Some(cwd) = cwd
        && let Ok(relative) = path.strip_prefix(cwd)
    {
        return relative.display().to_string();
    }
    path.display().to_string()
}

pub const MAX_LINES: usize = 2000;

/// Maximum bytes to return before truncation
pub const MAX_BYTES: usize = 51200; // 50 KB

/// Direction for truncation
#[derive(Debug, Clone, Copy)]
pub enum TruncationDirection {
    Head,
    Tail,
}

/// Result of output truncation
pub struct TruncationResult {
    pub content: String,
    pub was_truncated: bool,
    pub original_line_count: usize,
    pub original_byte_count: usize,
    /// Lines of output that were kept. For a tool that shapes its own result
    /// this counts the output's lines, not the lines of `content`.
    pub shown_line_count: usize,
    /// Bytes of output that were kept.
    pub shown_byte_count: usize,
}

/// A tool's own truncation of its result (see
/// [`Tool::truncate_result`](crate::tools::Tool::truncate_result)).
pub struct ToolTruncation {
    /// The text the model gets, and whether it was cut.
    pub result: TruncationResult,
    /// Which end of the output was kept.
    pub direction: TruncationDirection,
    /// The complete output for the overflow file, when it is more readable
    /// than the text the tool returned (plain text instead of an escaped
    /// JSON string). `None` saves the returned text.
    pub overflow_text: Option<String>,
}

/// The longest prefix of `text` of at most `max_bytes` bytes that ends on a
/// character boundary.
fn head_bytes(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The longest suffix of `text` of at most `max_bytes` bytes that starts on a
/// character boundary.
pub fn tail_bytes(text: &str, max_bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Truncate output based on line count and byte size
pub fn truncate_output(
    content: &str,
    max_lines: usize,
    max_bytes: usize,
    direction: TruncationDirection,
) -> TruncationResult {
    let lines: Vec<&str> = content.lines().collect();
    let original_line_count = lines.len();
    let original_byte_count = content.len();

    let mut was_truncated = false;
    let mut result_lines = lines.clone();

    // Truncate by line count
    if lines.len() > max_lines {
        result_lines = match direction {
            TruncationDirection::Head => lines.iter().take(max_lines).copied().collect(),
            TruncationDirection::Tail => lines
                .iter()
                .skip(lines.len() - max_lines)
                .copied()
                .collect(),
        };
        was_truncated = true;
    }

    // Join and check byte count
    let mut result = result_lines.join("\n");
    if result.len() > max_bytes {
        result = match direction {
            TruncationDirection::Head => head_bytes(&result, max_bytes).to_owned(),
            TruncationDirection::Tail => tail_bytes(&result, max_bytes).to_owned(),
        };
        was_truncated = true;
    }

    TruncationResult {
        shown_line_count: result.lines().count(),
        shown_byte_count: result.len(),
        content: result,
        was_truncated,
        original_line_count,
        original_byte_count,
    }
}

/// Format truncation message for user
pub fn format_truncation_message(
    result: &TruncationResult,
    direction: TruncationDirection,
) -> String {
    if !result.was_truncated {
        return String::new();
    }

    let dir_str = match direction {
        TruncationDirection::Head => "first",
        TruncationDirection::Tail => "last",
    };

    format!(
        "\n\n[Output truncated: showing {} {} lines / {} bytes of {} lines / {} bytes total. Use offset/limit parameters to view other sections.]",
        dir_str,
        result.shown_line_count,
        result.shown_byte_count,
        result.original_line_count,
        result.original_byte_count
    )
}

/// Description interpolation helper
pub fn interpolate_description(
    template: &str,
    cwd: &Path,
    max_lines: usize,
    max_bytes: usize,
) -> String {
    template
        .replace("${cwd}", &cwd.display().to_string())
        .replace("${max_lines}", &max_lines.to_string())
        .replace("${max_bytes}", &max_bytes.to_string())
}

// ============================================================================
// Overflow Storage Functions
// ============================================================================

/// Result of saving overflow output
#[derive(Debug, Clone)]
pub struct OverflowSaveResult {
    /// Path where the overflow was saved (if any)
    pub path: Option<PathBuf>,
    /// Error message if save failed (but we don't fail the whole operation)
    pub error: Option<String>,
}

/// Get the directory for overflow storage based on config
pub fn get_overflow_directory(
    storage: &OverflowStorage,
    session_id: &str,
    data_dir: Option<&Path>,
) -> Option<PathBuf> {
    match storage {
        OverflowStorage::Discard => None,
        OverflowStorage::TempDir => {
            let mut path = std::env::temp_dir();
            path.push("qmt-tool-outputs");
            path.push(session_id);
            Some(path)
        }
        OverflowStorage::DataDir => data_dir.map(|d| {
            let mut path = d.to_path_buf();
            path.push("overflow");
            path.push(session_id);
            path
        }),
    }
}

/// Save overflow output to the configured location
///
/// # Arguments
/// * `content` - The full content to save
/// * `storage` - The storage configuration
/// * `session_id` - The session ID (used for directory organization)
/// * `tool_call_id` - The tool call ID (used for filename)
/// * `data_dir` - Optional data directory for DataDir storage
///
/// # Returns
/// An `OverflowSaveResult` with the path where the file was saved, or an error
pub fn save_overflow_output(
    content: &str,
    storage: &OverflowStorage,
    session_id: &str,
    tool_call_id: &str,
    data_dir: Option<&Path>,
) -> OverflowSaveResult {
    let dir = match get_overflow_directory(storage, session_id, data_dir) {
        Some(d) => d,
        None => {
            return OverflowSaveResult {
                path: None,
                error: None,
            };
        }
    };

    // Create the directory if it doesn't exist
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return OverflowSaveResult {
            path: None,
            error: Some(format!("Failed to create overflow directory: {}", e)),
        };
    }

    // Generate a unique filename
    let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();
    let filename = format!("{}-{}.txt", tool_call_id, timestamp);
    let file_path = dir.join(&filename);

    // Write the content
    match std::fs::write(&file_path, content) {
        Ok(()) => OverflowSaveResult {
            path: Some(file_path),
            error: None,
        },
        Err(e) => OverflowSaveResult {
            path: None,
            error: Some(format!("Failed to write overflow file: {}", e)),
        },
    }
}

/// Format truncation message with optional overflow file path
pub fn format_truncation_message_with_overflow(
    result: &TruncationResult,
    direction: TruncationDirection,
    overflow_result: Option<&OverflowSaveResult>,
    tool_hint: Option<&str>,
) -> String {
    if !result.was_truncated {
        return String::new();
    }

    let dir_str = match direction {
        TruncationDirection::Head => "first",
        TruncationDirection::Tail => "last",
    };

    let overflow_info = match overflow_result {
        Some(OverflowSaveResult { path: Some(p), .. }) => {
            format!(" Full output saved to: {}", p.display())
        }
        Some(OverflowSaveResult { error: Some(e), .. }) => {
            format!(" (Failed to save overflow: {})", e)
        }
        _ => String::new(),
    };

    let hint_str = tool_hint.map(|h| format!("\n\n{}", h)).unwrap_or_default();

    format!(
        "\n\n[Output truncated: showing {} {} lines / {} bytes of {} lines / {} bytes total.{}]{}",
        dir_str,
        result.shown_line_count,
        result.shown_byte_count,
        result.original_line_count,
        result.original_byte_count,
        overflow_info,
        hint_str
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_truncate_output_no_truncation() {
        let content = "line1\nline2\nline3";
        let result = truncate_output(content, 100, 1000, TruncationDirection::Head);

        assert!(!result.was_truncated);
        assert_eq!(result.content, content);
        assert_eq!(result.original_line_count, 3);
    }

    #[test]
    fn test_truncate_output_by_lines_head() {
        let content = "line1\nline2\nline3\nline4\nline5";
        let result = truncate_output(content, 3, 10000, TruncationDirection::Head);

        assert!(result.was_truncated);
        assert_eq!(result.content, "line1\nline2\nline3");
        assert_eq!(result.original_line_count, 5);
    }

    #[test]
    fn test_truncate_output_by_lines_tail() {
        let content = "line1\nline2\nline3\nline4\nline5";
        let result = truncate_output(content, 3, 10000, TruncationDirection::Tail);

        assert!(result.was_truncated);
        assert_eq!(result.content, "line3\nline4\nline5");
        assert_eq!(result.original_line_count, 5);
    }

    #[test]
    fn test_truncate_output_by_bytes() {
        let content = "a".repeat(100);
        let result = truncate_output(&content, 1000, 50, TruncationDirection::Head);

        assert!(result.was_truncated);
        assert_eq!(result.content.len(), 50);
        assert_eq!(result.original_byte_count, 100);
    }

    #[test]
    fn test_truncate_output_by_bytes_tail_keeps_the_end() {
        let content = format!("{}END", "a".repeat(100));
        let result = truncate_output(&content, 1000, 10, TruncationDirection::Tail);

        assert!(result.was_truncated);
        assert_eq!(result.content, "aaaaaaaEND");
        assert_eq!(result.shown_byte_count, 10);
    }

    #[test]
    fn test_truncate_output_by_bytes_respects_char_boundaries() {
        // Each é is two bytes: the cut never splits one and never exceeds the
        // limit, from either end.
        let content = "é".repeat(20);
        for direction in [TruncationDirection::Head, TruncationDirection::Tail] {
            let result = truncate_output(&content, 1000, 9, direction);
            assert!(result.was_truncated);
            assert_eq!(result.content, "é".repeat(4));
            assert_eq!(result.shown_byte_count, 8);
        }
    }

    #[test]
    fn test_interpolate_description() {
        let desc = "Current dir: ${cwd}, max lines: ${max_lines}, max bytes: ${max_bytes}";
        let cwd = Path::new("/test/dir");
        let result = interpolate_description(desc, cwd, 100, 2048);

        assert_eq!(
            result,
            "Current dir: /test/dir, max lines: 100, max bytes: 2048"
        );
    }
}
