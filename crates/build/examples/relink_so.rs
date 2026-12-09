#[cfg(target_os = "linux")]
fn main() {
    use oot_build_probe::{build_relink_so, BuildConfig};
    use std::path::PathBuf;
    let mut args = std::env::args_os().skip(1);
    let compiler = PathBuf::from(args.next().expect("pass absolute clang path"));
    let repository = PathBuf::from(args.next().expect("pass absolute repository root"));
    let output_root = PathBuf::from(args.next().expect("pass output root"));
    assert!(args.next().is_none(), "expected three arguments");
    let generation = build_relink_so(
        &BuildConfig {
            compiler,
            output_root,
        },
        &repository,
        || false,
    )
    .expect("ReLink SO build failed");
    println!("published verified generation {}", generation.display());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("the ProjectReLink SO probe is Linux-only");
}
