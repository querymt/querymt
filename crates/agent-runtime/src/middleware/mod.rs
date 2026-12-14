// New state machine architecture
mod assembly;
pub mod driver;
pub mod error;
pub mod factory;
mod middleware_driver;
pub(crate) use middleware_driver::HookInputs;
pub mod state;

#[doc(hidden)]
pub use assembly::build_from_entries;

// Re-export new architecture types
pub(crate) use driver::Folded;
pub use driver::{
    CompositeDriver, PreparedBatch, PreparedCallVerdict, PreparedToolCall, TurnStack,
};
pub use error::{MiddlewareError, Result};
pub use middleware_driver::{
    EndVerdict, HookCx, Middleware, ReplyVerdict, StepVerdict, Stop, StopVerdict, TurnInfo,
    TurnMiddleware,
};
pub use state::{
    AgentStats, LlmResponse, ModelProfile, PendingNotice, PreparedModelRequest, ToolCall,
    ToolFunction, ToolResult, apply_usage_to_stats, calculate_context_tokens,
};

// Re-export model info types for convenience
pub use querymt_agent_services::model_info::{CapabilityError, ModelInfoSource};

pub use factory::{FactoryCx, MiddlewareFactory, MiddlewareRegistry, enabled_flag};

#[cfg(test)]
mod driver_tests;
#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod run_state_tests;
#[cfg(test)]
mod state_tests;
