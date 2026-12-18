import XCTest
@testable import AppleFmShim
#if canImport(FoundationModels) && arch(arm64)
import FoundationModels

/// Tests against the real framework types. They need macOS 26+ (types, no model).
@available(macOS 26.0, *)
final class SchemaBuilderTests: XCTestCase {
    func testEveryNodeKindBuilds() throws {
        let json = """
        {"root":{"kind":"object","name":"root","description":"d","properties":[
          {"name":"title","description":"t","optional":false,"schema":{"kind":"string"}},
          {"name":"kind","optional":true,"schema":{"kind":"string","enum":["a","b"]}},
          {"name":"n","optional":true,"schema":{"kind":"number"}},
          {"name":"i","optional":true,"schema":{"kind":"integer"}},
          {"name":"b","optional":true,"schema":{"kind":"boolean"}},
          {"name":"tags","optional":false,"schema":{"kind":"array","items":{"kind":"string"},"min":1,"max":3}},
          {"name":"either","optional":true,"schema":{"kind":"any_of","choices":[{"kind":"string"},{"kind":"integer"}]}},
          {"name":"child","optional":true,"schema":{"kind":"ref","name":"Child"}}]},
         "defs":[{"name":"Child","node":{"kind":"object","name":"Child","properties":[
          {"name":"x","optional":false,"schema":{"kind":"string"}}]}}]}
        """
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let ir = try decoder.decode(SchemaIR.self, from: Data(json.utf8))
        XCTAssertEqual(ir.defs.count, 1)
        _ = try SchemaBuilder.build(ir)
    }

    func testUnknownKindFailsToDecode() {
        let json = #"{"root":{"kind":"nope"},"defs":[]}"#
        XCTAssertThrowsError(try JSONDecoder().decode(SchemaIR.self, from: Data(json.utf8)))
    }

    func testOptionsBuilderMapsSampling() {
        let greedy = AfmOptions(
            temperature: 0.2, sampling: AfmSampling(mode: "greedy", k: nil, p: nil, seed: nil), maxTokens: 10)
        let options = OptionsBuilder.build(greedy)
        XCTAssertEqual(options.temperature, 0.2)
        XCTAssertEqual(options.maximumResponseTokens, 10)
        XCTAssertEqual(options.sampling, .greedy)
    }
}

@available(macOS 26.0, *)
final class RealErrorTests: XCTestCase {
    func testGenerationErrorsFromTheFramework() {
        let ctx = LanguageModelSession.GenerationError.Context(debugDescription: "x")
        XCTAssertEqual(kind(LanguageModelSession.GenerationError.exceededContextWindowSize(ctx)), .contextWindow)
        XCTAssertEqual(kind(LanguageModelSession.GenerationError.rateLimited(ctx)), .rateLimited)
        XCTAssertEqual(kind(LanguageModelSession.GenerationError.concurrentRequests(ctx)), .rateLimited)
        XCTAssertEqual(kind(LanguageModelSession.GenerationError.unsupportedLanguageOrLocale(ctx)), .invalidRequest)
        XCTAssertNil(kind(LanguageModelSession.GenerationError.guardrailViolation(ctx)))
        XCTAssertEqual(classify(LanguageModelSession.GenerationError.guardrailViolation(ctx)).isContentFilter, true)
    }

    #if compiler(>=6.4)
    func testLanguageModelErrorsFromTheFramework() throws {
        guard #available(macOS 27.0, *) else { throw XCTSkip("needs macOS 27") }
        XCTAssertEqual(kind(LanguageModelError.contextSizeExceeded(
            .init(contextSize: 1, tokenCount: 2, debugDescription: "x"))), .contextWindow)
        XCTAssertEqual(kind(LanguageModelError.rateLimited(
            .init(resetDate: nil, debugDescription: "x"))), .rateLimited)
        XCTAssertEqual(classify(LanguageModelError.guardrailViolation(
            .init(debugDescription: "x"))).isContentFilter, true)
        XCTAssertEqual(classify(LanguageModelError.refusal(
            .init(explanation: "e", debugDescription: "x"))).isContentFilter, true)
    }
    #endif

    private func kind(_ error: Error) -> AfmError.Kind? {
        if case .failure(let e) = classify(error) { return e.kind }
        return nil
    }
}
#endif

final class RequestDecodingTests: XCTestCase {
    private func fixture(_ name: String) throws -> AfmRequest {
        let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("Fixtures")
        return try AfmRequest.decode(Data(contentsOf: dir.appendingPathComponent(name)))
    }

    func testToolReplayFixture() throws {
        let r = try fixture("tool_replay.json")
        XCTAssertEqual(r.model, "system")
        XCTAssertEqual(r.instructions, "Be brief.")
        XCTAssertEqual(r.turns.map(\.role), ["user", "tool_calls", "tool_result"])
        XCTAssertEqual(r.turns[1].calls?.first?.name, "get_weather")
        XCTAssertEqual(r.turns[1].calls?.first?.arguments, #"{"city":"Oslo"}"#)
        XCTAssertEqual(r.turns[2].id, "call_1")
        XCTAssertEqual(r.turns[2].name, "get_weather")
        XCTAssertEqual(r.prompt, "")
        XCTAssertEqual(r.tools.count, 1)
        XCTAssertEqual(r.options.temperature, 0.3)
        XCTAssertEqual(r.options.maxTokens, 64)
        XCTAssertEqual(r.options.sampling, AfmSampling(mode: "top_k", k: 40, p: nil, seed: 7))
        XCTAssertFalse(r.stream)
        XCTAssertEqual(r.waitTimeoutSecs, 30)
        XCTAssertNil(r.outputSchema)
    }

    func testStructuredStreamFixture() throws {
        let r = try fixture("structured_stream.json")
        XCTAssertEqual(r.model, "content-tagging")
        XCTAssertTrue(r.stream)
        XCTAssertEqual(r.prompt, "Tag this.")
        XCTAssertEqual(r.options.sampling?.mode, "greedy")
        XCTAssertNil(r.waitTimeoutSecs)
        let schema = try XCTUnwrap(r.outputSchema)
        XCTAssertEqual(schema.defs.map(\.name), ["Child"])
        guard case .object(_, _, let props) = schema.root else { return XCTFail("root is not an object") }
        XCTAssertEqual(props.map(\.name), ["title", "tags", "kind", "child"])
        XCTAssertEqual(props.map(\.optional), [false, false, true, true])
    }

    func testMalformedRequestIsRejected() {
        XCTAssertThrowsError(try AfmRequest.decode(Data("{}".utf8)))
    }
}
