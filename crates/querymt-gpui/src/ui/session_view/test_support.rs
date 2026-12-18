//! Rigs shared by the `session_view` tests.

use serde_json::json;

use crate::session::SessionView;

/// A running turn of `calls` shell calls with realistic JSON results.
pub(super) fn big_session(calls: usize) -> SessionView {
    let mut view = SessionView::new("test-agent", "s", "/w", "big");
    view.apply(
        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": { "type": "text", "text": "watch the repo" } }),
    );
    let stdout = format!(
        "## main...origin/main\n{}\n 12 files changed, 340 insertions(+), 120 deletions(-)",
        (0..40)
            .map(|i| format!(" M src/module_{i}/file_{i}.rs"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let output = json!({ "stdout": stdout, "stderr": "", "exit_code": 0 }).to_string();
    for i in 0..calls {
        view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": format!("t{i}"),
            "title": "Run shell", "kind": "execute", "status": "completed",
            "rawInput": { "command": "git --no-optional-locks status --short --branch; git diff --name-status; git diff --cached --shortstat" },
            "content": [{ "type": "content", "content": { "type": "text", "text": output } }] }));
    }
    view.phase = "running".into();
    view
}
