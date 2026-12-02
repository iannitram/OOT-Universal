use oot_copy::nup::{inspect_nup_exefs_modules, NupMetadataError};
use std::fs::{self, File};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next().filter(|_| args.next().is_none()) else {
        eprintln!("usage: inspect_nup_exefs <decrypted-nup-file>");
        return ExitCode::from(2);
    };
    let result: Result<_, NupMetadataError> = fs::metadata(&path)
        .and_then(|metadata| {
            if !metadata.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "expected a regular NUP file",
                ));
            }
            File::open(&path)
        })
        .map_err(NupMetadataError::from)
        .and_then(|mut file| inspect_nup_exefs_modules(&mut file));
    match result {
        Ok(census) => {
            println!(
                "verified ExeFS modules: {} (compressed: {}, main.npdm: {})",
                census.module_count, census.compressed_module_count, census.npdm_present
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
