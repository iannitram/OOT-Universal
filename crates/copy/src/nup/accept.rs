//! One-pass acceptance of a NUP and the unforgeable [`AcceptedCopy`] token.
//!
//! [`accept_nup`] checks the TOC once and runs title selection, the selected
//! ExeFS (every module, the main build ID and the mandatory `main.npdm`) and
//! the selected `RESTBL` on that one snapshot. A second, different TOC can
//! therefore never influence the result.

use super::{
    compressed, read_checked_toc_snapshot, resource_table, romfs_all, selected_update,
    verify_exefs_in_snapshot, verify_resource_table_in_snapshot, NupMainIdentity, NupMetadataError,
    NupRomFsAllVerification, NupUpdate, ResourceTableContentsSummary, RomFsByteBudget,
    RomFsVerifyProgress, ROMFS_TABLE_NAME,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

const DIGEST_DOMAIN: &[u8] = b"OOT-Universal accepted copy v1\0";

/// Which selected directory an accepted record belongs to.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum AcceptedArea {
    ExeFs,
    RomFs,
}

/// One verified file record: its name, sizes and SHA-256 from the NUP record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedRecord {
    pub area: AcceptedArea,
    pub name: String,
    pub logical_size: u64,
    pub stored_size: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AcceptedSourceRecord {
    pub path: String,
    pub offset: u64,
    pub logical_size: u64,
    pub stored_size: u64,
    pub codec: u8,
    pub sha256: [u8; 32],
}

