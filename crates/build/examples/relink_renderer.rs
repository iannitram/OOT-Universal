#[cfg(target_os = "linux")]
fn main() {
    use oot_build_probe::{
        build_relink_renderer, RendererBuildSpec, RendererSandbox, DEFAULT_SDK_REF,
    };
    use std::path::PathBuf;
    let mut args = std::env::args_os().skip(1);
    let source = PathBuf::from(
        args.next()
            .expect("pass the staged pinned source (absolute)"),
    );
    let cpm = PathBuf::from(args.next().expect("pass the prepared RX_CPM (absolute)"));
    let python = PathBuf::from(args.next().expect("pass the sandbox python (absolute)"));
    let output_root = PathBuf::from(args.next().expect("pass output root (absolute)"));
    // Optional: an absolute flatpak path runs the user SDK sandbox; without it the worker
    // runs directly and the caller must already be inside the SDK with the network unshared.
    let sandbox = match args.next() {
        Some(flatpak) => {
            let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
            RendererSandbox::Flatpak {
                flatpak: PathBuf::from(flatpak),
                data_home: std::env::var_os("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".local/share")),
                home,
                runtime_dir: PathBuf::from(
                    std::env::var_os("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR"),
                ),
                sdk_ref: DEFAULT_SDK_REF.to_owned(),
            }
        }
        None => RendererSandbox::Direct,
    };
    assert!(args.next().is_none(), "expected four or five arguments");
    let spec = RendererBuildSpec::new(source, cpm, python, sandbox);
    let generation =
        build_relink_renderer(&spec, &output_root, || false).expect("renderer build failed");
    println!("published verified generation {}", generation.display());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("the ProjectReLink renderer build is Linux-only");
}
