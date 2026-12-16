//! Tests that moved into `acp/` in task 9.2 (deviations.md DEV-185, DEV-186):
//! they name the ACP translation, which goes to the ACP package in task 9.3. One
//! declaration in `acp/mod.rs` carries them, so the kernel check counts no line
//! for the five modules.

#[cfg(test)]
mod accounting_e2e_tests;
#[cfg(test)]
mod delegation_notifications_load_tests;
#[cfg(test)]
mod history_replay_tests;
#[cfg(test)]
mod load_snapshot_tests;
#[cfg(test)]
mod mcp_resume_tests;
#[cfg(test)]
mod mcp_tool_tests;
#[cfg(test)]
mod prompt_usage_tests;
