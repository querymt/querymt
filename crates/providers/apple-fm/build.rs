//! Builds the Swift shim (`swift/`) on macOS/aarch64 and links it.
//!
//! Elsewhere, or with `QMT_APPLE_FM_SKIP_SWIFT` set, nothing is built and the crate
//! compiles against `src/unavailable.rs` (no `apple_fm_shim` cfg).

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(apple_fm_shim)");
    println!("cargo:rerun-if-env-changed=QMT_APPLE_FM_SKIP_SWIFT");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=swift/Package.swift");
    println!("cargo:rerun-if-changed=swift/Sources");

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if os != "macos" || arch != "aarch64" || env::var_os("QMT_APPLE_FM_SKIP_SWIFT").is_some() {
        return;
    }

    // `swift build` targets the host architecture, so an Intel host would produce an
    // x86_64 archive the arm64 plugin cannot link.
    let host = env::var("HOST").unwrap_or_default();
    if !host.starts_with("aarch64-apple-darwin") {
        panic!(
            "qmt-apple-fm: the Swift shim must be built on an Apple silicon Mac (host is \
             {host}). Build on Apple silicon, or set QMT_APPLE_FM_SKIP_SWIFT=1 to build the \
             crate without it."
        );
    }

    let spotlight = env::var_os("CARGO_FEATURE_SPOTLIGHT").is_some();
    let sdk = capture(&["xcrun", "--show-sdk-path"]);
    if spotlight {
        let overlay = PathBuf::from(&sdk)
            .join("System/Library/Frameworks/_CoreSpotlight_FoundationModels.framework");
        if !overlay.exists() {
            panic!(
                "qmt-apple-fm: the `spotlight` feature needs the macOS 27 SDK (Xcode 27 or \
                 later), but the SDK at {sdk} has no _CoreSpotlight_FoundationModels framework. \
                 Select an Xcode with the macOS 27 SDK (xcode-select / DEVELOPER_DIR) or build \
                 without `--features spotlight`."
            );
        }
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let scratch = out_dir.join("swift-build");

    let mut cmd = Command::new("xcrun");
    cmd.args([
        "swift",
        "build",
        "-c",
        "release",
        "--product",
        "AppleFmShim",
    ])
    .arg("--package-path")
    .arg(manifest_dir.join("swift"))
    .arg("--scratch-path")
    .arg(&scratch);
    if spotlight {
        cmd.args(["-Xswiftc", "-DAPPLE_FM_SPOTLIGHT"]);
    }
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("qmt-apple-fm: could not run `xcrun swift build`: {e}"));
    if !status.success() {
        panic!(
            "qmt-apple-fm: building the Swift shim failed ({status}). The macOS build needs \
             Xcode 26 or later. Set QMT_APPLE_FM_SKIP_SWIFT=1 to build the crate without it."
        );
    }

    println!("cargo:rustc-cfg=apple_fm_shim");
    println!(
        "cargo:rustc-link-search=native={}",
        scratch.join("release").display()
    );
    println!("cargo:rustc-link-lib=static=AppleFmShim");
    // Keep every shim object and export the C interface from the cdylib, so the
    // plugin library itself carries the `afm_*` symbols (nothing else references them
    // before the Rust bridge is linked in).
    println!(
        "cargo:rustc-link-arg-cdylib=-Wl,-force_load,{}",
        scratch.join("release/libAppleFmShim.a").display()
    );
    for symbol in [
        "afm_shim_version",
        "afm_availability",
        "afm_free",
        "afm_start",
        "afm_cancel",
        "afm_release",
    ] {
        println!("cargo:rustc-link-arg-cdylib=-Wl,-exported_symbol,_{symbol}");
    }

    // The Swift runtime is the OS copy; the static library records its autolink entries.
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    let toolchain_swift = PathBuf::from(capture(&["xcrun", "--find", "swiftc"]))
        .ancestors()
        .nth(2)
        .map(|usr| usr.join("lib/swift/macosx"));
    if let Some(dir) = toolchain_swift.filter(|d| d.exists()) {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!("cargo:rustc-link-lib=framework=Foundation");
    // Weak, so the library still loads on macOS before 26.
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,FoundationModels");
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,CoreSpotlight");
    if spotlight {
        println!("cargo:rustc-link-arg=-Wl,-weak_framework,_CoreSpotlight_FoundationModels");
    }
}

fn capture(argv: &[&str]) -> String {
    let out = Command::new(argv[0])
        .args(&argv[1..])
        .output()
        .unwrap_or_else(|e| panic!("qmt-apple-fm: could not run {argv:?}: {e}"));
    if !out.status.success() {
        panic!("qmt-apple-fm: {argv:?} failed: {}", out.status);
    }
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}
