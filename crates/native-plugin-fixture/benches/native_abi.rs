//! Benchmark of the native plugin interface.
//!
//! Every case outside the `codec` group runs on the `in_process`, `codec_only` and `native`
//! paths and is named `<group>/<path>/<case>`. The `codec` group compares MessagePack and JSON
//! on the same payloads and needs no plugin.
//!
//! Run with `cargo bench -p querymt-native-plugin-fixture --features bench-support --bench native_abi`.
//! Add `-- --test` to run every case once, with the result equality checks, without timing.

use std::hint::black_box;
use std::pin::pin;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use querymt::LLMProvider;
use querymt::chat::ChatCall;
use querymt_native_plugin_fixture::bench_support::{
    CODEC_PAYLOADS, Case, CaseThroughput, CodecFixture, CodecOp, Format, Target, Workload,
    all_targets, cases, check_case, execute_prepared, fixture_library, history,
    poll_once_is_pending, require_optimized_plugin,
};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("benchmark runtime")
}

/// Stops the run with a message; a benchmark that cannot be trusted reports no timings.
fn stop(message: &str) -> ! {
    eprintln!("error: {message}");
    std::process::exit(1);
}

/// One target per path, in report order. Stops when the plugin cannot be found or loaded, or
/// was built without optimizations.
async fn build_targets() -> Vec<Target> {
    let plugin = fixture_library().unwrap_or_else(|err| stop(&err));
    let targets = all_targets(&plugin).await.unwrap_or_else(|err| stop(&err));
    let native = targets.last().expect("the native target is last");
    if let Err(err) = require_optimized_plugin(native, &plugin).await {
        stop(&err);
    }
    targets
}

/// Time on the calling thread until a chat call first yields, summed over `iters` calls.
async fn call_return_time(
    provider: &dyn LLMProvider,
    messages: &[querymt::chat::ChatMessage],
    iters: u64,
) -> Duration {
    let mut total = Duration::ZERO;
    for _ in 0..iters {
        let call = ChatCall::new(messages);
        let future = provider.chat(&call);
        let mut future = pin!(future);
        let start = Instant::now();
        let pending = poll_once_is_pending(&mut future);
        total += start.elapsed();
        black_box(pending);
    }
    total
}

fn bench_cases(c: &mut Criterion, rt: &tokio::runtime::Runtime, targets: &[Target]) {
    let all = cases();
    let mut groups: Vec<&'static str> = all.iter().map(|case| case.group).collect();
    groups.dedup();
    for group_name in groups {
        let mut group = c.benchmark_group(group_name);
        for case in all.iter().filter(|case| case.group == group_name) {
            // The equality check runs on all three paths before any timing: a path that
            // disagrees aborts the run.
            if let Err(err) = rt.block_on(check_case(case, targets)) {
                stop(&err);
            }
            match case.throughput() {
                Some(CaseThroughput::Elements(n)) => group.throughput(Throughput::Elements(n)),
                Some(CaseThroughput::Bytes(n)) => group.throughput(Throughput::Bytes(n)),
                None => &mut group,
            };
            if case.is_large() {
                group.sample_size(10);
                group.measurement_time(Duration::from_secs(10));
            } else {
                group.sample_size(100);
                group.measurement_time(Duration::from_secs(5));
            }
            for target in targets {
                bench_one(&mut group, rt, case, target);
            }
        }
        group.finish();
    }
}

fn bench_one(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    rt: &tokio::runtime::Runtime,
    case: &Case,
    target: &Target,
) {
    let id = BenchmarkId::new(target.path.name(), &case.name);
    let workload = case.workload;
    match workload {
        Workload::CallReturn { messages } => {
            // Payloads are built outside the timed closure.
            let messages = history(messages);
            let messages = &messages;
            let provider = &*target.provider;
            group.bench_function(id, |b| {
                b.to_async(rt)
                    .iter_custom(|iters| call_return_time(provider, messages, iters));
            });
        }
        _ => {
            // The payload is built once, outside the timed closure.
            let payload = workload.prepare();
            let payload = &payload;
            group.bench_function(id, |b| {
                b.to_async(rt).iter(|| async {
                    black_box(
                        execute_prepared(black_box(workload), black_box(payload), target, false)
                            .await
                            .expect("case run"),
                    )
                });
            });
        }
    }
}

fn bench_codec(c: &mut Criterion) {
    let mut group = c.benchmark_group("codec");
    for payload in CODEC_PAYLOADS {
        let fixture = CodecFixture::new(payload);
        group.throughput(Throughput::Bytes(fixture.payload_bytes));
        for format in Format::ALL {
            for op in CodecOp::ALL {
                let id = BenchmarkId::new(format.name(), format!("{}_{payload}", op.name()));
                match op {
                    CodecOp::Encode => group.bench_function(id, |b| {
                        b.iter(|| black_box(fixture.encode(black_box(format))));
                    }),
                    CodecOp::Decode => group.bench_function(id, |b| {
                        b.iter(|| black_box(fixture.decode(black_box(format))));
                    }),
                };
            }
        }
    }
    group.finish();
}

fn native_abi(c: &mut Criterion) {
    let rt = runtime();
    let targets = rt.block_on(build_targets());
    bench_cases(c, &rt, &targets);
    bench_codec(c);
}

criterion_group!(benches, native_abi);
criterion_main!(benches);
