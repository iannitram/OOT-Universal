use oot_copy::nup::verify_nup_romfs_assets;
use std::{env, fs::File, io};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("usage: verify_nup_romfs_assets <decrypted-nup-file> <portable-romfs-path>...")?;
    let requested: Vec<String> = args
        .map(|arg| arg.into_string().map_err(|_| "RomFS paths must be UTF-8"))
        .collect::<Result<_, _>>()?;
    if requested.is_empty() {
        return Err("at least one portable RomFS path is required".into());
    }
    let paths: Vec<&str> = requested.iter().map(String::as_str).collect();
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular NUP file").into());
    }
    let result = verify_nup_romfs_assets(&mut file, &paths)?;
    println!(
        "verified {} requested RomFS records ({} compressed, {} stored bytes, {} logical bytes)",
        result.asset_count,
        result.compressed_asset_count,
        result.stored_bytes,
        result.logical_bytes,
    );
    Ok(())
}
