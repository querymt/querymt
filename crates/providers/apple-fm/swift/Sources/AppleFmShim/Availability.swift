import Foundation
#if canImport(FoundationModels)
import FoundationModels
#endif

/// Readiness of the on-device model (ported from spottr's `ModelStatus`).
public enum ModelStatus: Equatable, Sendable {
    case ready
    /// Temporary: still downloading or loading. Worth waiting for.
    case notReady(String)
    /// Permanent as far as this process can tell (ineligible device, feature off, ...).
    case unavailable(String)
}

public enum Availability {
    static let tooOldMessage =
        "Apple Foundation Models need macOS 26 or later on Apple silicon."

    struct Query: Decodable {
        var model: String?
        var adapterPath: String?
    }

    /// Sync availability report for `afm_availability`:
    /// `{"state","reason","message","spotlight"}`.
    public static func report(requestJSON: Data) -> String {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let query = (try? decoder.decode(Query.self, from: requestJSON)) ?? Query()
        let spotlight = spotlightSupported
        func out(_ state: String, _ reason: String?, _ message: String?, contextSize: Int? = nil) -> String {
            var o: [String: Any] = ["state": state, "spotlight": spotlight]
            if let contextSize { o["context_size"] = contextSize }
            if let reason { o["reason"] = reason }
            if let message { o["message"] = message }
            return String(decoding: afmJSON(o), as: UTF8.self)
        }
        #if canImport(FoundationModels) && arch(arm64)
        if #available(macOS 26.0, *) {
            let model: SystemLanguageModel
            do {
                model = try ModelFactory.make(name: query.model ?? "system", adapterPath: query.adapterPath)
            } catch let error as AfmError {
                return out("unavailable", error.kind.rawValue, error.message)
            } catch {
                return out("unavailable", "adapter", "\(error)")
            }
            switch status(of: model) {
            case .ready:
                return out("ready", nil, nil, contextSize: contextSize(of: model))
            case .notReady(let message): return out("not_ready", "model_not_ready", message)
            case .unavailable(let message): return out("unavailable", "unavailable", message)
            }
        }
        #endif
        return out("unavailable", "os_too_old", tooOldMessage)
    }

    /// Whether this build and OS can run the Spotlight search tool.
    public static var spotlightSupported: Bool {
        #if APPLE_FM_SPOTLIGHT && canImport(_CoreSpotlight_FoundationModels) && arch(arm64)
        if #available(macOS 27.0, *) { return true }
        #endif
        return false
    }

    #if canImport(FoundationModels) && arch(arm64)
    /// The model's context window. `contextSize` is back-deployed to macOS 26.0 by the
    /// 26.4+ SDKs (4096 on macOS 26, the model's real size on macOS 27+). Older Xcode 26
    /// SDKs (Swift 6.2, Xcode 26.0 to 26.3) lack it, so the macOS 26 value is used.
    @available(macOS 26.0, *)
    static func contextSize(of model: SystemLanguageModel) -> Int {
        #if compiler(>=6.3)
        return model.contextSize
        #else
        return 4096
        #endif
    }

    @available(macOS 26.0, *)
    public static func status(of model: SystemLanguageModel) -> ModelStatus {
        switch model.availability {
        case .available:
            return .ready
        case .unavailable(let reason):
            let message = describe(reason)
            return reason == .modelNotReady ? .notReady(message) : .unavailable(message)
        @unknown default:
            return .unavailable("The Apple Intelligence system model is not available on this Mac.")
        }
    }

    @available(macOS 26.0, *)
    public static func describe(_ reason: SystemLanguageModel.Availability.UnavailableReason) -> String {
        switch reason {
        case .deviceNotEligible:
            return "This Mac is not eligible for Apple Intelligence."
        case .appleIntelligenceNotEnabled:
            return "Apple Intelligence is turned off. Enable it in System Settings > Apple Intelligence & Siri."
        case .modelNotReady:
            return "The Apple Intelligence model is still downloading or not ready yet."
        @unknown default:
            return "The Apple Intelligence system model is not available on this Mac."
        }
    }
    #endif
}

#if canImport(FoundationModels) && arch(arm64)
@available(macOS 26.0, *)
enum ModelFactory {
    /// Builds the language model for a config model name and optional adapter.
    static func make(name: String, adapterPath: String?) throws -> SystemLanguageModel {
        if let adapterPath {
            guard name == "system" else {
                throw AfmError(.invalidRequest, "adapters apply only to the system model")
            }
            do {
                let adapter = try SystemLanguageModel.Adapter(fileURL: URL(fileURLWithPath: adapterPath))
                return SystemLanguageModel(adapter: adapter)
            } catch {
                throw AfmError(.invalidRequest, "adapter_path \(adapterPath) could not be loaded: \(error)")
            }
        }
        switch name {
        case "content-tagging": return SystemLanguageModel(useCase: .contentTagging)
        default: return SystemLanguageModel.default
        }
    }
}
#endif
