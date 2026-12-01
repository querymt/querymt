//! Tests of the benchmark's case table, paths and report. They time nothing.

mod support;

use std::path::PathBuf;
use std::time::Duration;

use querymt::chat::ChatCall;
use querymt_native_plugin_fixture::bench_support::{
    BenchPath, CODEC_PAYLOADS, Case, CaseRun, OPTIMIZED_BUILD_COMMAND, Target, Workload,
    all_targets, audio, call_return, case_ids, cases, check_case, check_paths_equal, codec_cases,
    execute, history, refuse_unoptimized, text_request,
};
use querymt_native_plugin_fixture::{checksum, messages_digest};

/// The three targets, with the fixture plugin as the native one. An unoptimized plugin is fine
/// here: these tests time nothing.
async fn three_targets() -> Vec<Target> {
    let plugin = support::fixture_library();
    support::bounded("loading the three targets", all_targets(&plugin))
        .await
        .unwrap_or_else(|err| panic!("{err}"))
}

/// Runs a workload once on every path with full verification.
async fn run_everywhere(workload: Workload) -> Vec<(BenchPath, CaseRun)> {
    let mut runs = Vec::new();
    for target in three_targets().await {
        let run = execute(workload, &target, true)
            .await
            .unwrap_or_else(|err| panic!("{workload:?} failed on {}: {err}", target.path.name()));
        runs.push((target.path, run));
    }
    runs
}

