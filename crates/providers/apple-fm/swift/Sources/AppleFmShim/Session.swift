import Foundation
#if canImport(FoundationModels) && arch(arm64)
import FoundationModels

// MARK: Schema IR -> GenerationSchema (design D6)

@available(macOS 26.0, *)
public enum SchemaBuilder {
    public static func build(_ ir: SchemaIR) throws -> GenerationSchema {
        var counter = 0
        let root = dynamic(ir.root, counter: &counter)
        let deps = ir.defs.map { def in
            dynamic(def.node, counter: &counter, nameOverride: def.name)
        }
        do {
            return try GenerationSchema(root: root, dependencies: deps)
        } catch {
            throw AfmError(.invalidRequest, "the schema could not be built: \(error)")
        }
    }

    static func dynamic(
        _ node: SchemaNode, counter: inout Int, nameOverride: String? = nil
    ) -> DynamicGenerationSchema {
        switch node {
        case .object(let name, let description, let properties):
            let props = properties.map { property in
                DynamicGenerationSchema.Property(
                    name: property.name,
                    description: property.description,
                    schema: dynamic(property.schema, counter: &counter),
                    isOptional: property.optional)
            }
            return DynamicGenerationSchema(
                name: nameOverride ?? name ?? "Object\(next(&counter))",
                description: description,
                properties: props)
        case .array(let items, let min, let max):
            return DynamicGenerationSchema(
                arrayOf: dynamic(items, counter: &counter),
                minimumElements: min,
                maximumElements: max)
        case .string(let values):
            if let values {
                return DynamicGenerationSchema(
                    name: nameOverride ?? "Enum\(next(&counter))", anyOf: values)
            }
            return DynamicGenerationSchema(type: String.self)
        case .number:
            return DynamicGenerationSchema(type: Double.self)
        case .integer:
            return DynamicGenerationSchema(type: Int.self)
        case .boolean:
            return DynamicGenerationSchema(type: Bool.self)
        case .anyOf(let choices):
            let nodes = choices.map { dynamic($0, counter: &counter) }
            return DynamicGenerationSchema(
                name: nameOverride ?? "AnyOf\(next(&counter))", anyOf: nodes)
        case .ref(let name):
            return DynamicGenerationSchema(referenceTo: name)
        }
    }

    private static func next(_ counter: inout Int) -> Int {
        counter += 1
        return counter
    }
}

// MARK: Proxy tool (design D5)

/// Offered to the model in place of a real tool. Calling it records the call and ends
/// the turn; the agent runs the real tool and sends the result in the next request.
@available(macOS 26.0, *)
public struct ProxyTool: Tool {
    public let name: String
    public let description: String
    public let parameters: GenerationSchema
    let recorder: ToolCallRecorder

    public init(spec: AfmToolSpec, recorder: ToolCallRecorder) throws {
        self.name = spec.name
        self.description = spec.description
        self.parameters = try SchemaBuilder.build(spec.schema)
        self.recorder = recorder
    }

    public func call(arguments: GeneratedContent) async throws -> String {
        recorder.record(name: name, arguments: arguments.jsonString)
        throw ProxyStop()
    }
}

// MARK: Transcript replay (design D4)

@available(macOS 26.0, *)
public enum TranscriptBuilder {
    static func text(_ s: String) -> [Transcript.Segment] {
        [.text(Transcript.TextSegment(content: s))]
    }

    public static func build(_ request: AfmRequest, tools: [any Tool]) throws -> Transcript {
        var entries: [Transcript.Entry] = []
        if request.instructions != nil || !tools.isEmpty {
            entries.append(.instructions(Transcript.Instructions(
                segments: text(request.instructions ?? ""),
                toolDefinitions: tools.map { Transcript.ToolDefinition(tool: $0) })))
        }
        for turn in request.turns {
            switch turn.role {
            case "user":
                entries.append(.prompt(Transcript.Prompt(segments: text(turn.text ?? ""))))
            case "assistant":
                entries.append(.response(Transcript.Response(
                    assetIDs: [], segments: text(turn.text ?? ""))))
            case "tool_calls":
                let calls = try (turn.calls ?? []).map { call in
                    Transcript.ToolCall(
                        id: call.id, toolName: call.name,
                        arguments: try GeneratedContent(json: call.arguments))
                }
                entries.append(.toolCalls(Transcript.ToolCalls(calls)))
            case "tool_result":
                entries.append(.toolOutput(Transcript.ToolOutput(
                    id: turn.id ?? "", toolName: turn.name ?? "", segments: text(turn.text ?? ""))))
            default:
                throw AfmError(.invalidRequest, "unknown turn role \(turn.role)")
            }
        }
        return Transcript(entries: entries)
    }
}

// MARK: Generation options

@available(macOS 26.0, *)
public enum OptionsBuilder {
    public static func build(_ options: AfmOptions) -> GenerationOptions {
        var mode: GenerationOptions.SamplingMode?
        if let sampling = options.sampling {
            switch sampling.mode {
            case "greedy": mode = .greedy
            case "top_k": mode = .random(top: sampling.k ?? 1, seed: sampling.seed)
            case "top_p": mode = .random(probabilityThreshold: sampling.p ?? 1, seed: sampling.seed)
            default: mode = nil
            }
        }
        return GenerationOptions(
            sampling: mode, temperature: options.temperature,
            maximumResponseTokens: options.maxTokens)
    }
}

