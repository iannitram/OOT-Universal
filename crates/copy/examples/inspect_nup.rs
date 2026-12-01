use oot_copy::nup::inspect_nup_update;
use std::fs::{self, File};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next().filter(|_| args.next().is_none()) else {
        eprintln!("usage: inspect_nup <decrypted-nup-file>");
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
        .and_then(|mut file| inspect_nup_update(&mut file));
    match result {
        Ok(update) => {
            println!(
                "metadata matches program {:016X} update v{} (title {})",
                update.program_id, update.version, update.title_index
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
