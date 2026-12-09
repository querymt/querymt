import XCTest
@testable import AppleFmShim

final class SnapshotDifferTests: XCTestCase {
    func testCumulativeSnapshotsEmitOnlyTheSuffix() {
        var differ = SnapshotDiffer()
        XCTAssertEqual(differ.next("Hel"), "Hel")
        XCTAssertEqual(differ.next("Hello, "), "lo, ")
        XCTAssertEqual(differ.next("Hello, world"), "world")
    }

    func testIdenticalAndEmptySnapshotsEmitNothing() {
        var differ = SnapshotDiffer()
        XCTAssertEqual(differ.next(""), "")
        XCTAssertEqual(differ.next("abc"), "abc")
        XCTAssertEqual(differ.next("abc"), "")
        XCTAssertEqual(differ.next(""), "")
        XCTAssertEqual(differ.next("abcd"), "d")
        XCTAssertEqual(differ.mismatches, 0)
    }

    func testRealStreamLengthsReassemble() {
        // Snapshot lengths seen in the spike: 73,117,171,171,214,214,214.
        let full = String(repeating: "word ", count: 43)
        var differ = SnapshotDiffer()
        var out = ""
        for n in [73, 117, 171, 171, 214, 214, 214] {
            out += differ.next(String(full.prefix(n)))
        }
        XCTAssertEqual(out, String(full.prefix(214)))
    }

    func testNonPrefixSnapshotSendsTheSuffixPastTheCommonPrefixAndWarns() {
        var warned = 0
        var differ = SnapshotDiffer(onMismatch: { warned += 1 })
        XCTAssertEqual(differ.next("abc"), "abc")
        // Designed behaviour (DEV-5): the suffix past the common prefix, plus a warning.
        XCTAssertEqual(differ.next("axc"), "xc")
        XCTAssertEqual(warned, 1)
        XCTAssertEqual(differ.mismatches, 1)
        // The differ then follows the new snapshot.
        XCTAssertEqual(differ.next("axcd"), "d")
    }

    func testShorterSnapshotKeepsTheLongerEmittedText() {
        var differ = SnapshotDiffer()
        XCTAssertEqual(differ.next("abc"), "abc")
        XCTAssertEqual(differ.next("ab"), "")
        XCTAssertEqual(differ.next("abc"), "")
        XCTAssertEqual(differ.next("abcd"), "d")
    }

    func testMultiScalarCharactersDoNotSplit() {
        var differ = SnapshotDiffer()
        XCTAssertEqual(differ.next("héllo 👍"), "héllo 👍")
        XCTAssertEqual(differ.next("héllo 👍🏽"), "\u{1F3FD}")
    }
}

final class ProxyRecorderTests: XCTestCase {
    func testOneToolCallPerTurn() {
        let recorder = ToolCallRecorder()
        XCTAssertNil(recorder.call)
        XCTAssertTrue(recorder.record(name: "get_weather", arguments: "{\"city\":\"Oslo\"}"))
        XCTAssertFalse(recorder.record(name: "get_time", arguments: "{}"))
        XCTAssertEqual(recorder.call?.name, "get_weather")
        XCTAssertTrue(recorder.call?.id.hasPrefix("call_") ?? false)
    }

    func testConcurrentInvocationsRecordExactlyOneCall() async {
        let recorder = ToolCallRecorder()
        let winners = await withTaskGroup(of: Bool.self) { group -> Int in
            for i in 0..<200 {
                group.addTask { recorder.record(name: "tool\(i)", arguments: "{}") }
            }
            var count = 0
            for await won in group where won { count += 1 }
            return count
        }
        XCTAssertEqual(winners, 1)
        XCTAssertNotNil(recorder.call)
    }

    func testSourceCollectorOrdersAndDeduplicates() {
        let collector = SourceCollector()
        ["/a", "/b", "/a", "", "/c"].forEach { collector.add($0) }
        collector.add(nil)
        XCTAssertEqual(collector.values, ["/a", "/b", "/c"])
    }
}

/// Stand-ins for the framework's error types: the classifier matches by type and case name.
enum Fake {
enum GenerationError: Error { case exceededContextWindowSize(String), rateLimited(String), concurrentRequests(String),
    guardrailViolation(String), refusal(String, String), unsupportedLanguageOrLocale(String),
    unsupportedGuide(String), decodingFailure(String), assetsUnavailable(String) }
enum LanguageModelError: Error { case contextSizeExceeded(Int), rateLimited(Int), guardrailViolation(Int),
    refusal(Int), unsupportedLanguageOrLocale(Int), unsupportedGenerationGuide(Int), timeout(Int) }
}
struct SomeOtherError: Error {}

final class ErrorMappingTests: XCTestCase {
    private func failure(_ error: Error) -> AfmError? {
        if case .failure(let e) = classify(error) { return e }
        return nil
    }

    func testGenerationErrorFamily() {
        XCTAssertEqual(failure(Fake.GenerationError.exceededContextWindowSize("x"))?.kind, .contextWindow)
        XCTAssertEqual(failure(Fake.GenerationError.rateLimited("x"))?.kind, .rateLimited)
        XCTAssertEqual(failure(Fake.GenerationError.concurrentRequests("x"))?.kind, .rateLimited)
        XCTAssertEqual(failure(Fake.GenerationError.unsupportedLanguageOrLocale("x"))?.kind, .invalidRequest)
        XCTAssertTrue(failure(Fake.GenerationError.unsupportedLanguageOrLocale("x"))!.message
            .contains("language or locale is not supported"))
        XCTAssertEqual(failure(Fake.GenerationError.unsupportedGuide("x"))?.kind, .invalidRequest)
        XCTAssertEqual(failure(Fake.GenerationError.decodingFailure("x"))?.kind, .provider)
        XCTAssertEqual(failure(Fake.GenerationError.assetsUnavailable("x"))?.kind, .provider)
        XCTAssertEqual(classify(Fake.GenerationError.guardrailViolation("x")).isContentFilter, true)
        XCTAssertEqual(classify(Fake.GenerationError.refusal("e", "x")).isContentFilter, true)
    }

    func testLanguageModelErrorFamily() {
        XCTAssertEqual(failure(Fake.LanguageModelError.contextSizeExceeded(1))?.kind, .contextWindow)
        XCTAssertEqual(failure(Fake.LanguageModelError.rateLimited(1))?.kind, .rateLimited)
        XCTAssertEqual(failure(Fake.LanguageModelError.unsupportedLanguageOrLocale(1))?.kind, .invalidRequest)
        XCTAssertEqual(failure(Fake.LanguageModelError.unsupportedGenerationGuide(1))?.kind, .invalidRequest)
        XCTAssertEqual(failure(Fake.LanguageModelError.timeout(1))?.kind, .provider)
        XCTAssertEqual(classify(Fake.LanguageModelError.guardrailViolation(1)).isContentFilter, true)
        XCTAssertEqual(classify(Fake.LanguageModelError.refusal(1)).isContentFilter, true)
    }

    func testCancellationAndOtherErrors() {
        XCTAssertEqual(failure(CancellationError())?.kind, .cancelled)
        XCTAssertEqual(failure(SomeOtherError())?.kind, .provider)
        XCTAssertEqual(failure(AfmError(.notReady, "m")), AfmError(.notReady, "m"))
    }

}

extension ErrorClass {
    var isContentFilter: Bool {
        if case .contentFilter = self { return true }
        return false
    }
}
