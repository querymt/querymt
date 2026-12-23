mod after_call_cx;
mod after_call_error;
pub mod args;
pub mod builtins;
pub mod context;
pub mod context_impl;
pub mod path;
pub mod read_scope;
pub mod registry;
mod restricted_cx;
mod tool;
mod tool_context;
#[cfg(test)]
mod tool_default_tests;
pub mod tool_set;
#[doc(hidden)]
pub mod trace;
#[cfg(any(test, feature = "test-support"))]
pub mod trace_support;
pub mod validation;
mod wait_set;
mod wait_ticket;
mod waiter;

pub use after_call_cx::AfterCallCx;
pub use after_call_error::AfterCallError;
pub use builtins::{
    BrowseTool, CompleteTaskTool, CreateTaskTool, DeleteFileTool, GetFunctionTool, GetSymbolTool,
    KnowledgeConsolidateTool, KnowledgeIngestTool, KnowledgeListTool, KnowledgeQueryTool,
    KnowledgeStatsTool, ReadTaskTool, ReadTool, SearchTextTool, ShellTool, UpdateTaskTool,
    WebFetchTool, WriteFileTool,
};
pub use context::{
    AliasScope, ArgAlias, CapabilityRequirement, FileAccess, Question, QuestionOption, Tool,
    ToolContext, ToolError, ToolExecutionClass, WrapRule, run_under_mutation_gate,
};
pub use context_impl::{AgentToolContext, ElicitationRequest, QUESTION_SOURCE, question_key};
pub use path::{
    collect_read_paths, effective_root, expand_tilde_arg, normalize_tool_path,
    path_list_read_access, path_or_cwd_filtered_read_access, path_or_cwd_read_access,
    paths_overlap, resolve_arg_path, resolve_walk_root, root_arg_resolves, single_path_read_access,
    single_path_write_access,
};
pub use read_scope::{ReadFilter, ReadScope};
pub use registry::ToolRegistry;
pub use restricted_cx::RestrictedCx;
pub use tool_set::ToolSet;
pub use wait_set::{WaitReport, WaitSet};
pub use wait_ticket::WaitTicket;
pub use waiter::Waiter;
