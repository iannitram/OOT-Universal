use oot_saves::{restore, run_after_verified_backup, BackupLimits, UpdateError};
use std::fs;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("oot-saves-example-{}", std::process::id()));
    let saves = root.join("saves");
    let backups = root.join("backups");
    let recovered = root.join("recovered");
    fs::create_dir(&root)?;
    fs::create_dir(&saves)?;
    fs::create_dir(&backups)?;
    fs::write(saves.join("slot.bin"), b"authored fake save bytes")?;

    let result = run_after_verified_backup(&saves, &backups, &BackupLimits::default(), || {
        // Replace this closure with the caller-owned updater.
        fs::write(saves.join("slot.bin"), b"updated authored fake bytes")?;
        Ok::<_, std::io::Error>("update completed")
    });
    match result {
        Ok(done) => println!(
            "{}; verified generation {}",
            done.value, done.receipt.generation
        ),
        Err(UpdateError::Backup(error)) => {
            eprintln!("backup rejected; update was not run: {error}")
        }
        Err(UpdateError::Update {
            backup_root,
            receipt,
            error,
        }) => {
            eprintln!("update failed: {error}; restoring {}", receipt.generation);
            fs::create_dir(&recovered)?;
            restore(&backup_root, &recovered, &BackupLimits::default())?;
            println!(
                "restored {} byte(s) from the verified backup",
                fs::metadata(recovered.join("slot.bin"))?.len()
            );
        }
    }
    let _ = fs::remove_dir_all(root);
    Ok(())
}
