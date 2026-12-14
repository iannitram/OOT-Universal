//! Permitted Steam `grid/` artwork installation with strict allowlists and atomic copy.

use crate::{
    fs_util::{
        check_destination_regular_or_absent, ensure_real_dir, is_link_like, open_regular_file,
        reject_parent_traversal, stage_and_commit, sync_dir,
    },
    shortcut::SHORTCUT_APPID_HIGH_BIT,
};
use std::{
    fmt, fs, io,
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Maximum permitted artwork file size in bytes (16 MiB).
pub const MAX_ARTWORK_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FILENAME_BYTES: usize = 255;
const COPY_BUFFER_BYTES: usize = 64 * 1024;

/// Steam `grid/` artwork slot for a non-Steam shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtworkKind {
    /// Horizontal capsule (`<appid>.{png,jpg}`).
    Grid,
    /// Vertical / portrait capsule (`<appid>p.{png,jpg}`).
    Portrait,
    /// Hero banner (`<appid>_hero.{png,jpg}`).
    Hero,
    /// Game logo (`<appid>_logo.{png,jpg}`).
    Logo,
    /// Shortcut icon (`<appid>_icon.{png,jpg}`).
    Icon,
}

impl ArtworkKind {
    /// Returns the Steam `grid/` filename suffix for this artwork slot.
    fn suffix(self) -> &'static str {
        match self {
            Self::Grid => "",
            Self::Portrait => "p",
            Self::Hero => "_hero",
            Self::Logo => "_logo",
            Self::Icon => "_icon",
        }
    }
}

/// Strictly permitted image extensions in Steam `grid/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtworkExtension {
    Png,
    Jpg,
}

impl ArtworkExtension {
    /// Returns the lowercase extension without leading dot.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpg => "jpg",
        }
    }

    /// Parses a strictly lowercase `"png"` or `"jpg"` extension string.
    fn from_strict_str(ext: &str) -> Option<Self> {
        match ext {
            "png" => Some(Self::Png),
            "jpg" => Some(Self::Jpg),
            _ => None,
        }
    }
}

