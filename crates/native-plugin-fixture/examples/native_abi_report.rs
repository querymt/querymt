//! Prints the latency and bandwidth report of the native plugin interface as Markdown.
//!
//! Run with
//! `cargo run --release -p querymt-native-plugin-fixture --features bench-support --example native_abi_report`.
//! For every `latency`, `history` and `call_return` case and path it prints p50, p90, p99 and
//! the maximum over 1000 calls; for every `bandwidth` case and path it prints MiB per second.

use querymt_native_plugin_fixture::bench_support::{REPORT_CALLS, fixture_library, run_report};

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("report runtime");
    let result =
        fixture_library().and_then(|plugin| runtime.block_on(run_report(&plugin, REPORT_CALLS)));
    match result {
        Ok(report) => println!("{report}"),
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}
