import Foundation

/// Turns cumulative snapshots into text deltas (design D8, task 6.1).
///
/// - A snapshot that extends the emitted text yields only the new suffix.
/// - An identical or shorter snapshot (a prefix of the emitted text) yields nothing.
/// - A snapshot that diverges from the emitted text yields the suffix after the common
///   prefix and calls `onMismatch`. This can corrupt the reassembled text (emitted
///   `abc`, then `axc`, gives `abc` + `xc`); see deviations.md DEV-5.
public struct SnapshotDiffer {
    public private(set) var emitted: [Unicode.Scalar] = []
    public private(set) var mismatches = 0
    private let onMismatch: (() -> Void)?

    public init(onMismatch: (() -> Void)? = nil) {
        self.onMismatch = onMismatch
    }

    public mutating func next(_ snapshot: String) -> String {
        let scalars = Array(snapshot.unicodeScalars)
        var common = 0
        while common < scalars.count, common < emitted.count, scalars[common] == emitted[common] {
            common += 1
        }
        if common == emitted.count {
            // Extends (or equals) what was emitted.
            let delta = String(String.UnicodeScalarView(scalars[common...]))
            emitted = scalars
            return delta
        }
        if common == scalars.count {
            // A strict prefix of what was emitted: nothing new, and keep the longer text.
            return ""
        }
        mismatches += 1
        onMismatch?()
        let delta = String(String.UnicodeScalarView(scalars[common...]))
        emitted = scalars
        return delta
    }
}

/// Records the tool call a proxy tool received (design D5, DEV-4).
///
/// Proxy `call` bodies run concurrently and `ToolCallError.tool` does not reliably name
/// the first call, so the recorder keeps the first invocation to enter it and ignores
/// every later one.
public final class ToolCallRecorder: @unchecked Sendable {
    public struct Call: Equatable, Sendable {
        public var id: String
        public var name: String
        public var arguments: String
    }

    private let lock = NSLock()
    private var first: Call?

    public init() {}

    /// Returns true when this invocation is the recorded one.
    @discardableResult
    public func record(name: String, arguments: String) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard first == nil else { return false }
        first = Call(id: "call_" + UUID().uuidString, name: name, arguments: arguments)
        return true
    }

    public var call: Call? {
        lock.lock()
        defer { lock.unlock() }
        return first
    }
}

/// Thrown by proxy tools to end the turn.
public struct ProxyStop: Error {}

/// Ordered, de-duplicated source paths (ported from spottr's `SourceCollector`).
public final class SourceCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var seen = Set<String>()
    private var ordered: [String] = []

    public init() {}

    public func add(_ value: String?) {
        guard let value, !value.isEmpty else { return }
        lock.lock()
        defer { lock.unlock() }
        if seen.insert(value).inserted { ordered.append(value) }
    }

    public var values: [String] {
        lock.lock()
        defer { lock.unlock() }
        return ordered
    }
}
