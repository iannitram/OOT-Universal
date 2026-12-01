use oot_copy::nup::{inspect_nup_resource_table, verify_nup_resource_table, NupMetadataError};
use std::fs::{self, File};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    let verify = args.next_if(|arg| arg == "--verify-table").is_some();
    let Some(path) = args.next().filter(|_| args.next().is_none()) else {
        eprintln!("usage: inspect_nup_resource_table [--verify-table] <decrypted-nup-file>");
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
    let result = input.map_err(NupMetadataError::from).and_then(|mut file| {
        if verify {
            let table = verify_nup_resource_table(&mut file)?;
            println!(
                "verified required resource table record for program {:016X} update v{} ({} logical bytes, {} stored bytes, inner frame {} decoded bytes)",
                table.update.program_id,
                table.update.version,
                table.logical_size,
                table.stored_size,
                table.inner_logical_size,
            );
        } else {
            let table = inspect_nup_resource_table(&mut file)?;
            println!(
                "verified required resource table metadata for program {:016X} update v{} ({} logical bytes, {} stored bytes, codec {})",
                table.update.program_id,
                table.update.version,
                table.logical_size,
                table.stored_size,
                table.codec,
            );
            println!("Table payload and inner-frame integrity require a separate check.");
        }
        Ok(())
    });

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