/// Proof that one NUP was accepted in a single pass.
///
/// The private field and the lack of any public constructor mean the only way
/// to obtain one is [`accept_nup`] (or its `_with_options` / `_stable` / `_file`
/// variants). It records the checked TOC digest and package size, the selected
/// update, the verified main identity, every verified ExeFS and `RESTBL`
/// record, the whole-RomFS verification summary and records, and a canonical
/// digest over all of them, plus the sorted, de-duplicated required asset
/// paths that the `RESTBL` was checked against.
///
/// The doctests below each fail for exactly one reason: the private field.
/// The control compiles, so the failing ones cannot be failing for a typo.
///
/// ```
/// fn control(c: oot_copy::nup::AcceptedCopy) -> [u8; 32] {
///     c.accepted_digest()
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn read_private(c: oot_copy::nup::AcceptedCopy) {
///     let _ = c._private;
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn forge_digest(mut c: oot_copy::nup::AcceptedCopy) {
///     c.accepted_digest = [0; 32];
/// }
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedCopy {
    toc_sha256: [u8; 32],
    package_size: u64,
    update: NupUpdate,
    identity: NupMainIdentity,
    records: Vec<AcceptedRecord>,
    resource_table: ResourceTableContentsSummary,
    required_assets: Vec<String>,
    romfs: NupRomFsAllVerification,
    romfs_records: Vec<AcceptedRecord>,
    exefs_sources: Vec<AcceptedSourceRecord>,
    romfs_sources: Vec<AcceptedSourceRecord>,
    accepted_digest: [u8; 32],
    _private: (),
}

impl AcceptedCopy {
    /// SHA-256 of the one TOC snapshot every check ran against.
    pub fn toc_sha256(&self) -> [u8; 32] {
        self.toc_sha256
    }

    /// Physical size of the accepted package in bytes.
    pub fn package_size(&self) -> u64 {
        self.package_size
    }

    /// The selected supported update.
    pub fn update(&self) -> NupUpdate {
        self.update
    }

    /// The verified supported program, update and main build ID.
    pub fn identity(&self) -> NupMainIdentity {
        self.identity
    }

    /// Verified ExeFS and `RESTBL` records, sorted by area then name.
    pub fn records(&self) -> &[AcceptedRecord] {
        &self.records
    }

    /// Census of the verified `RESTBL` contents.
    pub fn resource_table(&self) -> ResourceTableContentsSummary {
        self.resource_table
    }

    /// The required asset paths the `RESTBL` was verified to list, sorted and
    /// de-duplicated. Empty means the asset gate was not asked to check any.
    pub fn required_assets(&self) -> &[String] {
        &self.required_assets
    }

    /// Whole-RomFS verification summary and canonical manifest digest.
    pub fn romfs(&self) -> NupRomFsAllVerification {
        self.romfs
    }

    /// All verified RomFS records in sorted relative-path order.
    pub fn romfs_records(&self) -> &[AcceptedRecord] {
        &self.romfs_records
    }

    /// Verified ExeFS source extents in path-sorted order for extraction.
    pub(crate) fn exefs_sources(&self) -> &[AcceptedSourceRecord] {
        &self.exefs_sources
    }

    /// Verified RomFS source extents in path-sorted order for extraction.
    pub(crate) fn romfs_sources(&self) -> &[AcceptedSourceRecord] {
        &self.romfs_sources
    }

    /// Canonical SHA-256 over every other field of this token.
    pub fn accepted_digest(&self) -> [u8; 32] {
        self.accepted_digest
    }
}

/// Accepts a NUP in one pass over one checked TOC snapshot.
///
/// Selects the exact supported update, verifies every selected ExeFS module
/// (including the main build ID) and the mandatory `main.npdm`, verifies the
/// selected `RESTBL` and that it lists `required_assets`, and stream-verifies
/// every file in the selected RomFS under default budgets. Any failure returns
/// the underlying error and no token.
pub fn accept_nup<R: Read + Seek>(
    reader: &mut R,
    required_assets: &[&str],
) -> Result<AcceptedCopy, NupMetadataError> {
    let never = AtomicBool::new(false);
    accept_nup_with_options(
        reader,
        required_assets,
        RomFsByteBudget::default(),
        |_| {},
        &never,
    )
}

/// Accepts a NUP in one pass with caller-supplied RomFS byte budget, progress
/// callback, and cancellation flag.
pub fn accept_nup_with_options<R: Read + Seek>(
    reader: &mut R,
    required_assets: &[&str],
    romfs_budget: RomFsByteBudget,
    mut progress: impl FnMut(RomFsVerifyProgress),
    cancelled: &AtomicBool,
) -> Result<AcceptedCopy, NupMetadataError> {
    // 1. Validate requested asset paths before opening/parsing NUP metadata.
    let required = resource_table::prepare_required_assets(required_assets)?;
    let mut checked_assets: Vec<String> = required_assets.iter().map(|p| (*p).to_owned()).collect();
    checked_assets.sort();
    checked_assets.dedup();
    // 2. Read and hash the TOC once, select the supported update, and verify ExeFS,
    // `main.npdm`, `RESTBL`, and the complete RomFS against that single snapshot.
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    let (exefs, modules) = verify_exefs_in_snapshot(reader, &snapshot, update)?;
    if !exefs.npdm_validated {
        return Err(NupMetadataError::MissingNpdm);
    }
    let (table, table_sha256, contents) =
        verify_resource_table_in_snapshot(reader, &snapshot, update, |source| {
            compressed::verify_resource_table_inner_contents(source, required)
        })?;
    let (romfs, romfs_entries) = romfs_all::verify_romfs_all_in_snapshot(
        reader,
        &snapshot,
        update,
        romfs_budget,
        &mut progress,
        cancelled,
    )?;

    // 3. Collect verified ExeFS/RESTBL/RomFS records and seal them with a canonical digest.
    let mut exefs_sources = Vec::with_capacity(modules.len());
    let mut records: Vec<AcceptedRecord> = modules
        .into_iter()
        .map(|(name, record)| {
            // Names were validated as ASCII by the ExeFS check.
            let name = String::from_utf8_lossy(&name).into_owned();
            exefs_sources.push(AcceptedSourceRecord {
                path: name.clone(),
                offset: record.offset,
                logical_size: record.logical_size,
                stored_size: record.stored_size,
                codec: record.codec,
                sha256: record.sha256,
            });
            AcceptedRecord {
                area: AcceptedArea::ExeFs,
                name,
                logical_size: record.logical_size,
                stored_size: record.stored_size,
                sha256: record.sha256,
            }
        })
        .collect();
    exefs_sources.sort_by(|a, b| a.path.cmp(&b.path));
    records.push(AcceptedRecord {
        area: AcceptedArea::RomFs,
        name: String::from_utf8_lossy(ROMFS_TABLE_NAME).into_owned(),
        logical_size: table.logical_size,
        stored_size: table.stored_size,
        sha256: table_sha256,
    });
    records.sort_by(|a, b| (a.area, &a.name).cmp(&(b.area, &b.name)));

    let mut romfs_records = Vec::with_capacity(romfs_entries.len());
    let mut romfs_sources = Vec::with_capacity(romfs_entries.len());
    for entry in romfs_entries {
        romfs_records.push(AcceptedRecord {
            area: AcceptedArea::RomFs,
            name: entry.path.clone(),
            logical_size: entry.logical_size,
            stored_size: entry.stored_size,
            sha256: entry.sha256,
        });
        romfs_sources.push(AcceptedSourceRecord {
            path: entry.path,
            offset: entry.offset,
            logical_size: entry.logical_size,
            stored_size: entry.stored_size,
            codec: entry.codec,
            sha256: entry.sha256,
        });
    }

    let accepted_digest = canonical_digest(
        &snapshot.toc_sha256,
        snapshot.physical_size,
        update,
        exefs.identity.build_id,
        &records,
        &contents,
        &checked_assets,
        &romfs,
    );
    Ok(AcceptedCopy {
        toc_sha256: snapshot.toc_sha256,
        package_size: snapshot.physical_size,
        update,
        identity: exefs.identity,
        records,
        resource_table: contents,
        required_assets: checked_assets,
        romfs,
        romfs_records,
        exefs_sources,
        romfs_sources,
        accepted_digest,
        _private: (),
    })
}

/// What a source file looked like at one moment: length, modification time
/// and, where the platform gives one cheaply, the device and inode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceFingerprint {
    pub len: u64,
    pub modified: Option<SystemTime>,
    /// Device and inode. `None` where std exposes no stable file identity.
    pub identity: Option<(u64, u64)>,
}

/// A readable source that can describe itself, so a change can be noticed.
pub trait StableSource: Read + Seek {
    /// Describes the source as it is now.
    fn fingerprint(&mut self) -> io::Result<SourceFingerprint>;
}

/// Accepts a NUP and checks that the source did not change meanwhile.
///
/// Fingerprints the source, runs [`accept_nup`], then fingerprints it again
/// and re-reads and re-hashes the TOC. Any difference, or a TOC that no longer
/// matches its digest, returns [`NupMetadataError::SourceChanged`]. This is
/// detection, not a lock: a writer can still change payload bytes between the
/// reads that verified them and the end without changing length or time, and a
/// writer that restores the same length and time is not seen. Treat the token
/// as covering the bytes as read, from a file nobody is writing.
pub fn accept_nup_stable<R: StableSource>(
    reader: &mut R,
    required_assets: &[&str],
) -> Result<AcceptedCopy, NupMetadataError> {
    let never = AtomicBool::new(false);
    accept_nup_stable_with_options(
        reader,
        required_assets,
        RomFsByteBudget::default(),
        |_| {},
        &never,
    )
}

/// Accepts a NUP over a [`StableSource`] with caller-supplied RomFS byte
/// budget, progress callback, and cancellation flag.
pub fn accept_nup_stable_with_options<R: StableSource>(
    reader: &mut R,
    required_assets: &[&str],
    romfs_budget: RomFsByteBudget,
    progress: impl FnMut(RomFsVerifyProgress),
    cancelled: &AtomicBool,
) -> Result<AcceptedCopy, NupMetadataError> {
    // Capture pre-check fingerprint, run full one-pass verification, then confirm
    // the fingerprint and re-hashed TOC match after verification completes.
    let before = reader.fingerprint()?;
    let accepted =
        match accept_nup_with_options(reader, required_assets, romfs_budget, progress, cancelled) {
            Ok(accepted) => accepted,
            Err(error) => return Err(blame_change(reader, before, error)),
        };
    let after = reader.fingerprint()?;
    if before != after {
        return Err(NupMetadataError::SourceChanged);
    }
    let again = match read_checked_toc_snapshot(reader) {
        Ok(snapshot) => snapshot,
        Err(NupMetadataError::Io(error)) => {
            return Err(blame_change(reader, after, NupMetadataError::Io(error)))
        }
        Err(_) => return Err(NupMetadataError::SourceChanged),
    };
    let last = reader.fingerprint()?;
    if after != last
        || again.toc_sha256 != accepted.toc_sha256
        || again.physical_size != accepted.package_size
    {
        return Err(NupMetadataError::SourceChanged);
    }
    Ok(accepted)
}

/// Any error while the source also changed is reported as the change: a file
/// rewritten mid-read fails on content (digest, size, parse) as often as on I/O.
pub(crate) fn blame_change<R: StableSource>(
    reader: &mut R,
    expected: SourceFingerprint,
    error: NupMetadataError,
) -> NupMetadataError {
    if matches!(error, NupMetadataError::Cancelled) {
        return error;
    }
    match reader.fingerprint() {
        Ok(now) if now != expected => NupMetadataError::SourceChanged,
        _ => error,
    }
}

/// Opens `path` once and accepts it with [`accept_nup_stable`].
///
/// Refuses symlinks, reparse points and anything that is not a regular file.
/// On unix it also refuses a path swapped for a different file between the
/// check and the open (device and inode are compared), does not follow a
/// symlink swapped in (`O_NOFOLLOW`) and does not wait on a path swapped for a
/// FIFO. A device node swapped in directly is still opened once before it is
/// refused. Unix targets whose flag values are not known refuse every file. On Windows the open handle is checked for a
/// reparse point, but a swap for another regular file is not detected.
pub fn accept_nup_file(
    path: &Path,
    required_assets: &[&str],
) -> Result<AcceptedCopy, NupMetadataError> {
    let never = AtomicBool::new(false);
    accept_nup_file_with_options(
        path,
        required_assets,
        RomFsByteBudget::default(),
        |_| {},
        &never,
    )
}

/// Opens `path` once with the stable-source guard and accepts it with
/// [`accept_nup_stable_with_options`].
pub fn accept_nup_file_with_options(
    path: &Path,
    required_assets: &[&str],
    romfs_budget: RomFsByteBudget,
    progress: impl FnMut(RomFsVerifyProgress),
    cancelled: &AtomicBool,
) -> Result<AcceptedCopy, NupMetadataError> {
    let mut source = FileSource::open(path)?;
    accept_nup_stable_with_options(
        &mut source,
        required_assets,
        romfs_budget,
        progress,
        cancelled,
    )
}

/// Opens `path` without waiting on it and checks the open handle against what
/// the path looked like a moment ago.
fn open_source(path: &Path, link_metadata: &fs::Metadata) -> Result<FileSource, NupMetadataError> {
    let file = open_read_only(path)?;
    let opened = file.metadata()?;
    if !opened.is_file()
        || is_reparse_point(&opened)
        || identity(&opened) != identity(link_metadata)
    {
        return Err(NupMetadataError::SourceNotRegular);
    }
    Ok(FileSource { file })
}

/// Return the platform `O_NOFOLLOW` bitmask so symlink swaps fail at `open(2)`.
#[cfg(unix)]
pub(crate) fn nofollow_flag() -> Option<i32> {
    if cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )) {
        return Some(0x100);
    }
    if !cfg!(any(target_os = "linux", target_os = "android")) {
        return None;
    }
    if cfg!(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64"
    )) {
        Some(0o400000)
    } else if cfg!(any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc64"
    )) {
        Some(0o100000)
    } else {
        None
    }
}