/// Failure while validating or installing Steam `grid/` artwork.
#[derive(Debug)]
pub enum ArtworkError {
    Io(io::Error),
    InvalidAppId(u32),
    InvalidFilename(&'static str),
    DisallowedExtension(&'static str),
    PathTraversal(&'static str),
    SymlinkRejected(&'static str),
    EmptySource,
    /// The leading bytes are not a PNG or JPEG signature matching the extension.
    InvalidImage(&'static str),
    TooLarge {
        max_bytes: u64,
    },
    /// The files were removed, but syncing the grid directory afterwards failed.
    RemovedUnsynced {
        removed: Vec<PathBuf>,
        source: io::Error,
    },
}

impl fmt::Display for ArtworkError {
    /// Formats a human-readable Steam artwork validation or I/O error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "artwork I/O error: {error}"),
            Self::InvalidAppId(app_id) => write!(
                f,
                "invalid non-Steam shortcut AppID {app_id}: high bit must be set"
            ),
            Self::InvalidFilename(reason) => write!(f, "invalid artwork filename: {reason}"),
            Self::DisallowedExtension(reason) => {
                write!(f, "disallowed artwork extension: {reason}")
            }
            Self::PathTraversal(reason) => write!(f, "artwork path traversal rejected: {reason}"),
            Self::SymlinkRejected(reason) => {
                write!(f, "artwork symbolic link rejected: {reason}")
            }
            Self::EmptySource => f.write_str("artwork source file is empty"),
            Self::InvalidImage(reason) => write!(f, "invalid artwork image: {reason}"),
            Self::TooLarge { max_bytes } => {
                write!(f, "artwork source exceeds limit of {max_bytes} bytes")
            }
            Self::RemovedUnsynced { removed, source } => write!(
                f,
                "removed {} artwork file(s) but syncing the directory failed: {source}",
                removed.len()
            ),
        }
    }
}

impl std::error::Error for ArtworkError {
    /// Returns the underlying I/O error for `Io` or `RemovedUnsynced`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::RemovedUnsynced { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for ArtworkError {
    /// Wraps a standard I/O error in `ArtworkError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Formats the canonical Steam `grid/` filename for a shortcut AppID, slot,
/// and extension.
pub fn artwork_filename(
    app_id: u32,
    kind: ArtworkKind,
    ext: ArtworkExtension,
) -> Result<String, ArtworkError> {
    require_shortcut_app_id(app_id)?;
    Ok(format!("{app_id}{}.{}", kind.suffix(), ext.as_str()))
}

/// Validates a destination `grid/` filename against the strict Steam artwork
/// allowlist for `app_id`.
pub fn validate_artwork_filename(
    app_id: u32,
    filename: &str,
) -> Result<(ArtworkKind, ArtworkExtension), ArtworkError> {
    require_shortcut_app_id(app_id)?;
    if filename.is_empty() || filename.len() > MAX_FILENAME_BYTES {
        return Err(ArtworkError::InvalidFilename(
            "filename length is out of bounds",
        ));
    }
    if filename.contains('/') || filename.contains('\\') || filename == "." || filename == ".." {
        return Err(ArtworkError::PathTraversal(
            "filename must be a single path segment without separators",
        ));
    }
    if filename.starts_with('.') {
        return Err(ArtworkError::InvalidFilename(
            "hidden or dot-prefixed artwork filenames are not permitted",
        ));
    }
    if !filename.is_ascii() || filename.bytes().any(|b| b == 0 || b.is_ascii_control()) {
        return Err(ArtworkError::InvalidFilename(
            "filename must use printable ASCII without control characters",
        ));
    }

    let Some((stem, ext_str)) = filename.rsplit_once('.') else {
        return Err(ArtworkError::DisallowedExtension(
            "filename must end with .png or .jpg",
        ));
    };
    if stem.contains('.') {
        return Err(ArtworkError::InvalidFilename(
            "artwork stem must not contain extra dots",
        ));
    }
    let ext = ArtworkExtension::from_strict_str(ext_str).ok_or(
        ArtworkError::DisallowedExtension("only lowercase .png and .jpg are permitted"),
    )?;

    let prefix = app_id.to_string();
    let Some(suffix) = stem.strip_prefix(&prefix) else {
        return Err(ArtworkError::InvalidFilename(
            "filename stem must begin with the target shortcut AppID",
        ));
    };
    let kind = match suffix {
        "" => ArtworkKind::Grid,
        "p" => ArtworkKind::Portrait,
        "_hero" => ArtworkKind::Hero,
        "_logo" => ArtworkKind::Logo,
        "_icon" => ArtworkKind::Icon,
        _ => {
            return Err(ArtworkError::InvalidFilename(
                "filename suffix is not a permitted Steam grid artwork slot",
            ))
        }
    };

    Ok((kind, ext))
}

/// Atomically installs a permitted `.png` or `.jpg` artwork file into `grid_dir`.
///
/// Rejects path traversal, symlinks (on source, destination, or `grid_dir`),
/// disallowed filenames/extensions, and empty or oversized source files while
/// preserving all unrelated files in `grid_dir`.
pub fn install_artwork(
    grid_dir: impl AsRef<Path>,
    app_id: u32,
    dest_filename: &str,
    source_path: impl AsRef<Path>,
) -> Result<PathBuf, ArtworkError> {
    let grid_dir = grid_dir.as_ref();
    let source_path = source_path.as_ref();

    let (_kind, expected_ext) = validate_artwork_filename(app_id, dest_filename)?;
    reject_parent_traversal(grid_dir)
        .map_err(|_| ArtworkError::PathTraversal("grid_dir must be non-empty without `..`"))?;
    reject_parent_traversal(source_path)
        .map_err(|_| ArtworkError::PathTraversal("source_path must be non-empty without `..`"))?;

    let source_ext = source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(ArtworkExtension::from_strict_str)
        .ok_or(ArtworkError::DisallowedExtension(
            "source artwork must end with lowercase .png or .jpg",
        ))?;
    if source_ext != expected_ext {
        return Err(ArtworkError::DisallowedExtension(
            "source extension must match destination artwork extension",
        ));
    }

    match fs::symlink_metadata(source_path) {
        Ok(meta) if is_link_like(&meta) => {
            return Err(ArtworkError::SymlinkRejected(
                "source artwork must not be a symbolic link",
            ));
        }
        Ok(meta) if meta.is_file() => {
            if meta.len() == 0 {
                return Err(ArtworkError::EmptySource);
            }
            if meta.len() > MAX_ARTWORK_BYTES {
                return Err(ArtworkError::TooLarge {
                    max_bytes: MAX_ARTWORK_BYTES,
                });
            }
        }
        Ok(_) => {
            return Err(ArtworkError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source artwork is not a regular file",
            )));
        }
        Err(error) => return Err(ArtworkError::Io(error)),
    }

    let source_file = open_regular_file(source_path)?;
    let opened_len = source_file.metadata()?.len();
    if opened_len == 0 {
        return Err(ArtworkError::EmptySource);
    }
    if opened_len > MAX_ARTWORK_BYTES {
        return Err(ArtworkError::TooLarge {
            max_bytes: MAX_ARTWORK_BYTES,
        });
    }

    commit_artwork(grid_dir, dest_filename, expected_ext, source_file)
}

/// Validates the destination, then stages and atomically commits `source`
/// after checking its signature against `ext`.
fn commit_artwork(
    grid_dir: &Path,
    dest_filename: &str,
    ext: ArtworkExtension,
    source: impl Read,
) -> Result<PathBuf, ArtworkError> {
    if let Ok(grid_meta) = fs::symlink_metadata(grid_dir) {
        if is_link_like(&grid_meta) {
            return Err(ArtworkError::SymlinkRejected(
                "grid directory must not be a symbolic link",
            ));
        }
    }
    ensure_real_dir(grid_dir)?;

    let dest_path = grid_dir.join(dest_filename);
    if let Ok(dest_meta) = fs::symlink_metadata(&dest_path) {
        if is_link_like(&dest_meta) {
            return Err(ArtworkError::SymlinkRejected(
                "destination artwork path must not be a symbolic link",
            ));
        }
    }
    check_destination_regular_or_absent(&dest_path)?;

    let mut copy_error: Option<ArtworkError> = None;
    let stage_result = stage_and_commit(&dest_path, "oot-artwork", |staging| {
        if let Err(err) = copy_bounded(source, staging, ext) {
            match err {
                ArtworkError::Io(io_err) => return Err(io_err),
                other => {
                    copy_error = Some(other);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "bounded artwork copy rejected",
                    ));
                }
            }
        }
        Ok(())
    });

