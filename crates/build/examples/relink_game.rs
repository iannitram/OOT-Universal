#[cfg(target_os = "linux")]
fn main() {
    use oot_build_probe::{
        build_relink_game, CompilerIdentity, GameBuildSpec, GameSandbox, TargetTriple,
        DEFAULT_SDK_REF,
    };
    use oot_copy::nup::accept_nup_file;
    use std::path::PathBuf;

    let mut args = std::env::args_os().skip(1);
    let source = PathBuf::from(
        args.next()
            .expect("pass the staged pinned source (absolute)"),
    );
    let extracted = PathBuf::from(
        args.next()
            .expect("pass the verified extracted copy root (absolute)"),
    );
    let nup_path = PathBuf::from(args.next().expect("pass the accepted NUP file (absolute)"));
    let cpm = PathBuf::from(args.next().expect("pass the prepared RX_CPM (absolute)"));
    let python = PathBuf::from(args.next().expect("pass the sandbox python (absolute)"));
    let output_root = PathBuf::from(args.next().expect("pass output root (absolute)"));
    let patch_series_digest = args
        .next()
        .expect("pass canonical patch-series SHA-256 (64 hex)")
        .into_string()
        .expect("patch_series_digest must be UTF-8");
    let compiler_line = args
        .next()
        .expect("pass validated compiler identity line")
        .into_string()
        .expect("compiler line must be UTF-8");
    let target_triple = args
        .next()
        .expect("pass validated target triple")
        .into_string()
        .expect("target triple must be UTF-8");
    let sandbox = match args.next() {
        Some(flatpak) => {
            let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
            GameSandbox::Flatpak {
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
        None => GameSandbox::Direct,
    };
    assert!(args.next().is_none(), "expected nine or ten arguments");

    let accepted = accept_nup_file(&nup_path, &[]).expect("NUP acceptance failed");
    let compiler = CompilerIdentity::new(&compiler_line).expect("invalid compiler identity");
    let target = TargetTriple::new(&target_triple).expect("invalid target triple");
    let spec = GameBuildSpec::new(
        source,
        extracted,
        cpm,
        python,
        sandbox,
        patch_series_digest,
        compiler,
        target,
    );
    let generation = build_relink_game(
        &spec,
        &accepted,
        &output_root,
        |event| println!("progress: {event:?}"),
        || false,
    )
    .expect("game build failed");
    println!("published verified generation {}", generation.display());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("the ProjectReLink game build is Linux-only");
}
