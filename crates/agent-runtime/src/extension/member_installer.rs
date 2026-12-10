use super::builder::AgentRuntimeBuilder;
use super::error::InstallError;

/// What a derived member runtime gets from an extension (design D3). A list
/// port: the parent's installers run in list order on the member's builder,
/// each writing its own part.
///
/// `member` is the specification the member is built from. Its type moves to
/// the configuration package with the delegation extension; until then the
/// installer receives it as an opaque value.
///
/// **After its provider stopped**, an installer still installs, as before.
/// It holds no resource of its own that a stop releases.
pub trait MemberInstaller: Send + Sync {
    /// Installs this extension's part of a member on `builder`.
    ///
    /// # Errors
    ///
    /// The error that makes the member's builder fail to build.
    fn install_member(
        &self,
        member: &(dyn std::any::Any + Send + Sync),
        builder: &mut AgentRuntimeBuilder,
    ) -> Result<(), InstallError>;
}
