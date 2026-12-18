import Foundation

/// An error that maps to an `error` event (design D1 `kind` values).
public struct AfmError: Error, Equatable {
    public enum Kind: String, Sendable {
        case contextWindow = "context_window"
        case rateLimited = "rate_limited"
        case invalidRequest = "invalid_request"
        case notReady = "not_ready"
        case unavailable
        case cancelled
        case provider
    }

    public var kind: Kind
    public var message: String

    public init(_ kind: Kind, _ message: String) {
        self.kind = kind
        self.message = message
    }
}

/// Where events go. The real sink calls the C callback; tests collect them.
public protocol AfmEventSink: AnyObject, Sendable {
    /// Sends a non-terminal event. Ignored after the terminal event.
    func send(_ event: [String: Any])
    /// Sends the terminal event. Only the first call has an effect.
    func finish(_ event: [String: Any])
}

public func afmJSON(_ object: [String: Any]) -> Data {
    (try? JSONSerialization.data(withJSONObject: object, options: [.withoutEscapingSlashes]))
        ?? Data("{\"type\":\"error\",\"kind\":\"provider\",\"message\":\"event encoding failed\"}".utf8)
}

/// Owns one running request. Guarantees exactly one terminal event, also after cancel.
public final class RequestHandle: @unchecked Sendable, AfmEventSink {
    private let ctx: UnsafeMutableRawPointer?
    private let callback: AfmEventCallback?
    private let lock = NSLock()
    private var terminated = false
    private var task: Task<Void, Never>?
    private var cancelRequested = false

    public init(ctx: UnsafeMutableRawPointer?, callback: AfmEventCallback?) {
        self.ctx = ctx
        self.callback = callback
    }

    public func start(requestJSON: Data) {
        lock.lock()
        defer { lock.unlock() }
        let task = Task { [self] in
            await Runner.run(requestJSON: requestJSON, sink: self)
            // Safety net: a run that returned without a terminal event still ends the request.
            if Task.isCancelled {
                finish(["type": "error", "kind": "cancelled", "message": "request cancelled"])
            } else {
                finish(["type": "error", "kind": "provider", "message": "generation ended without a result"])
            }
        }
        self.task = task
        if cancelRequested { task.cancel() }
    }

    public func cancel() {
        lock.lock()
        cancelRequested = true
        let task = self.task
        lock.unlock()
        task?.cancel()
    }

    public func send(_ event: [String: Any]) {
        lock.lock()
        if terminated {
            lock.unlock()
            return
        }
        // Delivered under the lock so a terminal event can never overtake it.
        deliver(event)
        lock.unlock()
    }

    public func finish(_ event: [String: Any]) {
        lock.lock()
        if terminated {
            lock.unlock()
            return
        }
        terminated = true
        deliver(event)
        lock.unlock()
    }

    private func deliver(_ event: [String: Any]) {
        guard let callback else { return }
        let data = afmJSON(event)
        data.withUnsafeBytes { raw in
            let base = raw.bindMemory(to: UInt8.self).baseAddress
            callback(ctx, base, raw.count)
        }
    }
}
