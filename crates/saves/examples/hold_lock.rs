//! Test helper: take the save-root lock, report it on stdout, then hold it
//! until the process is killed. Usage: `hold_lock <lock-file> <save-dir>`.

use oot_saves::SaveRootLock;
use std::io::Write;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let (Some(lock), Some(saves)) = (args.next(), args.next()) else {
        eprintln!("usage: hold_lock <lock-file> <save-dir>");
        std::process::exit(2);
    };
    let _guard = match SaveRootLock::acquire(&lock, &saves) {
        Ok(guard) => guard,
        Err(error) => {
            println!("failed: {error}");
            std::process::exit(1);
        }
    };
    println!("locked");
    let _ = std::io::stdout().flush();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
