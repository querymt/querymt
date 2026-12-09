import Foundation

/// How a framework error ends a request.
public enum ErrorClass: Equatable {
    /// Guardrail violation or refusal: the request succeeds with `content_filter`.
    case contentFilter(String)
    case failure(AfmError)
}

/// Maps framework errors to event kinds (design D8, DEV-1).
///
/// The framework has two error families: `LanguageModelSession.GenerationError`
/// (macOS 26, deprecated in 27) and `LanguageModelError`, `SystemLanguageModel.Error`
/// and `LanguageModelSession.Error` (macOS 27+). The shim matches them by type name and
/// case name instead of by type, so the same code builds with the Xcode 26 SDK, where
/// the macOS 27 types do not exist, and handles whichever family the runtime throws.
public func classify(_ error: Error) -> ErrorClass {
    if error is CancellationError {
        return .failure(AfmError(.cancelled, "request cancelled"))
    }
    if let afm = error as? AfmError {
        return .failure(afm)
    }
    let (type, name) = describeCase(of: error)
    let message = error.localizedDescription
    let framework = type.contains("LanguageModelError")
        || type.contains("GenerationError")
        || type.contains("SystemLanguageModel.Error")
        || type.contains("LanguageModelSession.Error")
    guard framework else {
        return .failure(AfmError(.provider, message))
    }
    switch name {
    case "contextSizeExceeded", "exceededContextWindowSize":
        return .failure(AfmError(
            .contextWindow,
            "The conversation does not fit the on-device model's context window. \(message)"))
    case "rateLimited", "concurrentRequests":
        return .failure(AfmError(.rateLimited, message))
    case "guardrailViolation", "refusal":
        return .contentFilter(message)
    case "unsupportedLanguageOrLocale":
        return .failure(AfmError(
            .invalidRequest, "The language or locale is not supported by the on-device model. \(message)"))
    case "unsupportedGuide", "unsupportedGenerationGuide", "unsupportedCapability",
         "unsupportedTranscriptContent":
        return .failure(AfmError(.invalidRequest, message))
    default:
        // decodingFailure, assetsUnavailable, timeout, transcriptMutationWhileResponding, ...
        return .failure(AfmError(.provider, message))
    }
}

/// The reflected type name and enum case name of an error value.
func describeCase(of error: Error) -> (type: String, name: String) {
    let type = String(reflecting: Swift.type(of: error))
    let mirror = Mirror(reflecting: error)
    if mirror.displayStyle == .enum, let label = mirror.children.first?.label {
        return (type, label)
    }
    return (type, String(describing: error))
}
