use oot_copy::nup::inspect_nup_resource_table;
use std::fs::{self, File};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next().filter(|_| args.next().is_none()) else {
        eprintln!("usage: inspect_nup_resource_table <decrypted-nup-file>");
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
    match input
        .map_err(oot_copy::nup::NupMetadataError::from)
        .and_then(|mut file| inspect_nup_resource_table(&mut file))
    {
        Ok(table) => {
            println!(
                "verified required resource table metadata for program {:016X} update v{} ({} logical bytes, {} stored bytes, codec {})",
                table.update.program_id,
                table.update.version,
                table.logical_size,
                table.stored_size,
                table.codec
            );
            println!("Table payload and inner-frame integrity require a separate check.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