    if let Some(err) = copy_error {
        return Err(err);
    }
    stage_result?;
    Ok(dest_path)
}

/// Convenience wrapper around [`install_artwork`] that derives the canonical
/// destination filename from `app_id`, `kind`, and `ext`.
pub fn install_artwork_for_kind(
    grid_dir: impl AsRef<Path>,
    app_id: u32,
    kind: ArtworkKind,
    ext: ArtworkExtension,
    source_path: impl AsRef<Path>,
) -> Result<PathBuf, ArtworkError> {
    let filename = artwork_filename(app_id, kind, ext)?;
    install_artwork(grid_dir, app_id, &filename, source_path)
}

/// Source files for one shortcut's five grid slots. Each extension (`.png` or
/// `.jpg`) selects the destination extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtworkSet {
    /// Horizontal capsule (920x430).
    pub grid: PathBuf,
    /// Portrait capsule (600x900).
    pub portrait: PathBuf,
    /// Hero banner (1920x620).
    pub hero: PathBuf,
    /// Logo overlay.
    pub logo: PathBuf,
    /// Shortcut icon.
    pub icon: PathBuf,
}

impl ArtworkSet {
    /// Pairs each artwork slot kind with its configured source file path.
    fn slots(&self) -> [(ArtworkKind, &Path); 5] {
        [
            (ArtworkKind::Grid, &self.grid),
            (ArtworkKind::Portrait, &self.portrait),
            (ArtworkKind::Hero, &self.hero),
            (ArtworkKind::Logo, &self.logo),
            (ArtworkKind::Icon, &self.icon),
        ]
    }
}

/// Authored placeholder art, original to this project and unrelated to any game.
/// Regenerate with `crates/steam/assets/generate_placeholder_art.py`.
const AUTHORED_ARTWORK: [(ArtworkKind, &[u8]); 5] = [
    (ArtworkKind::Grid, include_bytes!("../assets/grid.png")),
    (
        ArtworkKind::Portrait,
        include_bytes!("../assets/portrait.png"),
    ),
    (ArtworkKind::Hero, include_bytes!("../assets/hero.png")),
    (ArtworkKind::Logo, include_bytes!("../assets/logo.png")),
    (ArtworkKind::Icon, include_bytes!("../assets/icon.png")),
];

