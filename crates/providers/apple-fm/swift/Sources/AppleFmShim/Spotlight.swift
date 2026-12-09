import Foundation
// SpotlightSearchTool lives in the _CoreSpotlight_FoundationModels overlay, which only
// ships (with real content) in the macOS 27 SDK for Apple Silicon. Without it, or without
// the `spotlight` cargo feature, this file compiles to nothing and `Availability`
// reports `spotlight: false`.
#if APPLE_FM_SPOTLIGHT && canImport(_CoreSpotlight_FoundationModels) && arch(arm64)
import CoreSpotlight
import FoundationModels

/// The Spotlight tool plus what observes it (ported from spottr's `AskRunner.runModel`).
@available(macOS 27.0, *)
struct SpotlightSetup {
    let tool: SpotlightSearchTool
    let collector: SourceCollector
    let observer: Task<Void, Never>

    static func make(_ spec: AfmSpotlight) -> SpotlightSetup {
        var files = FileSource(fetchAttributes: [
            .title, .displayName, .path, .contentURL, .contentDescription, .contentModificationDate,
        ])
        files.scopes = spec.scopes.map { URL(fileURLWithPath: $0, isDirectory: true) }
        files.maximumResultCount = spec.limit
        let tool = SpotlightSearchTool(configuration: .init(
            sources: [.files(files)],
            guide: .focused(.documents)
        ))

        // Observe what the tool returns so the answer can be traced back to files.
        let collector = SourceCollector()
        let observer = Task {
            for await reply in tool.searchResults {
                switch reply.content {
                case .items(let items):
                    items.forEach { collector.add(location(of: $0)) }
                case .scoredItems(let scored):
                    scored.forEach { collector.add(location(of: $0.item)) }
                case .groupedItems(let groups):
                    groups.values.joined().forEach { collector.add(location(of: $0)) }
                default:
                    break
                }
            }
        }
        return SpotlightSetup(tool: tool, collector: collector, observer: observer)
    }

    /// A path or URL for a result. On macOS 27.2 the framework returned only `displayName`
    /// (`path` and `contentURL` came back nil although they were requested), so the file
    /// name is the last resort; see deviations.md DEV-7.
    static func location(of searchable: SearchableItem) -> String? {
        let attrs = searchable.item.attributeSet
        return attrs.path
            ?? (attrs.contentURL?.isFileURL == true ? attrs.contentURL?.path : attrs.contentURL?.absoluteString)
            ?? attrs.displayName
    }
}
#endif
