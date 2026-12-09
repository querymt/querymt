import Foundation

/// Waits for the on-device model (design D7; ported from spottr's `ModelWait`).
public enum ModelWait {
    public static let defaultInterval = 2.0

    /// Returns once the model is ready.
    ///
    /// `.unavailable` fails at once (`unavailable`), because waiting cannot fix it.
    /// `.notReady` is polled every `interval` seconds until `timeout` seconds have
    /// passed, then fails with `not_ready`. Cancelling the surrounding task ends the
    /// wait through the throwing `sleep`.
    public static func ensureReady(
        timeout: Double,
        interval: Double = defaultInterval,
        check: () -> ModelStatus,
        sleep: (Double) async throws -> Void = { seconds in
            try await Task.sleep(nanoseconds: UInt64(max(0, seconds) * 1_000_000_000))
        }
    ) async throws {
        var elapsed = 0.0
        while true {
            try Task.checkCancellation()
            switch check() {
            case .ready:
                return
            case .unavailable(let message):
                throw AfmError(.unavailable, message)
            case .notReady(let message):
                if elapsed >= timeout {
                    throw AfmError(
                        .notReady,
                        "The model did not become ready within \(Int(timeout)) s. \(message)")
                }
                let step = min(interval, timeout - elapsed)
                try await sleep(step)
                elapsed += step
            }
        }
    }
}
