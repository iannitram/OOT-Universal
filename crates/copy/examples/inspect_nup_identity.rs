use oot_copy::nup::inspect_nup_main_identity;
use std::fs::{self, File};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next().filter(|_| args.next().is_none()) else {
        eprintln!("usage: inspect_nup_identity <decrypted-nup-file>");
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
    let result = input
        .map_err(Into::into)
        .and_then(|mut file| inspect_nup_main_identity(&mut file));
    match result {
        Ok(identity) => {
            println!(
                "verified program {:016X} update v{} and raw NSO build ID prefix {:02x}{:02x}{:02x}{:02x}",
                identity.update.program_id,
                identity.update.version,
                identity.build_id[0],
                identity.build_id[1],
                identity.build_id[2],
                identity.build_id[3]
            );
            println!("This reports identity only; it does not accept or install the copy.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
