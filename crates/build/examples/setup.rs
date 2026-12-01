use oot_build_probe::{setup::SetupRunner, BuildConfig};
use oot_contracts::CopyIdentity;
use std::{env, path::PathBuf};

fn main() {
    let mut args = env::args_os().skip(1);
    let identity = CopyIdentity::new(
        &args.next().expect("pass program ID").to_string_lossy(),
        &args.next().expect("pass version").to_string_lossy(),
        &args.next().expect("pass build ID").to_string_lossy(),
    )
    .expect("invalid copy identity");
    let fixture_root = PathBuf::from(args.next().expect("pass authored fixture directory"));
    let compiler = PathBuf::from(args.next().expect("pass compiler path"));
    let output_root = PathBuf::from(args.next().expect("pass output directory"));
    assert!(args.next().is_none(), "expected exactly six arguments");

    let mut runner = SetupRunner::new();
    let result = runner
        .run(
            &identity,
            &fixture_root,
            &BuildConfig {
                compiler,
                output_root,
            },
            || false,
            |state| println!("{state:?}"),
        )
        .expect("setup failed");
    println!(
        "published attempt {} at {}",
        result.attempt,
        result.generation.display()
    );
}
