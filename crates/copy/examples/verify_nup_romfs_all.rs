use oot_copy::nup::{verify_nup_romfs_all, FileSource, RomFsByteBudget};
use std::env;
use std::sync::atomic::AtomicBool;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("usage: verify_nup_romfs_all <decrypted-nup-file> [max-logical-bytes]")?;
    let max_logical = match args.next() {
        Some(arg) => arg
            .into_string()
            .map_err(|_| "byte budget must be UTF-8")?
            .parse::<u64>()?,
        None => RomFsByteBudget::default().max_logical_bytes,
    };
    let budget = RomFsByteBudget {
        max_stored_bytes: max_logical,
        max_logical_bytes: max_logical,
    };
    let mut source = FileSource::open(std::path::Path::new(&path))?;
    let cancel = AtomicBool::new(false);
    let result = verify_nup_romfs_all(&mut source, budget, |_| {}, &cancel)?;
    println!(
        "verified {} RomFS files ({} unique extents, {} compressed, {} stored bytes, {} logical bytes)",
        result.file_count,
        result.unique_extent_count,
        result.compressed_file_count,
        result.stored_bytes,
        result.logical_bytes,
    );
    Ok(())
}
