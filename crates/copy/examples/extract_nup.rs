use oot_copy::extract::extract_nup;
use oot_copy::nup::{accept_nup_stable, FileSource};
use std::env;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let nup_path =
        PathBuf::from(args.next().ok_or(
            "usage: extract_nup <decrypted-nup-file> <dest-dir> [required-romfs-asset...]",
        )?);
    let dest_dir =
        PathBuf::from(args.next().ok_or(
            "usage: extract_nup <decrypted-nup-file> <dest-dir> [required-romfs-asset...]",
        )?);
    let required: Vec<String> = args
        .map(|arg| arg.into_string().map_err(|_| "asset paths must be UTF-8"))
        .collect::<Result<_, _>>()?;
    let required_refs: Vec<&str> = required.iter().map(String::as_str).collect();

    let mut source = FileSource::open(&nup_path)?;
    let accepted = accept_nup_stable(&mut source, &required_refs)?;
    let cancel = AtomicBool::new(false);
    let report = extract_nup(&accepted, &mut source, &dest_dir, |_| {}, &cancel)?;
    println!(
        "extracted {} ExeFS and {} RomFS files ({} written, {} verified existing, {} logical bytes); manifest: {}",
        report.exefs_files,
        report.romfs_files,
        report.extracted_files,
        report.skipped_existing_files,
        report.total_logical_bytes,
        report.manifest_path.display(),
    );
    Ok(())
}
