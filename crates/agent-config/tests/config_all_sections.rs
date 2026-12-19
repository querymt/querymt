//! A file that uses every section loads to the configuration recorded in
//! `tests/fixtures/config-all-sections.json` (a copy of
//! `openspec/changes/split-runtime-into-kernel-and-extensions/baseline/`
//! `config-all-sections.json`, written by task 1.4), and an unknown key gives
//! the recorded error. Uses the public API of the package only.

use querymt_agent_config::config::{Config, ConfigSource, load_config};

const FIXTURE: &str = include_str!("fixtures/config-all-sections.json");

fn fixture() -> serde_json::Value {
    serde_json::from_str(FIXTURE).expect("the fixture is JSON")
}

#[tokio::test]
async fn configuration_with_every_section() {
    let fixture = fixture();
    let source = fixture["source"].as_str().expect("source");
    let unknown_key_source = fixture["unknown_key_source"]
        .as_str()
        .expect("unknown_key_source");

    let config = load_config(ConfigSource::Toml(source.into()))
        .await
        .expect("a file with every section loads");
    let Config::Single(single) = &config else {
        panic!("expected a single-agent configuration");
    };
    let effective: Vec<String> = format!("{single:#?}").lines().map(str::to_owned).collect();
    let expected: Vec<String> = fixture["effective"]
        .as_array()
        .expect("effective")
        .iter()
        .map(|line| line.as_str().expect("a line").to_owned())
        .collect();
    assert_eq!(effective, expected);

    let error = load_config(ConfigSource::Toml(unknown_key_source.into()))
        .await
        .expect_err("an unknown key is rejected");
    assert_eq!(
        format!("{error:#}"),
        fixture["unknown_key_error"].as_str().expect("error")
    );
}
