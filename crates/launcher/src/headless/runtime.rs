use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub use oot_platform_support::windows_paths::resolve_windows_game_executable;

/// Resolves the on-device compiled Windows ProjectReLink game executable inside `generation_dir`
/// in pinned ProjectReLink priority order (`relink-game.exe`, `bin/relink-game.exe`, `relink.exe`),
/// rejecting empty, NUL, `..`, symlink, or non-regular candidates with [`io::ErrorKind::InvalidInput`].
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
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

/// Resolves the on-device compiled Android ProjectReLink shared game library inside `generation_dir`
/// in pinned priority order (`librelink_game.so`, `lib/arm64-v8a/librelink_game.so`, `librelink.so`),
/// rejecting empty, NUL, `..`, symlink, or non-regular candidates with [`io::ErrorKind::InvalidInput`].
pub fn resolve_android_game_library(generation_dir: &Path) -> Result<PathBuf, io::Error> {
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
                        "Android game library candidate must be a real non-symlink regular file",
                    ))
                } else {
                    Ok(true)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    };

    let direct = generation_dir.join("librelink_game.so");
    if probe(&direct)? {
        return Ok(direct);
    }

    let lib_dir = generation_dir.join("lib");
    match std::fs::symlink_metadata(&lib_dir) {
        Ok(lib_meta) => {
            if lib_meta.file_type().is_symlink() || !lib_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation `lib` entry must be a real non-symlink directory",
                ));
            }
            let abi_dir = lib_dir.join("arm64-v8a");
            match std::fs::symlink_metadata(&abi_dir) {
                Ok(abi_meta) => {
                    if abi_meta.file_type().is_symlink() || !abi_meta.file_type().is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "generation `lib/arm64-v8a` entry must be a real non-symlink directory",
                        ));
                    }
                    let in_abi = abi_dir.join("librelink_game.so");
                    if probe(&in_abi)? {
                        return Ok(in_abi);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let legacy = generation_dir.join("librelink.so");
    if probe(&legacy)? {
        return Ok(legacy);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no Android game library (librelink_game.so, lib/arm64-v8a/librelink_game.so, or librelink.so) found in generation directory",
    ))
}

/// Resolves the Android runtime shared library path inside a verified generation directory `gen_dir`.
///
/// Probes [`resolve_android_game_library`] (`librelink_game.so`, `lib/arm64-v8a/librelink_game.so`,
/// `librelink.so`) and defaults back to `gen_dir.join("librelink_game.so")` when missing or rejected
/// so downstream launch validation fails closed rather than silently falling back to an unverified binary.
pub fn resolve_android_generation_runtime_executable(gen_dir: &Path) -> PathBuf {
    resolve_android_game_library(gen_dir).unwrap_or_else(|_| gen_dir.join("librelink_game.so"))
}

/// Resolves the platform runtime executable path inside a verified generation directory `gen_dir`.
///
/// Delegates to [`resolve_windows_generation_runtime_executable`] on Windows,
/// [`resolve_macos_generation_runtime_executable`] on macOS,
/// [`resolve_android_generation_runtime_executable`] on Android, and returns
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
    #[cfg(target_os = "android")]
    {
        resolve_android_generation_runtime_executable(gen_dir)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "android")))]
    {
        gen_dir.join("relink")
    }
}

