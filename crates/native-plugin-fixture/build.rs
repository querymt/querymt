//! Records how this crate was built, so tests can assert that a plugin was built by a
//! different compiler or with randomized type layout, and the benchmark can refuse an
//! unoptimized plugin.

use std::env;
use std::process::Command;

fn main() {
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let version = Command::new(&rustc)
        .arg("-V")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map_or_else(|| "unknown".to_string(), |v| v.trim().to_string());
    println!("cargo:rustc-env=FIXTURE_RUSTC={version}");

    let opt_level = env::var("OPT_LEVEL").unwrap_or_else(|_| "0".to_string());
    println!("cargo:rustc-env=FIXTURE_OPT_LEVEL={opt_level}");

    // `RUSTFLAGS=-Zrandomize-layout` shows up here. `scripts/rustc-randomize-layout.sh`,
    // which randomizes the workspace's crates only, passes the flag per crate instead and
    // marks the crate with `--cfg qmt_randomized_layout`, which `lib.rs` reads.
    let flags = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    let randomized = flags.contains("randomize-layout");
    println!("cargo:rustc-env=FIXTURE_RANDOMIZED_LAYOUT={randomized}");
    println!("cargo:rustc-check-cfg=cfg(qmt_randomized_layout)");

    println!("cargo:rerun-if-env-changed=RUSTC");
    println!("cargo:rerun-if-env-changed=OPT_LEVEL");
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rerun-if-changed=build.rs");
}
