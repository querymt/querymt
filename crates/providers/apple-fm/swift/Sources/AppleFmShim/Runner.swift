import Foundation

/// Runs one request and reports through the sink. Every path ends in `sink.finish`.
enum Runner {
    static func run(requestJSON: Data, sink: AfmEventSink) async {
        let request: AfmRequest
        do {
            request = try AfmRequest.decode(requestJSON)
        } catch {
            sink.finish([
                "type": "error", "kind": "invalid_request",
                "message": "malformed request for the Apple Foundation Models shim: \(error)",
            ])
            return
        }
        #if canImport(FoundationModels) && arch(arm64)
        if #available(macOS 26.0, *) {
            await SessionRunner.run(request, sink: sink)
            return
        }
        #endif
        sink.finish(["type": "error", "kind": "unavailable", "message": Availability.tooOldMessage])
    }
}
