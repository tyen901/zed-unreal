fn main() {
    #[cfg(windows)]
    if std::env::var("TARGET").is_ok_and(|target| target.starts_with("wasm32-")) {
        build_windows_companion();
    }
}

#[cfg(windows)]
fn build_windows_companion() {
    use std::{env, path::Path, process::Command};

    // Zed's normal dev-extension build owns both components. No native build on project open.
    for path in [
        "tools/Cargo.toml",
        "tools/Cargo.lock",
        "tools/src",
        "languages/unreal-project/tasks.json",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools");
    let status = Command::new(env::var_os("CARGO").expect("Cargo is compiling the extension"))
        .args([
            "build",
            "--locked",
            "--release",
            "--jobs",
            "2",
            "--target-dir",
        ])
        .arg(tools.join("target"))
        .current_dir(&tools)
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .status()
        .expect("Start the native Unreal workspace tool build");
    assert!(status.success(), "Build the native Unreal workspace tool");
    assert!(
        tools.join("target/release/zed-unreal.exe").is_file(),
        "The Windows tool needs Cargo's native host target"
    );
}
