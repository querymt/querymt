use super::ids::{ExtensionId, PortId};
use std::error::Error;

/// Why a set of extensions cannot be composed into a runtime.
///
/// Every variant names what clashed and the extensions involved. No client
/// connection is accepted by a runtime that failed to install.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InstallError {
    /// Two extensions register the same extension method.
    #[error("method `{name}` is registered by extension `{first}` and by extension `{second}`")]
    DuplicateMethod {
        /// The method name.
        name: &'static str,
        /// The extension that registered it first.
        first: ExtensionId,
        /// The extension that tried to register it again.
        second: ExtensionId,
    },
    /// Two extensions register the same extension notification.
    #[error(
        "notification `{name}` is registered by extension `{first}` and by extension `{second}`"
    )]
    DuplicateNotification {
        /// The notification name.
        name: &'static str,
        /// The extension that registered it first.
        first: ExtensionId,
        /// The extension that tried to register it again.
        second: ExtensionId,
    },
    /// Two extensions fill a role that only one can fill.
    #[error("the {port} role is filled by extension `{first}` and by extension `{second}`")]
    DuplicatePort {
        /// The role.
        port: PortId,
        /// The extension that filled it first.
        first: ExtensionId,
        /// The extension that tried to fill it again.
        second: ExtensionId,
    },
    /// Two extensions handle the same built-in command.
    #[error(
        "the built-in command `{builtin}` is handled by extension `{first}` and by extension `{second}`"
    )]
    DuplicateBuiltinCommand {
        /// The command name, with its slash.
        builtin: &'static str,
        /// The extension that registered it first.
        first: ExtensionId,
        /// The extension that tried to register it again.
        second: ExtensionId,
    },
    /// An extension registers a handler for a built-in that the kernel runs.
    #[error(
        "the built-in command `{builtin}` is run by the kernel; extension `{extension}` cannot handle it"
    )]
    KernelBuiltinCommand {
        /// The command name, with its slash.
        builtin: &'static str,
        /// The extension that tried to handle it.
        extension: ExtensionId,
    },
    /// An extension requires a role that no composed extension fills.
    #[error("extension `{extension}` requires the {port} role, which no composed extension fills")]
    MissingPort {
        /// The role.
        port: PortId,
        /// The extension that requires it.
        extension: ExtensionId,
    },
    /// Extensions declare that they start after each other.
    #[error("extensions depend on each other: {}", join(.extensions))]
    DependencyCycle {
        /// The extensions on the cycle, in a stable order.
        extensions: Vec<ExtensionId>,
    },
    /// The same extension id is installed twice.
    #[error("extension `{extension}` is installed twice")]
    DuplicateExtension {
        /// The id.
        extension: ExtensionId,
    },
    /// The runtime already has extensions installed.
    #[error("the runtime already has its extensions installed")]
    AlreadyInstalled,
    /// An extension failed in its own `install`.
    #[error("extension `{extension}` failed to install: {source}")]
    Failed {
        /// The extension.
        extension: ExtensionId,
        /// What it reported.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
}

fn join(ids: &[ExtensionId]) -> String {
    ids.iter()
        .map(|id| format!("`{id}`"))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Why an extension failed to start or stop.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ExtensionError {
    /// A failure described by a message.
    #[error("{0}")]
    Message(String),
    /// A failure with its cause.
    #[error(transparent)]
    Source(Box<dyn Error + Send + Sync>),
    /// An extension failed to start, which aborts startup.
    #[error("extension `{extension}` failed to start: {source}")]
    Start {
        /// The extension.
        extension: ExtensionId,
        /// What it reported.
        #[source]
        source: Box<ExtensionError>,
    },
    /// An extension failed to stop.
    #[error("extension `{extension}` failed to stop: {source}")]
    Stop {
        /// The extension.
        extension: ExtensionId,
        /// What it reported.
        #[source]
        source: Box<ExtensionError>,
    },
}

impl ExtensionError {
    /// A failure described by `message`.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }

    /// A failure caused by `source`.
    pub fn from_source(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::Source(source.into())
    }
}
