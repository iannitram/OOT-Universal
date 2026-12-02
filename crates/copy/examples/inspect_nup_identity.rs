use oot_copy::nup::{
    inspect_nup_main_identity, verify_nup_main_record, NupMainIdentity, NupMetadataError,
};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let verify_main = first.as_deref() == Some(OsStr::new("--verify-main"));
    let path = if verify_main { args.next() } else { first };
    let Some(path) = path.filter(|_| args.next().is_none()) else {
        eprintln!("usage: inspect_nup_identity [--verify-main] <decrypted-nup-file>");
        return ExitCode::from(2);
    };
    let input = fs::metadata(&path).and_then(|metadata| {
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "expected a regular NUP file",
            ));
        }
        File::open(&path)
    });
    let result: Result<(NupMainIdentity, Option<u64>), NupMetadataError> =
        input.map_err(NupMetadataError::from).and_then(|mut file| {
            if verify_main {
                verify_nup_main_record(&mut file)
                    .map(|verification| (verification.identity, Some(verification.logical_size)))
            } else {
                inspect_nup_main_identity(&mut file).map(|identity| (identity, None))
            }
        });
    match result {
        Ok((identity, logical_size)) => {
            println!(
                "verified program {:016X} update v{} and NSO build ID prefix {:02x}{:02x}{:02x}{:02x}",
                identity.update.program_id,
                identity.update.version,
                identity.build_id[0],
                identity.build_id[1],
                identity.build_id[2],
                identity.build_id[3]
            );
            if let Some(size) = logical_size {
                println!("verified {size} decoded bytes and matched the NUP file SHA-256");
            }
            println!("Asset validation is required before installation.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
