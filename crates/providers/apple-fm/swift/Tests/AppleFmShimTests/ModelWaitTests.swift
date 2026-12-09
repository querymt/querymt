import XCTest
@testable import AppleFmShim

final class ModelWaitTests: XCTestCase {
    func testRequestWaitsForTheModel() async throws {
        var polls = 0
        var slept: [Double] = []
        try await ModelWait.ensureReady(
            timeout: 300,
            interval: 2,
            check: {
                polls += 1
                return polls < 3 ? .notReady("downloading") : .ready
            },
            sleep: { slept.append($0) })
        XCTAssertEqual(polls, 3)
        XCTAssertEqual(slept, [2, 2])
    }

    func testWaitTimesOut() async {
        do {
            try await ModelWait.ensureReady(
                timeout: 5, interval: 2, check: { .notReady("downloading") }, sleep: { _ in })
            XCTFail("expected a timeout")
        } catch let error as AfmError {
            XCTAssertEqual(error.kind, .notReady)
            XCTAssertTrue(error.message.contains("did not become ready within 5 s"))
        } catch {
            XCTFail("unexpected \(error)")
        }
    }

    func testUnavailableIsNotWaitedFor() async {
        do {
            try await ModelWait.ensureReady(
                timeout: 5, check: { .unavailable("off") }, sleep: { _ in XCTFail("slept") })
            XCTFail("expected an error")
        } catch let error as AfmError {
            XCTAssertEqual(error.kind, .unavailable)
        } catch {
            XCTFail("unexpected \(error)")
        }
    }

    func testCancelledWhileWaiting() async {
        // The real sleep throws CancellationError as soon as the task is cancelled.
        let task = Task {
            try await ModelWait.ensureReady(timeout: 3600, interval: 60, check: { .notReady("x") })
        }
        try? await Task.sleep(nanoseconds: 100_000_000)
        let started = Date()
        task.cancel()
        do {
            try await task.value
            XCTFail("expected cancellation")
        } catch is CancellationError {
            XCTAssertLessThan(Date().timeIntervalSince(started), 2)
        } catch {
            XCTFail("unexpected \(error)")
        }
    }
}
