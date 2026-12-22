use std::{fs, path::Path};

use sha2::{Digest, Sha256};

/// Assets grouped by the manifest that pins them
/// (`<dir>/MANIFEST.sha256`).
const ASSET_GROUPS: [(&str, &str); 2] = [
    ("assets/face", "assets/face/MANIFEST.sha256"),
    ("assets/lens", "assets/lens/MANIFEST.sha256"),
];

const ASSETS: [(&str, &str); 5] = [
    (
        "assets/face/face_detection_yunet_2023mar.onnx",
        "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
    ),
    (
        "assets/face/face_recognition_sface_2021dec.onnx",
        "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
    ),
    (
        "assets/face/LICENSE-YUNET",
        "c83b8120c50ccbd4c4f96edf53141bdd566ebb8f8e9227e415326aa1b1aba958",
    ),
    (
        "assets/face/LICENSE-SFACE",
        "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
    ),
    (
        "assets/lens/powershot_v1.json",
        "db250a329effaa914dfa878283f05bf7b384c876db362504af8659a54103bebe",
    ),
];

fn main() {
    let manifests: std::collections::HashMap<&str, String> = ASSET_GROUPS
        .iter()
        .map(|(dir, manifest_path)| {
            println!("cargo:rerun-if-changed={manifest_path}");
            let content = fs::read_to_string(Path::new(manifest_path)).unwrap_or_else(|error| {
                panic!("required packaged asset manifest {manifest_path} is missing: {error}")
            });
            (*dir, content)
        })
        .collect();
    for (path, expected) in ASSETS {
        println!("cargo:rerun-if-changed={path}");
        let bytes = fs::read(Path::new(path))
            .unwrap_or_else(|error| panic!("required packaged asset {path} is missing: {error}"));
        let actual = hex::encode(Sha256::digest(&bytes));
        assert_eq!(
            actual, expected,
            "packaged asset {path} failed pinned SHA-256 validation"
        );
        let file_name = Path::new(path).file_name().unwrap().to_string_lossy();
        let dir = Path::new(path).parent().unwrap().to_string_lossy();
        let manifest = manifests
            .get(dir.as_ref())
            .unwrap_or_else(|| panic!("no asset manifest declared for {path}"));
        assert!(
            manifest
                .lines()
                .any(|line| line == format!("{expected}  {file_name}")),
            "packaged asset manifest is missing the pinned entry for {file_name}"
        );
    }
    embed_windows_icon();
    configure_windows_stack();
    link_libimobiledevice();
}

/// Links `libimobiledevice-1.0` on Unix when the `afc` feature is enabled,
/// resolving library search paths through `pkg-config` so both Linux system
/// installs and macOS Homebrew prefixes work without extra build crates.
fn link_libimobiledevice() {
    if std::env::var_os("CARGO_FEATURE_AFC").is_none()
        || std::env::var_os("CARGO_CFG_UNIX").is_none()
    {
        return;
    }
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_LIBDIR");
    if let Ok(output) = std::process::Command::new("pkg-config")
        .args(["--libs", "libimobiledevice-1.0"])
        .output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for token in stdout.split_whitespace() {
            if let Some(dir) = token.strip_prefix("-L") {
                println!("cargo:rustc-link-search=native={dir}");
            } else if let Some(lib) = token.strip_prefix("-l") {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
        return;
    }
    println!("cargo:rustc-link-lib=imobiledevice-1.0");
}

/// Gives Windows MSVC executables an 8 MiB main-thread stack matching Linux
/// and macOS defaults (MSVC defaults to 1 MiB, which overflows on deep Win32
/// `WndProc` -> `winio` async state machine frames).
fn configure_windows_stack() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=rekesz=/STACK:8388608");
    }
}

/// Embeds the app icon into Windows executables. The Windows executable loads
/// the window and taskbar icon from icon resource 1, the id `set_icon`
/// assigns. Regenerate the .ico with scripts/generate-app-icon.py.
fn embed_windows_icon() {
    const ICON: &str = "assets/icon/rekesz.ico";
    println!("cargo:rerun-if-changed={ICON}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        compile_windows_icon(ICON);
    }
}

/// `winresource` is only a build dependency of Windows builds (see Cargo.toml):
/// it drives the Windows SDK resource compiler.
#[cfg(windows)]
fn compile_windows_icon(icon: &str) {
    winresource::WindowsResource::new()
        .set_icon(icon)
        .compile()
        .unwrap_or_else(|error| panic!("cannot embed the Windows app icon {icon}: {error}"));
}

#[cfg(not(windows))]
fn compile_windows_icon(icon: &str) {
    println!(
        "cargo:warning=skipping Windows icon embedding ({icon}) when cross-compiling from a non-Windows host"
    );
}
