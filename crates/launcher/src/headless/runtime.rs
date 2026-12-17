use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use oot_platform_support::windows_paths::resolve_windows_game_executable;

/// Resolves the on-device compiled Windows ProjectReLink game executable inside `generation_dir`
/// in pinned ProjectReLink priority order (`relink-game.exe`, `bin/relink-game.exe`, `relink.exe`),
/// rejecting empty, NUL, `..`, symlink, or non-regular candidates with [`io::ErrorKind::InvalidInput`].
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn resolve_windows_game_executable(generation_dir: &Path) -> Result<PathBuf, io::Error> {
    let raw = generation_dir.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not be empty or contain NUL bytes",
        ));
    }
    if raw
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not contain `..` traversal",
        ));
    }

    let mut cursor = PathBuf::new();
    for component in generation_dir.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir | Component::CurDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation directory path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "generation directory path must not contain `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "generation directory and its ancestors must be real non-symlink directories",
            ));
        }
    }

    let root_meta = std::fs::symlink_metadata(generation_dir)?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory must be a real non-symlink directory",
        ));
    }

    let probe = |candidate: &Path| -> Result<bool, io::Error> {
        match std::fs::symlink_metadata(candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Windows game executable candidate must be a real non-symlink regular file",
                    ))
                } else {
                    Ok(true)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    };

    let direct = generation_dir.join("relink-game.exe");
    if probe(&direct)? {
        return Ok(direct);
    }

    let bin_dir = generation_dir.join("bin");
    match std::fs::symlink_metadata(&bin_dir) {
        Ok(bin_meta) => {
            if bin_meta.file_type().is_symlink() || !bin_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation `bin` entry must be a real non-symlink directory",
                ));
            }
            let in_bin = bin_dir.join("relink-game.exe");
            if probe(&in_bin)? {
                return Ok(in_bin);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let legacy = generation_dir.join("relink.exe");
    if probe(&legacy)? {
        return Ok(legacy);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no Windows game executable (relink-game.exe, bin/relink-game.exe, or relink.exe) found in generation directory",
    ))
}

/// Resolves the Windows runtime executable path inside a verified generation directory `gen_dir`.
///
/// Probes [`resolve_windows_game_executable`] (`relink-game.exe`, `bin/relink-game.exe`,
/// `relink.exe`) and defaults back to `gen_dir.join("relink-game.exe")` when missing or rejected
/// (for example, on a poisoned symlink or Win32 reparse point) so downstream launch validation
/// fails closed rather than silently falling back to an unverified binary.
pub fn resolve_windows_generation_runtime_executable(gen_dir: &Path) -> PathBuf {
    resolve_windows_game_executable(gen_dir).unwrap_or_else(|_| gen_dir.join("relink-game.exe"))
}

/// Resolves the on-device compiled macOS ProjectReLink game executable inside `generation_dir`
/// in pinned ProjectReLink priority order (`relink-game`, `bin/relink-game`, `relink`),
/// rejecting empty, NUL, `..`, symlink, or non-regular candidates with [`io::ErrorKind::InvalidInput`].
pub fn resolve_macos_game_executable(generation_dir: &Path) -> Result<PathBuf, io::Error> {
    let raw = generation_dir.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not be empty or contain NUL bytes",
        ));
    }
    if raw
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not contain `..` traversal",
        ));
    }

    let mut cursor = PathBuf::new();
    for component in generation_dir.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir | Component::CurDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation directory path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "generation directory path must not contain `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "generation directory and its ancestors must be real non-symlink directories",
            ));
        }
    }

    let root_meta = std::fs::symlink_metadata(generation_dir)?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory must be a real non-symlink directory",
        ));
    }

    let probe = |candidate: &Path| -> Result<bool, io::Error> {
        match std::fs::symlink_metadata(candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "macOS game executable candidate must be a real non-symlink regular file",
                    ))
                } else {
                    Ok(true)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    };

    let direct = generation_dir.join("relink-game");
    if probe(&direct)? {
        return Ok(direct);
    }

    let bin_dir = generation_dir.join("bin");
    match std::fs::symlink_metadata(&bin_dir) {
        Ok(bin_meta) => {
            if bin_meta.file_type().is_symlink() || !bin_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation `bin` entry must be a real non-symlink directory",
                ));
            }
            let in_bin = bin_dir.join("relink-game");
            if probe(&in_bin)? {
                return Ok(in_bin);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let legacy = generation_dir.join("relink");
    if probe(&legacy)? {
        return Ok(legacy);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no macOS game executable (relink-game, bin/relink-game, or relink) found in generation directory",
    ))
}

/// Resolves the macOS runtime executable path inside a verified generation directory `gen_dir`.
///
/// Probes [`resolve_macos_game_executable`] (`relink-game`, `bin/relink-game`, `relink`) and
/// defaults back to `gen_dir.join("relink-game")` when missing or rejected so downstream launch
/// validation fails closed rather than silently falling back to an unverified binary.
pub fn resolve_macos_generation_runtime_executable(gen_dir: &Path) -> PathBuf {
    resolve_macos_game_executable(gen_dir).unwrap_or_else(|_| gen_dir.join("relink-game"))
}

/// Resolves the platform runtime executable path inside a verified generation directory `gen_dir`.
///
/// Delegates to [`resolve_windows_generation_runtime_executable`] on Windows,
/// [`resolve_macos_generation_runtime_executable`] on macOS, and returns
/// `gen_dir.join("relink")` on other targets.
pub fn resolve_generation_runtime_executable(gen_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        resolve_windows_generation_runtime_executable(gen_dir)
    }
    #[cfg(target_os = "macos")]
    {
        resolve_macos_generation_runtime_executable(gen_dir)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        gen_dir.join("relink")
    }
}