/// Authored hicolor theme icons as `(square size, PNG bytes)`, matching the
/// sizes the desktop entry installs.
pub const AUTHORED_HICOLOR_ICONS: [(u32, &[u8]); 3] = [
    (48, include_bytes!("../assets/hicolor-48.png")),
    (128, include_bytes!("../assets/hicolor-128.png")),
    (256, include_bytes!("../assets/hicolor-256.png")),
];

/// Installs all five slots from `set` into `grid_dir`.
///
/// Every source is checked first (extension, size, regular file, and PNG/JPEG
/// signature against the extension); if any fails, nothing is written. Returns
/// the destination paths in slot order: grid, portrait, hero, logo, icon.
pub fn install_artwork_set(
    grid_dir: impl AsRef<Path>,
    app_id: u32,
    set: &ArtworkSet,
) -> Result<Vec<PathBuf>, ArtworkError> {
    let grid_dir = grid_dir.as_ref();
    require_shortcut_app_id(app_id)?;
    let mut plan = Vec::with_capacity(5);
    for (kind, source) in set.slots() {
        let ext = source
            .extension()
            .and_then(|ext| ext.to_str())
            .and_then(ArtworkExtension::from_strict_str)
            .ok_or(ArtworkError::DisallowedExtension(
                "source artwork must end with lowercase .png or .jpg",
            ))?;
        precheck_source(source, ext)?;
        plan.push((artwork_filename(app_id, kind, ext)?, source));
    }
    let mut written = Vec::with_capacity(plan.len());
    for (filename, source) in plan {
        written.push(install_artwork(grid_dir, app_id, &filename, source)?);
    }
    Ok(written)
}

/// Installs the embedded authored placeholder set (PNG, all five slots).
pub fn install_authored_artwork_set(
    grid_dir: impl AsRef<Path>,
    app_id: u32,
) -> Result<Vec<PathBuf>, ArtworkError> {
    let grid_dir = grid_dir.as_ref();
    reject_parent_traversal(grid_dir)
        .map_err(|_| ArtworkError::PathTraversal("grid_dir must be non-empty without `..`"))?;
    let mut written = Vec::with_capacity(AUTHORED_ARTWORK.len());
    for (kind, bytes) in AUTHORED_ARTWORK {
        let filename = artwork_filename(app_id, kind, ArtworkExtension::Png)?;
        written.push(commit_artwork(
            grid_dir,
            &filename,
            ArtworkExtension::Png,
            bytes,
        )?);
    }
    Ok(written)
}

