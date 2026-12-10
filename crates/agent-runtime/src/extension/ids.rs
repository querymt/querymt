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
    pub fn as_str(&self) -> &str {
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
}

impl PortId {
    /// The name used in errors.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SessionPlacement => "session placement",
            Self::ModelSelection => "model selection",
            Self::SessionTools => "session tools",
            Self::ModelSource => "model source",
            Self::MemberInstaller => "member installer",
            Self::SessionHost => "session host",
            Self::SessionObserver => "session observer",
            Self::EndpointResolver => "endpoint resolver",
            Self::ProviderRoute => "provider route",
            Self::ScheduleControl => "schedule control",
        }
    }
}

impl fmt::Display for PortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