/// `O_NONBLOCK | O_NOFOLLOW` for the target, or `None` where the values are
/// not known. `O_NONBLOCK` makes a path swapped for a FIFO a refusal, not a
/// wait. `O_NOFOLLOW` makes a symlink swapped in after the check fail at the
/// open, so its target (a device, say) is never opened.
#[cfg(unix)]
fn open_flags() -> Option<i32> {
    let nonblock = if cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )) {
        0x4
    } else if cfg!(any(target_os = "linux", target_os = "android")) {
        0o4000
    } else {
        return None;
    };
    nofollow_flag().map(|nofollow| nonblock | nofollow)
}

/// Where the flags are not known the file is not opened at all: a guard that
/// might wait on a FIFO or follow a swapped link is worse than a refusal.
#[cfg(unix)]
pub(crate) fn open_read_only(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let flags = open_flags().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "no safe open flags known for this unix target",
        )
    })?;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
}

/// Opens the link itself, not its target, so a reparse point swapped in after
/// the check is seen on the handle.
#[cfg(windows)]
pub(crate) fn open_read_only(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Open `path` read-only on non-Unix, non-Windows targets.
#[cfg(not(any(unix, windows)))]
pub(crate) fn open_read_only(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// An open regular file guarded against symlinks, reparse points, and FIFOs,
/// reusable across [`accept_nup_stable`] and extraction.
pub struct FileSource {
    file: File,
}

impl FileSource {
    /// Opens `path` read-only with the B4 regular-file / non-symlink /
    /// non-FIFO guard.
    pub fn open(path: &Path) -> Result<Self, NupMetadataError> {
        let link_metadata = fs::symlink_metadata(path)?;
        if link_metadata.file_type().is_symlink()
            || is_reparse_point(&link_metadata)
            || !link_metadata.is_file()
        {
            return Err(NupMetadataError::SourceNotRegular);
        }
        open_source(path, &link_metadata)
    }
}

impl Read for FileSource {
    // Delegate reads directly to the guarded open file handle.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Seek for FileSource {
    // Delegate seeks directly to the guarded open file handle.
    fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

impl StableSource for FileSource {
    // Snapshot length, mtime, and `(dev, ino)` from the already-open file descriptor.
    fn fingerprint(&mut self) -> io::Result<SourceFingerprint> {
        let metadata = self.file.metadata()?;
        Ok(SourceFingerprint {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            identity: identity(&metadata),
        })
    }
}

/// Extract `(st_dev, st_ino)` file identity on Unix for post-open swap checks.
#[cfg(unix)]
pub(crate) fn identity(metadata: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

/// Non-Unix targets do not expose a portable `(dev, ino)` tuple via `std`.
#[cfg(not(unix))]
pub(crate) fn identity(_metadata: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// Check the Windows `FILE_ATTRIBUTE_REPARSE_POINT` flag on file metadata.
#[cfg(windows)]
pub(crate) fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Non-Windows targets do not expose Windows reparse-point attributes.
#[cfg(not(windows))]
pub(crate) fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

// Compute the domain-separated canonical SHA-256 digest sealing every accepted
// field, update metadata, verified records, resource-table census, and RomFS summary.
#[allow(clippy::too_many_arguments)]
fn canonical_digest(
    toc_sha256: &[u8; 32],
    package_size: u64,
    update: NupUpdate,
    build_id: [u8; 4],
    records: &[AcceptedRecord],
    table: &ResourceTableContentsSummary,
    required_assets: &[String],
    romfs: &NupRomFsAllVerification,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(DIGEST_DOMAIN);
    hash.update(toc_sha256);
    hash.update(package_size.to_le_bytes());
    hash.update(update.program_id.to_le_bytes());
    for value in [
        update.version,
        update.title_index,
        update.root_directory,
        update.exefs_directory,
        update.romfs_directory,
    ] {
        hash.update(value.to_le_bytes());
    }
    hash.update(build_id);
    for value in [
        table.version,
        table.string_block_size,
        table.crc_entry_count,
        table.name_entry_count,
    ] {
        hash.update(value.to_le_bytes());
    }
    hash.update(table.decoded_bytes.to_le_bytes());
    hash.update((required_assets.len() as u64).to_le_bytes());
    for path in required_assets {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
    }
    hash.update((records.len() as u64).to_le_bytes());
    for record in records {
        hash.update([record.area as u8]);
        hash.update((record.name.len() as u64).to_le_bytes());
        hash.update(record.name.as_bytes());
        hash.update(record.logical_size.to_le_bytes());
        hash.update(record.stored_size.to_le_bytes());
        hash.update(record.sha256);
    }
    hash.update(romfs.file_count.to_le_bytes());
    hash.update(romfs.unique_extent_count.to_le_bytes());
    hash.update(romfs.compressed_file_count.to_le_bytes());
    hash.update(romfs.stored_bytes.to_le_bytes());
    hash.update(romfs.logical_bytes.to_le_bytes());
    hash.update(romfs.manifest_sha256);
    hash.finalize().into()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_symlink_swapped_in_after_the_check_is_refused_at_open() {
        let dir = std::env::temp_dir().join(format!("oot-copy-swap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.nup");
        fs::write(&target, b"x").unwrap();
        let link = dir.join("link.nup");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // The path looked like the target (same device and inode) when
        // checked; a following open would pass every later check.
        let before = fs::symlink_metadata(&target).unwrap();
        assert!(open_source(&link, &before).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_path_swapped_for_a_fifo_is_refused_without_waiting() {
        let dir = std::env::temp_dir().join(format!("oot-copy-fifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let regular = dir.join("regular.nup");
        fs::write(&regular, b"x").unwrap();
        let fifo = dir.join("fifo.nup");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        // What the path looked like before the swap.
        let before = fs::symlink_metadata(&regular).unwrap();
        let (sender, receiver) = mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let refused = matches!(
                open_source(&path, &before),
                Err(NupMetadataError::SourceNotRegular)
            );
            let _ = sender.send(refused);
        });
        let outcome = receiver.recv_timeout(Duration::from_secs(10));
        assert_eq!(outcome, Ok(true), "the open waited on the FIFO");
        fs::remove_dir_all(dir).unwrap();
    }
}
