#[cfg(windows)]
fn main() {
    use oot_build_probe::{build_relink_dll, BuildConfig};
    use std::path::PathBuf;

    let mut args = std::env::args_os().skip(1);
    let compiler = PathBuf::from(args.next().expect("pass absolute clang.exe path"));
    let repository = PathBuf::from(args.next().expect("pass absolute repository root"));
    let output_root = PathBuf::from(args.next().expect("pass output root"));
    assert!(args.next().is_none(), "expected three arguments");
    let generation = build_relink_dll(
        &BuildConfig {
            compiler,
            output_root,
        },
        &repository,
        || false,
    )
    .expect("ReLink DLL build failed");
    println!("published verified generation {}", generation.display());
}

#[cfg(not(windows))]
fn main() {
    panic!("the ProjectReLink DLL probe is Windows-only");
}
