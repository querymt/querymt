use futures_util::stream::BoxStream;

/// Where sessions and models other than local ones can be reached (design
/// D9). Single port.
///
/// Only the part that says whether a mesh is active, and when that changes,
/// exists so far; the rest arrives with task 5.4.
pub trait EndpointResolver: Send + Sync + 'static {
    /// Whether a mesh is active now.
    fn mesh_active(&self) -> bool;

    /// Yields whether a mesh is active each time that changes, starting
    /// with the next change. The stream ends when the provider is gone.
    fn mesh_changes(&self) -> BoxStream<'static, bool>;
}
