fn main() {
    println!("cargo:rerun-if-changed=ui");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if matches!(target_os.as_str(), "android" | "ios") {
        return;
    }
    let is_debug = std::env::var("PROFILE").is_ok_and(|p| p == "debug");
    let config = slint_build::CompilerConfiguration::new().with_debug_info(is_debug);
    slint_build::compile_with_config("ui/main.slint", config)
        .expect("failed to compile launcher Slint UI");
}
