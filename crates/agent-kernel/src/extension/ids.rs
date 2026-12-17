use std::borrow::Cow;
use std::fmt;

/// The name of an extension, used in errors, logs and lifecycle declarations.
///
/// Two extensions with the same id cannot be installed in one runtime.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExtensionId(Cow<'static, str>);

impl ExtensionId {
    /// An id for a name known at compile time.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self(Cow::Borrowed(name))
    }

    /// The name.
    #[must_use]
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExtensionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A role that at most one extension fills (a single port) or that several
/// extensions contribute to in order (a list port).
///
/// Used to require a port at install time and to declare a lifecycle
/// dependency on the provider of a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum PortId {
    /// Where a session lives (single).
    SessionPlacement,
    /// Model ids that are not a plain `<provider>/<model>` (single).
    ModelSelection,
    /// Tools bound to one session (list).
    SessionTools,
    /// The models a session can be offered (list).
    ModelSource,
    /// What a derived member runtime gets from an extension (list).
    MemberInstaller,
    /// The member runtimes a runtime has derived (list).
    MemberRuntimes,
    /// Which runtime owns a session (list).
    SessionHost,
    /// Is told of each local session that is registered or removed (list).
    SessionObserver,
    /// Where sessions and models that are not local can be reached (single).
    EndpointResolver,
    /// A provider that runs on another node (single).
    ProviderRoute,
    /// Changes to schedules for a requester that is not a local client
    /// (single).
    ScheduleControl,
    /// The prompt text a slash command becomes (single).
    PromptExpansion,
    /// The commands a session advertises (list).
    CommandCatalog,
    /// What the profiles of a runtime answer (single).
    ProfileHost,
    /// The handler of a built-in command, one per command (list of
    /// single-per-command handlers).
    BuiltinCommand,
}

impl PortId {
    /// Every port, for tests that compare two runtimes (the member parity
    /// test). `all_port_ids_are_listed` fails when a port is added without
    /// being listed.
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [PortId; 15] = [
        Self::SessionPlacement,
        Self::ModelSelection,
        Self::SessionTools,
        Self::ModelSource,
        Self::MemberInstaller,
        Self::MemberRuntimes,
        Self::SessionHost,
        Self::SessionObserver,
        Self::EndpointResolver,
        Self::ProviderRoute,
        Self::ScheduleControl,
        Self::PromptExpansion,
        Self::CommandCatalog,
        Self::ProfileHost,
        Self::BuiltinCommand,
    ];

    /// The name used in errors.
    #[must_use]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::SessionPlacement => "session placement",
            Self::ModelSelection => "model selection",
            Self::SessionTools => "session tools",
            Self::ModelSource => "model source",
            Self::MemberInstaller => "member installer",
            Self::MemberRuntimes => "member runtimes",
            Self::SessionHost => "session host",
            Self::SessionObserver => "session observer",
            Self::EndpointResolver => "endpoint resolver",
            Self::ProviderRoute => "provider route",
            Self::ScheduleControl => "schedule control",
            Self::PromptExpansion => "prompt expansion",
            Self::CommandCatalog => "command catalog",
            Self::ProfileHost => "profile host",
            Self::BuiltinCommand => "built-in command",
        }
    }
}

impl fmt::Display for PortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::PortId;

    /// The match has no wildcard, so a new variant does not compile until it
    /// is listed here, and `ALL` must then contain it, once, at its position.
    #[test]
    fn all_port_ids_are_listed() {
        for (index, port) in PortId::ALL.into_iter().enumerate() {
            let position = match port {
                PortId::SessionPlacement => 0,
                PortId::ModelSelection => 1,
                PortId::SessionTools => 2,
                PortId::ModelSource => 3,
                PortId::MemberInstaller => 4,
                PortId::MemberRuntimes => 5,
                PortId::SessionHost => 6,
                PortId::SessionObserver => 7,
                PortId::EndpointResolver => 8,
                PortId::ProviderRoute => 9,
                PortId::ScheduleControl => 10,
                PortId::PromptExpansion => 11,
                PortId::CommandCatalog => 12,
                PortId::ProfileHost => 13,
                PortId::BuiltinCommand => 14,
            };
            assert_eq!(
                position, index,
                "{port} is listed at the wrong place or twice"
            );
        }
    }
}