/// Read-only check that [`install_authored_artwork_set`] (png slots) or
/// [`remove_artwork`] (png and jpg slots) would not refuse `grid_dir`.
///
/// Rejects a symlinked or non-directory `grid_dir` and a link or non-regular
/// file at any slot name. A missing directory or slot is fine. Lets a caller
/// refuse a whole run before it writes anything else.
pub fn check_artwork_slots(
    grid_dir: impl AsRef<Path>,
    app_id: u32,
    extensions: &[ArtworkExtension],
) -> Result<(), ArtworkError> {
    let grid_dir = grid_dir.as_ref();
    require_shortcut_app_id(app_id)?;
    reject_parent_traversal(grid_dir)
        .map_err(|_| ArtworkError::PathTraversal("grid_dir must be non-empty without `..`"))?;
    match fs::symlink_metadata(grid_dir) {
        Ok(meta) if is_link_like(&meta) => {
            return Err(ArtworkError::SymlinkRejected(
                "grid directory must not be a symbolic link",
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(ArtworkError::Io(io::Error::new(
                io::ErrorKind::NotADirectory,
                "grid directory is not a directory",
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ArtworkError::Io(error)),
    }
    for kind in ARTWORK_KINDS {
        for ext in extensions {
            let path = grid_dir.join(artwork_filename(app_id, kind, *ext)?);
            match fs::symlink_metadata(&path) {
                Ok(meta) if is_link_like(&meta) => {
                    return Err(ArtworkError::SymlinkRejected(
                        "artwork path must not be a symbolic link",
                    ));
                }
                Ok(meta) if !meta.is_file() => {
                    return Err(ArtworkError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "artwork path exists and is not a regular file",
                    )));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(ArtworkError::Io(error)),
            }
        }
    }
    Ok(())
}

/// Rejects a set member that is a link, not a regular file, empty, oversized or
/// has the wrong signature, without touching the destination.
fn precheck_source(path: &Path, ext: ArtworkExtension) -> Result<(), ArtworkError> {
    reject_parent_traversal(path)
        .map_err(|_| ArtworkError::PathTraversal("source_path must be non-empty without `..`"))?;
    let meta = fs::symlink_metadata(path)?;
    if is_link_like(&meta) {
        return Err(ArtworkError::SymlinkRejected(
            "source artwork must not be a symbolic link",
        ));
    }
    if !meta.is_file() {
        return Err(ArtworkError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source artwork is not a regular file",
        )));
    }
    if meta.len() == 0 {
        return Err(ArtworkError::EmptySource);
    }
    if meta.len() > MAX_ARTWORK_BYTES {
        return Err(ArtworkError::TooLarge {
            max_bytes: MAX_ARTWORK_BYTES,
        });
    }
    let mut file = open_regular_file(path)?;
    let mut header = [0u8; PNG_MAGIC.len()];
    let len = read_header(&mut file, &mut header)?;
    check_magic(&header[..len], ext)
}

/// Removes every allowlisted artwork file (`<appid>{,p,_hero,_logo,_icon}.{png,jpg}`)
/// for `app_id` from `grid_dir` and returns the paths removed.
///
/// Files outside that allowlist are never touched. A missing `grid_dir` or
/// missing slots are not errors, so the call is idempotent. Symbolic links,
/// including a symlinked `grid_dir`, and non-regular files at a slot name are
/// rejected before anything is deleted.
///
/// If the directory sync after the removals fails, the files are already gone and
/// [`ArtworkError::RemovedUnsynced`] carries the removed paths.
pub fn remove_artwork(
    grid_dir: impl AsRef<Path>,
    app_id: u32,
) -> Result<Vec<PathBuf>, ArtworkError> {
    remove_artwork_with(grid_dir.as_ref(), app_id, sync_dir)
}

/// Removes all allowlisted `grid/` artwork files for `app_id`, invoking `sync` on `grid_dir`
/// if any file was deleted.
fn remove_artwork_with(
    grid_dir: &Path,
    app_id: u32,
    sync: fn(&Path) -> io::Result<()>,
) -> Result<Vec<PathBuf>, ArtworkError> {
    require_shortcut_app_id(app_id)?;
    reject_parent_traversal(grid_dir)
        .map_err(|_| ArtworkError::PathTraversal("grid_dir must be non-empty without `..`"))?;

    match fs::symlink_metadata(grid_dir) {
        Ok(meta) if is_link_like(&meta) => {
            return Err(ArtworkError::SymlinkRejected(
                "grid directory must not be a symbolic link",
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(ArtworkError::Io(io::Error::new(
                io::ErrorKind::NotADirectory,
                "grid directory is not a directory",
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(ArtworkError::Io(error)),
    }

    let mut present = Vec::new();
    for kind in ARTWORK_KINDS {
        for ext in [ArtworkExtension::Png, ArtworkExtension::Jpg] {
            let path = grid_dir.join(artwork_filename(app_id, kind, ext)?);
            match fs::symlink_metadata(&path) {
                Ok(meta) if is_link_like(&meta) => {
                    return Err(ArtworkError::SymlinkRejected(
                        "artwork path must not be a symbolic link",
                    ));
                }
                Ok(meta) if meta.is_file() => present.push(path),
                Ok(_) => {
                    return Err(ArtworkError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "artwork path is not a regular file",
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(ArtworkError::Io(error)),
            }
        }
    }

    for path in &present {
        fs::remove_file(path)?;
    }
    if !present.is_empty() {
        if let Err(source) = sync(grid_dir) {
            return Err(ArtworkError::RemovedUnsynced {
                removed: present,
                source,
            });
        }
    }
    Ok(present)
}

const ARTWORK_KINDS: [ArtworkKind; 5] = [
    ArtworkKind::Grid,
    ArtworkKind::Portrait,
    ArtworkKind::Hero,
    ArtworkKind::Logo,
    ArtworkKind::Icon,
];

/// Verifies that `app_id` has the non-Steam shortcut high bit (`0x8000_0000`) set.
fn require_shortcut_app_id(app_id: u32) -> Result<(), ArtworkError> {
    if app_id & SHORTCUT_APPID_HIGH_BIT == 0 {
        return Err(ArtworkError::InvalidAppId(app_id));
    }
    Ok(())
}

const PNG_MAGIC: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];

/// Checks that `header` (the first bytes of a file) carries the signature for `ext`.
fn check_magic(header: &[u8], ext: ArtworkExtension) -> Result<(), ArtworkError> {
    let ok = match ext {
        ArtworkExtension::Png => header.starts_with(&PNG_MAGIC),
        ArtworkExtension::Jpg => header.starts_with(&JPEG_MAGIC),
    };
    if ok {
        Ok(())
    } else {
        Err(ArtworkError::InvalidImage(match ext {
            ArtworkExtension::Png => "contents are not a PNG (bad signature)",
            ArtworkExtension::Jpg => "contents are not a JPEG (bad signature)",
        }))
    }
}

/// Reads up to `buf.len()` bytes, stopping early only at end of input.
fn read_header(source: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let read = source.read(&mut buf[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

/// Verifies the leading magic signature for `ext`, rejects empty or oversized streams, and
/// streams `source` into `staging` in bounded chunks.
fn copy_bounded(
    mut source: impl Read,
    staging: &mut fs::File,
    ext: ArtworkExtension,
) -> Result<(), ArtworkError> {
    let mut header = [0u8; PNG_MAGIC.len()];
    let header_len = read_header(&mut source, &mut header)?;
    if header_len == 0 {
        return Err(ArtworkError::EmptySource);
    }
    check_magic(&header[..header_len], ext)?;
    // Re-prepend the inspected header bytes and cap total read at `MAX_ARTWORK_BYTES + 1`.
    let mut reader = io::Cursor::new(header[..header_len].to_vec())
        .chain(source)
        .take(MAX_ARTWORK_BYTES + 1);
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut total: u64 = 0;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > MAX_ARTWORK_BYTES {
            return Err(ArtworkError::TooLarge {
                max_bytes: MAX_ARTWORK_BYTES,
            });
        }
        staging.write_all(&buffer[..read])?;
    }
    if total == 0 {
        return Err(ArtworkError::EmptySource);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);
    const SAMPLE_APP_ID: u32 = 0x8000_1234;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oot-steam-artwork-test-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn validates_allowed_grid_filenames_and_rejects_disallowed_ones() {
        assert_eq!(
            validate_artwork_filename(SAMPLE_APP_ID, "2147488308.png").unwrap(),
            (ArtworkKind::Grid, ArtworkExtension::Png)
        );
        assert_eq!(
            validate_artwork_filename(SAMPLE_APP_ID, "2147488308p.jpg").unwrap(),
            (ArtworkKind::Portrait, ArtworkExtension::Jpg)
        );
        assert_eq!(
            validate_artwork_filename(SAMPLE_APP_ID, "2147488308_hero.png").unwrap(),
            (ArtworkKind::Hero, ArtworkExtension::Png)
        );
        assert_eq!(
            validate_artwork_filename(SAMPLE_APP_ID, "2147488308_logo.png").unwrap(),
            (ArtworkKind::Logo, ArtworkExtension::Png)
        );
        assert_eq!(
            validate_artwork_filename(SAMPLE_APP_ID, "2147488308_icon.jpg").unwrap(),
            (ArtworkKind::Icon, ArtworkExtension::Jpg)
        );

        for traversal in [
            "../2147488308.png",
            "sub/2147488308.png",
            "..\\2147488308.png",
            "..",
            ".",
        ] {
            assert!(
                matches!(
                    validate_artwork_filename(SAMPLE_APP_ID, traversal),
                    Err(ArtworkError::PathTraversal(_))
                ),
                "{traversal}"
            );
        }

        for bad_ext in [
            "2147488308.jpeg",
            "2147488308.PNG",
            "2147488308.webp",
            "2147488308.sh",
            "2147488308",
        ] {
            assert!(
                matches!(
                    validate_artwork_filename(SAMPLE_APP_ID, bad_ext),
                    Err(ArtworkError::DisallowedExtension(_))
                ),
                "{bad_ext}"
            );
        }

        for bad_name in [
            ".2147488308.png",
            "2147488308.evil.png",
            "2147488308_unknown.png",
            "2147488309.png",
            "2147488308.png\0",
        ] {
            assert!(
                matches!(
                    validate_artwork_filename(SAMPLE_APP_ID, bad_name),
                    Err(ArtworkError::InvalidFilename(_))
                ),
                "{bad_name}"
            );
        }

        assert!(matches!(
            validate_artwork_filename(12345, "12345.png"),
            Err(ArtworkError::InvalidAppId(12345))
        ));
    }

    #[test]
    fn installs_artwork_atomically_and_preserves_unrelated_grid_files() {
        let dir = TempDir::new();
        let grid_dir = dir.0.join("grid");
        fs::create_dir_all(&grid_dir).unwrap();

        let unrelated = grid_dir.join("9999999999_hero.png");
        fs::write(&unrelated, b"unrelated-hero-bytes").unwrap();

        let src_png = dir.0.join("hero.png");
        fs::write(&src_png, b"\x89PNG\r\n\x1a\nfake-hero").unwrap();

        let dest = install_artwork_for_kind(
            &grid_dir,
            SAMPLE_APP_ID,
            ArtworkKind::Hero,
            ArtworkExtension::Png,
            &src_png,
        )
        .unwrap();
        assert_eq!(dest, grid_dir.join("2147488308_hero.png"));
        assert_eq!(fs::read(&dest).unwrap(), b"\x89PNG\r\n\x1a\nfake-hero");
        assert_eq!(fs::read(&unrelated).unwrap(), b"unrelated-hero-bytes");

        let updated_png = dir.0.join("hero_v2.png");
        fs::write(&updated_png, b"\x89PNG\r\n\x1a\nupdated-hero").unwrap();
        install_artwork(
            &grid_dir,
            SAMPLE_APP_ID,
            "2147488308_hero.png",
            &updated_png,
        )
        .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"\x89PNG\r\n\x1a\nupdated-hero");

        let leftovers: Vec<_> = fs::read_dir(&grid_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn rejects_empty_oversized_and_mismatched_source_files() {
        let dir = TempDir::new();
        let grid_dir = dir.0.join("grid");
        fs::create_dir_all(&grid_dir).unwrap();

        let empty = dir.0.join("empty.png");
        fs::write(&empty, b"").unwrap();
        assert!(matches!(
            install_artwork(&grid_dir, SAMPLE_APP_ID, "2147488308.png", &empty),
            Err(ArtworkError::EmptySource)
        ));

        let mismatched = dir.0.join("cover.jpg");
        fs::write(&mismatched, b"\xFF\xD8\xFFjpg").unwrap();
        assert!(matches!(
            install_artwork(&grid_dir, SAMPLE_APP_ID, "2147488308.png", &mismatched),
            Err(ArtworkError::DisallowedExtension(_))
        ));

        let oversized = dir.0.join("huge.png");
        let file = fs::File::create(&oversized).unwrap();
        file.set_len(MAX_ARTWORK_BYTES + 1).unwrap();
        assert!(matches!(
            install_artwork(&grid_dir, SAMPLE_APP_ID, "2147488308.png", &oversized),
            Err(ArtworkError::TooLarge { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_on_source_destination_and_grid_dir() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new();
        let grid_dir = dir.0.join("grid");
        fs::create_dir_all(&grid_dir).unwrap();

        let real_png = dir.0.join("real.png");
        fs::write(&real_png, b"\x89PNG\r\n\x1a\nok").unwrap();

        let link_png = dir.0.join("link.png");
        symlink(&real_png, &link_png).unwrap();
        assert!(matches!(
            install_artwork(&grid_dir, SAMPLE_APP_ID, "2147488308.png", &link_png),
            Err(ArtworkError::SymlinkRejected(_))
        ));

        let dest_link = grid_dir.join("2147488308.png");
        symlink(&real_png, &dest_link).unwrap();
        assert!(matches!(
            install_artwork(&grid_dir, SAMPLE_APP_ID, "2147488308.png", &real_png),
            Err(ArtworkError::SymlinkRejected(_))
        ));

        let real_grid = dir.0.join("real-grid");
        fs::create_dir_all(&real_grid).unwrap();
        let link_grid = dir.0.join("link-grid");
        symlink(&real_grid, &link_grid).unwrap();
        assert!(matches!(
            install_artwork(&link_grid, SAMPLE_APP_ID, "2147488308.png", &real_png),
            Err(ArtworkError::SymlinkRejected(_))
        ));
    }

    fn touch(dir: &Path, name: &str) {
        fs::write(dir.join(name), b"art").unwrap();
    }

    #[test]
    fn remove_artwork_reports_removed_paths_when_the_directory_sync_fails() {
        fn failing(_: &Path) -> io::Result<()> {
            Err(io::Error::other("injected"))
        }
        let dir = TempDir::new();
        let grid = dir.0.join("grid");
        fs::create_dir_all(&grid).unwrap();
        touch(&grid, "2147488308.png");
        match remove_artwork_with(&grid, SAMPLE_APP_ID, failing) {
            Err(ArtworkError::RemovedUnsynced { removed, .. }) => {
                assert_eq!(removed, vec![grid.join("2147488308.png")]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(!grid.join("2147488308.png").exists());
    }

    #[test]
    fn remove_artwork_deletes_only_allowlisted_slots_for_the_app_id() {
        let dir = TempDir::new();
        let grid = dir.0.join("grid");
        fs::create_dir_all(&grid).unwrap();
        let names = [
            "2147488308.png",
            "2147488308p.jpg",
            "2147488308_hero.png",
            "2147488308_logo.jpg",
            "2147488308_icon.png",
        ];
        for name in names {
            touch(&grid, name);
        }
        let mut keep = vec![
            "2147488309.png",
            "2147488308.webp",
            "2147488308_banner.png",
            "notes.txt",
        ];
        // An upper-case extension is a different file only where names are
        // case-sensitive (Linux, where Steam's grid lives). On a
        // case-insensitive volume it is the allowlisted slot itself, so
        // creating it there would overwrite the file under test.
        if !grid.join("2147488308.PNG").exists() {
            keep.push("2147488308.PNG");
        }
        for name in keep.iter().copied() {
            touch(&grid, name);
        }
        let removed = remove_artwork(&grid, SAMPLE_APP_ID).unwrap();
        assert_eq!(removed.len(), names.len());
        for name in names {
            assert!(!grid.join(name).exists(), "{name}");
        }
        for name in keep {
            assert!(grid.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn remove_artwork_is_idempotent_and_tolerates_a_missing_grid_dir() {
        let dir = TempDir::new();
        let grid = dir.0.join("grid");
        assert!(remove_artwork(&grid, SAMPLE_APP_ID).unwrap().is_empty());
        assert!(!grid.exists());
        fs::create_dir_all(&grid).unwrap();
        assert!(remove_artwork(&grid, SAMPLE_APP_ID).unwrap().is_empty());
    }

    #[test]
    fn remove_artwork_rejects_non_shortcut_ids_and_parent_traversal() {
        let dir = TempDir::new();
        assert!(matches!(
            remove_artwork(&dir.0, 12345),
            Err(ArtworkError::InvalidAppId(12345))
        ));
        assert!(matches!(
            remove_artwork(dir.0.join("a/../b"), SAMPLE_APP_ID),
            Err(ArtworkError::PathTraversal(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn remove_artwork_refuses_symlinks_and_directories_at_slot_names() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new();
        let grid = dir.0.join("grid");
        fs::create_dir_all(&grid).unwrap();
        let real = dir.0.join("real.png");
        fs::write(&real, b"x").unwrap();
        symlink(&real, grid.join("2147488308.png")).unwrap();
        assert!(matches!(
            remove_artwork(&grid, SAMPLE_APP_ID),
            Err(ArtworkError::SymlinkRejected(_))
        ));
        assert!(real.exists());
        fs::remove_file(grid.join("2147488308.png")).unwrap();
        fs::create_dir(grid.join("2147488308_hero.png")).unwrap();
        assert!(remove_artwork(&grid, SAMPLE_APP_ID).is_err());

        let real_grid = dir.0.join("real-grid");
        fs::create_dir_all(&real_grid).unwrap();
        let link_grid = dir.0.join("link-grid");
        symlink(&real_grid, &link_grid).unwrap();
        assert!(matches!(
            remove_artwork(&link_grid, SAMPLE_APP_ID),
            Err(ArtworkError::SymlinkRejected(_))
        ));
    }
}
