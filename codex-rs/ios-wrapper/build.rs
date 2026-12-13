// Link ios_system ahead of libSystem: its `exit`, `fork` and `abort` then serve this image.
fn main() {
    println!("cargo:rerun-if-env-changed=IOS_SYSTEM_XCFRAMEWORK");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("ios") {
        return;
    }
    let xcframework = std::env::var("IOS_SYSTEM_XCFRAMEWORK")
        .expect("IOS_SYSTEM_XCFRAMEWORK must name ios_system.xcframework");
    let slice = if std::env::var("TARGET").unwrap().ends_with("-sim") {
        "ios-arm64_x86_64-simulator"
    } else {
        "ios-arm64"
    };
    let dir = std::path::Path::new(&xcframework).join(slice);
    assert!(dir.join("ios_system.framework/ios_system").is_file(), "missing {}", dir.display());
    println!("cargo:rustc-link-search=framework={}", dir.display());
    println!("cargo:rustc-link-lib=framework=ios_system");
}