fn find_case(group: &str, name: &str) -> Case {
    cases()
        .into_iter()
        .find(|case| case.group == group && case.name == name)
        .unwrap_or_else(|| panic!("no case {group}/{name}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codec_only_path_returns_in_process_results() {
    let targets = [
        Target::in_process().expect("in-process target"),
        Target::codec_only().expect("codec-only target"),
    ];
    for case in cases() {
        check_case(&case, &targets)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
    }
}

#[test]
fn formats_are_reported_side_by_side() {
    let ids: Vec<String> = codec_cases().iter().map(|case| case.id()).collect();
    for payload in CODEC_PAYLOADS {
        for format in ["msgpack", "json"] {
            for op in ["encode", "decode"] {
                let id = format!("codec/{format}/{op}_{payload}");
                assert!(ids.contains(&id), "missing {id}");
            }
        }
    }
    assert_eq!(ids.len(), CODEC_PAYLOADS.len() * 4);
}

#[test]
fn case_ids_have_the_group_path_case_form() {
    // Keeps the codec group out of the three-path table.
    assert!(case_ids().iter().all(|id| !id.starts_with("codec/")));
    assert_eq!(BenchPath::ALL.len(), 3);
}

// ---- the benchmark on the native path ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn benchmark_runs_offline_without_models() {
    // Every case runs once on all three paths using only the fixture plugin.
    let targets = three_targets().await;
    assert_eq!(targets.len(), 3);
    for case in cases() {
        let results = check_case(&case, &targets)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(results.len(), 3, "{}", case.label());
    }
}

#[test]
fn paths_are_reported_side_by_side() {
    let ids = case_ids();
    for case in cases() {
        let expected: Vec<String> = ["in_process", "codec_only", "native"]
            .iter()
            .map(|path| format!("{}/{path}/{}", case.group, case.name))
            .collect();
        let found: Vec<&String> = ids
            .iter()
            .filter(|id| {
                id.rsplit_once('/').is_some_and(|(head, name)| {
                    name == case.name && head.starts_with(&format!("{}/", case.group))
                })
            })
            .collect();
        assert_eq!(found.len(), 3, "{}: {found:?}", case.label());
        for id in &expected {
            assert_eq!(ids.iter().filter(|other| *other == id).count(), 1, "{id}");
        }
    }
    assert_eq!(ids.len(), cases().len() * 3);
}

#[test]
fn paths_return_identical_results() {
    let case = find_case("latency", "chat_small");
    let run = |digest: &str| CaseRun {
        digest: digest.into(),
        items: 1,
    };
    let agree = [
        (BenchPath::InProcess, run("a")),
        (BenchPath::CodecOnly, run("a")),
        (BenchPath::Native, run("a")),
    ];
    assert!(check_paths_equal(&case, &agree).is_ok());

    let mismatch = [
        (BenchPath::InProcess, run("a")),
        (BenchPath::CodecOnly, run("a")),
        (BenchPath::Native, run("b")),
    ];
    let err = check_paths_equal(&case, &mismatch).expect_err("a mismatch is an error");
    assert!(err.contains("latency/chat_small"), "{err}");
    assert!(err.contains("native"), "{err}");
}

#[test]
fn unoptimized_plugin_is_refused() {
    let plugin = PathBuf::from("/tmp/libfixture_debug.so");
    let err = refuse_unoptimized(&plugin, "0").expect_err("opt-level 0 is refused");
    assert!(err.contains("/tmp/libfixture_debug.so"), "{err}");
    assert!(err.contains(OPTIMIZED_BUILD_COMMAND), "{err}");
    assert!(refuse_unoptimized(&plugin, "3").is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn latency_of_a_small_chat_call() {
    let runs = run_everywhere(Workload::ChatSmall).await;
    assert_eq!(runs.len(), 3);
    assert!(
        runs[0].1.digest.starts_with("echo: ping"),
        "{:?}",
        runs[0].1
    );
    check_paths_equal(&find_case("latency", "chat_small"), &runs).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn latency_to_the_first_stream_chunk() {
    let targets = three_targets().await;
    let native = targets.last().expect("native target");
    let mut runs = Vec::new();
    for target in &targets {
        // The future resolves with the first chunk and the rest of the stream is dropped.
        let run = execute(Workload::StreamFirstChunk, target, true)
            .await
            .expect("first chunk");
        runs.push((target.path, run));
    }
    check_paths_equal(&find_case("latency", "stream_first_chunk"), &runs).unwrap();
    assert_eq!(runs[0].1.digest, format!("{:0>16}", 0));
    // The plugin's call ends, and the host keeps nothing of it. Whether it ended by cancellation
    // or by finishing its 100 chunks first depends on timing, so only the end is asserted; that
    // dropping a stream cancels it is `dropping_a_stream_stops_plugin_generation`.
    support::wait_for_stats(
        &*native.provider,
        Duration::from_secs(5),
        "the stream call to end",
        |s| s.calls_in_flight == 0,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn latency_of_creating_and_dropping_a_provider() {
    let targets = three_targets().await;
    let native = targets.last().expect("native target");
    let before = support::stats(&*native.provider).await;
    for target in &targets {
        let run = execute(Workload::OpenClose, target, true)
            .await
            .expect("open and close");
        assert_eq!(run.digest, "opened");
    }
    support::wait_for_stats(
        &*native.provider,
        Duration::from_secs(5),
        "the released provider",
        |s| s.providers_released > before.providers_released,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round_trip_with_a_long_history() {
    // `digest` makes the plugin hash roles, texts, tool calls and tool results of what it got.
    let mut messages = history(999);
    messages.extend(text_request("digest"));
    assert_eq!(messages.len(), 1000);
    let expected = format!("digest:1000:{:016x}", messages_digest(&messages));
    for target in three_targets().await {
        let output = support::bounded(
            "the chat call with 1000 messages",
            target.provider.chat(&ChatCall::new(&messages)),
        )
        .await
        .expect("chat");
        assert_eq!(
            output.text().as_deref(),
            Some(expected.as_str()),
            "path {}",
            target.path.name()
        );
    }
    // The benchmark's own case answers for all 1000 messages on every path.
    let runs = run_everywhere(Workload::History { messages: 1000 }).await;
    assert!(runs[2].1.digest.starts_with("ack:1000:"), "{:?}", runs[2].1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_thread_time_for_a_long_history() {
    // The `call_return` group's measurement, on every path: one poll issues the call, and the
    // call then still completes with the answer for all 1000 messages. Whether that first poll
    // is already ready is not asserted: the plugin may answer before `call` returns.
    let messages = history(1000);
    for target in three_targets().await {
        let path = target.path.name();
        let (_, output) = support::bounded(
            "the chat call with 1000 messages",
            call_return(&*target.provider, &messages, true),
        )
        .await;
        let output = output
            .expect("a finished call has a result")
            .unwrap_or_else(|err| panic!("chat failed on {path}: {err}"));
        let text = output.text().unwrap_or_default();
        assert!(text.starts_with("ack:1000:"), "path {path}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throughput_of_a_long_stream() {
    let runs = run_everywhere(Workload::Stream {
        chunks: 100_000,
        bytes: 16,
    })
    .await;
    for (path, run) in &runs {
        assert_eq!(run.items, 100_000, "{}", path.name());
    }
    check_paths_equal(&find_case("stream", "chunks_100000"), &runs).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throughput_of_a_stream_of_large_chunks() {
    let mut expected = 0u64;
    for index in 0..10_000u64 {
        let text = format!("{index:0>1024}");
        expected = expected.rotate_left(5) ^ checksum(text.as_bytes());
    }
    let runs = run_everywhere(Workload::Stream {
        chunks: 10_000,
        bytes: 1024,
    })
    .await;
    for (path, run) in &runs {
        assert_eq!(run.items, 10_000, "{}", path.name());
        assert_eq!(
            run.digest,
            format!("10000:{expected:016x}"),
            "{}",
            path.name()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throughput_of_sixteen_concurrent_streams() {
    let runs = run_everywhere(Workload::ConcurrentStreams {
        streams: 16,
        chunks: 10_000,
    })
    .await;
    for (path, run) in &runs {
        assert_eq!(run.items, 160_000, "{}", path.name());
    }
    check_paths_equal(&find_case("concurrent_stream", "streams_16"), &runs).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throughput_of_sixty_four_concurrent_calls() {
    let runs = run_everywhere(Workload::ConcurrentCalls { calls: 64 }).await;
    for (path, run) in &runs {
        assert_eq!(run.items, 64, "{}", path.name());
    }
    check_paths_equal(&find_case("concurrent_calls", "calls_64"), &runs).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bandwidth_of_a_large_binary_request() {
    const SIZE: usize = 16 << 20;
    let sent = audio(SIZE);
    let expected = format!("{SIZE}:{:016x}", checksum(&sent));
    let runs = run_everywhere(Workload::RequestBinary { bytes: SIZE }).await;
    for (path, run) in &runs {
        assert_eq!(run.digest, expected, "{}", path.name());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bandwidth_of_a_large_text_response() {
    const SIZE: usize = 16 << 20;
    let text: Vec<u8> = (0..SIZE).map(|i| b'a' + (i % 26) as u8).collect();
    let expected = format!("{SIZE}:{:016x}", checksum(&text));
    let runs = run_everywhere(Workload::ResponseText { bytes: SIZE }).await;
    for (path, run) in &runs {
        assert_eq!(run.digest, expected, "{}", path.name());
    }
}

#[test]
fn report_prints_tail_latency_and_bandwidth() {
    use querymt_native_plugin_fixture::bench_support::{
        mib_per_second, render_bandwidth_table, render_latency_table, summarize,
    };

    // 1..=1000 microseconds: p50 500, p90 900, p99 990, max 1000.
    let mut samples: Vec<Duration> = (1..=1000u64).rev().map(Duration::from_micros).collect();
    let summary = summarize(&mut samples);
    let faster = summarize(&mut samples.iter().map(|d| *d / 2).collect::<Vec<_>>());
    let latency = render_latency_table(&[
        ("latency/chat_small".to_string(), [faster, summary, summary]),
        ("history/messages_10".to_string(), [faster, faster, summary]),
    ]);
    let rows: Vec<&str> = latency.lines().collect();
    assert_eq!(
        rows.len(),
        4,
        "header, separator and one row per case:\n{latency}"
    );
    for column in [
        "in_process",
        "codec_only",
        "native",
        "p50 / p90 / p99 / max",
    ] {
        assert!(rows[0].contains(column), "{column} missing in {}", rows[0]);
    }
    assert!(rows[2].starts_with("| latency/chat_small |"));
    assert!(
        rows[2].contains("500.0 µs / 900.0 µs / 990.0 µs / 1.00 ms"),
        "{}",
        rows[2]
    );
    assert!(
        rows[2].contains("250.0 µs / 450.0 µs / 495.0 µs / 500.0 µs"),
        "{}",
        rows[2]
    );
    assert!(rows[3].starts_with("| history/messages_10 |"));
    // Three paths per row.
    assert_eq!(rows[2].matches(" / ").count(), 9);

    let bandwidth = render_bandwidth_table(&[(
        "bandwidth/request_binary_16MiB".to_string(),
        [
            mib_per_second(16 << 20, Duration::from_millis(10)),
            2000.0,
            1000.0,
        ],
    )]);
    let rows: Vec<&str> = bandwidth.lines().collect();
    assert_eq!(rows.len(), 3);
    assert!(rows[1].contains("---"));
    assert!(
        rows[2].contains("| 1600.0 MiB/s | 2000.0 MiB/s | 1000.0 MiB/s |"),
        "{}",
        rows[2]
    );
}
