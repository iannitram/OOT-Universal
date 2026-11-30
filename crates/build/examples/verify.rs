use std::path::PathBuf;

use oot_build_probe::verify_generation;

fn main() {
    let generation = PathBuf::from(std::env::args_os().nth(1).expect("pass generation path"));
    assert!(
        std::env::args_os().nth(2).is_none(),
        "expected one argument"
    );
    let record = verify_generation(&generation).expect("artifact verification failed");
    println!(
        "verified {} bytes ({})",
        record.executable_size, record.fixture_id
    );
}
