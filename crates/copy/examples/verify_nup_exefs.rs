use oot_copy::nup::verify_nup_exefs;
use std::{env, fs::File, io};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args_os()
        .nth(1)
        .ok_or("usage: verify_nup_exefs <decrypted-nup-file>")?;
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular NUP file").into());
    }
    let result = verify_nup_exefs(&mut file)?;
    println!("verified {} ExeFS NSO modules ({} compressed, {} stored bytes, {} logical bytes; main.npdm present: {}, validated: {})", result.module_count, result.compressed_module_count, result.stored_bytes, result.logical_bytes, result.npdm_present, result.npdm_validated);
    Ok(())
}
