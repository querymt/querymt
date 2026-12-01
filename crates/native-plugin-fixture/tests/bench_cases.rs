//! Tests of the benchmark's case table, paths and report. They time nothing.

use querymt_native_plugin_fixture::bench_support::{
    BenchPath, CODEC_PAYLOADS, Target, case_ids, cases, check_case, codec_cases,
};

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