// MARK: Running a request

@available(macOS 26.0, *)
enum SessionRunner {
    static func run(_ request: AfmRequest, sink: AfmEventSink) async {
        var sources: () -> [String] = { [] }
        var drainSources = false
        var partial = ""
        let recorder = ToolCallRecorder()
        do {
            let model = try ModelFactory.make(name: request.model, adapterPath: request.adapterPath)
            try await ensureReady(model, waitTimeoutSecs: request.waitTimeoutSecs)

            var tools: [any Tool] = try request.tools.map { try ProxyTool(spec: $0, recorder: recorder) }
            #if APPLE_FM_SPOTLIGHT && canImport(_CoreSpotlight_FoundationModels)
            var spotlightCleanup: (() -> Void)?
            if let spotlight = request.spotlight, #available(macOS 27.0, *) {
                let setup = SpotlightSetup.make(spotlight)
                tools.append(setup.tool)
                sources = { setup.collector.values }
                drainSources = true
                spotlightCleanup = { setup.observer.cancel() }
            }
            defer { spotlightCleanup?() }
            #else
            if request.spotlight != nil {
                throw AfmError(.unavailable, "Spotlight search is not supported by this build")
            }
            #endif

            let transcript = try TranscriptBuilder.build(request, tools: tools)
            let session = LanguageModelSession(model: model, tools: tools, transcript: transcript)
            let options = OptionsBuilder.build(request.options)
            let schema = try request.outputSchema.map(SchemaBuilder.build)

            var text = ""
            if request.stream {
                if let schema {
                    // Partial JSON is not prefix-stable: send the final value as one delta.
                    text = try await session.streamResponse(
                        to: request.prompt, schema: schema, options: options
                    ).collect().content.jsonString
                    sink.send(["type": "delta", "text": text])
                } else {
                    var differ = SnapshotDiffer(onMismatch: {
                        NSLog("apple_fm: streamed snapshot does not extend the emitted text")
                    })
                    let stream = session.streamResponse(to: request.prompt, options: options)
                    for try await snapshot in stream {
                        partial = snapshot.content
                        let delta = differ.next(partial)
                        if !delta.isEmpty { sink.send(["type": "delta", "text": delta]) }
                    }
                    text = partial
                }
            } else if let schema {
                text = try await session.respond(
                    to: request.prompt, schema: schema, options: options).content.jsonString
            } else {
                text = try await session.respond(to: request.prompt, options: options).content
            }

            // Cancelled runs surface as an error even if the framework returned normally.
            try Task.checkCancellation()
            if drainSources { try? await Task.sleep(nanoseconds: 50_000_000) }
            let finish = await finishReason(model: model, text: text, maxTokens: request.options.maxTokens)
            sink.finish(["type": "done", "finish": finish, "text": text, "sources": sources()])
        } catch {
            if drainSources { try? await Task.sleep(nanoseconds: 50_000_000) }
            if let call = recorder.call {
                // A proxy tool ended the turn (`ToolCallError` wrapping `ProxyStop`).
                sink.send([
                    "type": "tool_call", "id": call.id, "name": call.name, "arguments": call.arguments,
                ])
                sink.finish([
                    "type": "done", "finish": "tool_calls", "text": partial, "sources": sources(),
                ])
                return
            }
            if Task.isCancelled {
                sink.finish(["type": "error", "kind": "cancelled", "message": "request cancelled"])
                return
            }
            switch classify(error) {
            case .contentFilter:
                sink.finish(["type": "done", "finish": "content_filter", "text": partial, "sources": sources()])
            case .failure(let failure):
                sink.finish(["type": "error", "kind": failure.kind.rawValue, "message": failure.message])
            }
        }
    }

    /// Readiness before generating (design D7): wait when asked, fail otherwise.
    static func ensureReady(_ model: SystemLanguageModel, waitTimeoutSecs: UInt64?) async throws {
        if let waitTimeoutSecs {
            try await ModelWait.ensureReady(
                timeout: Double(waitTimeoutSecs), check: { Availability.status(of: model) })
            return
        }
        switch Availability.status(of: model) {
        case .ready: return
        case .notReady(let message): throw AfmError(.notReady, message)
        case .unavailable(let message): throw AfmError(.unavailable, message)
        }
    }

    /// `length` when the response used up `maximumResponseTokens`. The framework reports
    /// no finish reason, so the response is counted (macOS 26.4+); otherwise `stop`.
    /// `tokenCount(for:)` exists only in the 26.4+ SDKs (Swift 6.3+), so builds with
    /// Xcode 26.0 to 26.3 always report `stop`.
    static func finishReason(model: SystemLanguageModel, text: String, maxTokens: Int?) async -> String {
        guard let maxTokens, !text.isEmpty else { return "stop" }
        #if compiler(>=6.3)
        if #available(macOS 26.4, *) {
            if let count = try? await model.tokenCount(for: text), count >= maxTokens {
                return "length"
            }
        }
        #endif
        return "stop"
    }
}
#endif