/// Discovers an installed Windows ProjectReLink game executable in portable sibling `game/`
/// layout beside `launcher_exe` first, then scans `generations_roots` (newest-first by mtime and
/// directory name) for a generation passing `verify_windows_relink_game_generation`.
pub fn discover_installed_windows_runtime_in(
    generations_roots: &[PathBuf],
    launcher_exe: Option<&Path>,
) -> Option<PathBuf> {
    const MAX_GEN_ENTRIES: usize = 256;

    if let Some(exe) = launcher_exe {
        if let Some(parent) = exe.parent().filter(|p| !p.as_os_str().is_empty()) {
            let sibling_game = parent.join("game");
            if let Ok(resolved) = resolve_windows_game_executable(&sibling_game) {
                return Some(resolved);
            }
        }
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    {
        use super::layout::is_symlink_or_reparse_meta;
        use oot_build_probe::windows_relink_game::verify_windows_relink_game_generation;
        use std::cmp::Reverse;
        use std::time::UNIX_EPOCH;

        for root in generations_roots {
            let Ok(root_meta) = std::fs::symlink_metadata(root) else {
                continue;
            };
            if is_symlink_or_reparse_meta(&root_meta) || !root_meta.is_dir() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            let mut candidates: Vec<(u128, String, PathBuf)> = Vec::new();
            for entry in entries.take(MAX_GEN_ENTRIES) {
                let Ok(entry) = entry else {
                    continue;
                };
                let path = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let mtime_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                candidates.push((mtime_nanos, name, path));
            }
            candidates.sort_by(|a, b| Reverse((&a.0, &a.1)).cmp(&Reverse((&b.0, &b.1))));
            for (_, _, gen_dir) in candidates {
                if verify_windows_relink_game_generation(&gen_dir).is_ok() {
                    if let Ok(exe) = resolve_windows_game_executable(&gen_dir) {
                        return Some(exe);
                    }
                }
            }
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    let _ = generations_roots;

    None
}

/// Discovers an installed Windows ProjectReLink game executable from sibling `game/` beside
/// `launcher_exe` or verified generations under `%LOCALAPPDATA%\OOT-Universal\generations`.
#[cfg(windows)]
pub fn discover_installed_windows_runtime(launcher_exe: Option<&Path>) -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        roots.push(
            PathBuf::from(local_app_data)
                .join("OOT-Universal")
                .join("generations"),
        );
    }
    discover_installed_windows_runtime_in(&roots, launcher_exe)
}

#[cfg(all(
    test,
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )
))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_DIR: AtomicUsize = AtomicUsize::new(0);

    fn minimal_pe32_plus(is_dll: bool) -> Vec<u8> {
        let mut buf = vec![0u8; 0x400];
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        buf[0x80..0x84].copy_from_slice(b"PE\0\0");
        buf[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes()); // AMD64
        buf[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // 1 section
        buf[0x94..0x96].copy_from_slice(&0xF0u16.to_le_bytes()); // optional header size
        let chars: u16 = if is_dll { 0x2002 } else { 0x0002 };
        buf[0x96..0x98].copy_from_slice(&chars.to_le_bytes());
        // Optional header at 0x98..0x188
        buf[0x98..0x9A].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
        buf[0x98 + 32..0x98 + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SectionAlignment
        buf[0x98 + 36..0x98 + 40].copy_from_slice(&0x0200u32.to_le_bytes()); // FileAlignment
        buf[0x98 + 56..0x98 + 60].copy_from_slice(&0x2000u32.to_le_bytes()); // SizeOfImage
        buf[0x98 + 60..0x98 + 64].copy_from_slice(&0x0200u32.to_le_bytes()); // SizeOfHeaders
        buf[0x98 + 68..0x98 + 70].copy_from_slice(&3u16.to_le_bytes()); // Subsystem = CUI
        buf[0x98 + 108..0x98 + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
                                                                           // Section header at 0x188..0x1B0
        buf[0x188..0x18E].copy_from_slice(b".text\0");
        buf[0x188 + 8..0x188 + 12].copy_from_slice(&0x100u32.to_le_bytes()); // VirtualSize
        buf[0x188 + 12..0x188 + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
        buf[0x188 + 16..0x188 + 20].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfRawData
        buf[0x188 + 20..0x188 + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData
        buf
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(64);
        for b in digest {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }

    fn write_verified_generation(gen_dir: &Path) {
        std::fs::create_dir_all(gen_dir).unwrap();
        let exe = minimal_pe32_plus(false);
        let dll = minimal_pe32_plus(true);
        let image = b"oot-test-image-bin";
        std::fs::write(gen_dir.join("relink-game.exe"), &exe).unwrap();
        std::fs::write(gen_dir.join("relink_vk.dll"), &dll).unwrap();
        std::fs::write(gen_dir.join("image.bin"), image).unwrap();
        let manifest = format!(
            "format_version=1\nartifact_id=oot-build.relink-game-windows.v1\nrelink_exe_size={}\nrelink_exe_sha256={}\nrelink_vk_dll_size={}\nrelink_vk_dll_sha256={}\nimage_size={}\nimage_sha256={}\n",
            exe.len(),
            sha256_hex(&exe),
            dll.len(),
            sha256_hex(&dll),
            image.len(),
            sha256_hex(image),
        );
        std::fs::write(gen_dir.join("artifact.manifest"), manifest).unwrap();
        oot_build_probe::windows_relink_game::verify_windows_relink_game_generation(gen_dir)
            .expect("synthetic Windows generation fixture should verify");
    }

    #[test]
    fn discover_installed_windows_runtime_finds_sibling_game_and_verified_generation() {
        #[cfg(windows)]
        let temp_root = std::env::temp_dir();
        #[cfg(not(windows))]
        let temp_root =
            std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let base = temp_root.join(format!(
            "oot-win-runtime-discover-{}-{}",
            std::process::id(),
            NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let gens = base.join("generations");
        let gen_old = gens.join("generation-0001");
        let gen_bad = gens.join("generation-9999");
        write_verified_generation(&gen_old);
        std::fs::create_dir_all(&gen_bad).unwrap();
        std::fs::write(gen_bad.join("relink-game.exe"), b"corrupt-not-verified").unwrap();

        let launcher_dir = base.join("bin");
        std::fs::create_dir_all(&launcher_dir).unwrap();
        let launcher_exe = launcher_dir.join("oot-universal.exe");
        std::fs::write(&launcher_exe, b"launcher").unwrap();

        // Without sibling game/, skips unverified generation-9999 and finds verified generation-0001.
        let found_gen =
            discover_installed_windows_runtime_in(std::slice::from_ref(&gens), Some(&launcher_exe));
        assert_eq!(found_gen, Some(gen_old.join("relink-game.exe")));

        // With portable sibling game/relink-game.exe beside launcher_exe, prefers sibling game/.
        let sibling_game = launcher_dir.join("game");
        std::fs::create_dir_all(&sibling_game).unwrap();
        let sibling_exe = sibling_game.join("relink-game.exe");
        std::fs::write(&sibling_exe, b"portable").unwrap();
        let found_sibling = discover_installed_windows_runtime_in(&[gens], Some(&launcher_exe));
        assert_eq!(found_sibling, Some(sibling_exe));

        let _ = std::fs::remove_dir_all(&base);
    }
}
