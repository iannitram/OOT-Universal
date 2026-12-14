// SPDX-License-Identifier: GPL-3.0-only
//! Real per-user Desktop Entry and hicolor icon install and removal.
//!
//! The entry is generated from a [`LinuxInstallLayout`], so its `Exec` is the
//! stable launcher path through `current` and never changes across updates.
//! Every file is written to a temporary sibling and renamed into place.
//! Removal deletes only the regular files this module writes: the desktop
//! file and one icon per size in `ICON_SIZES`. Directories are left alone.
//!
//! The display name and window class are provisional until the owner freezes them.

use std::path::{Path, PathBuf};

use crate::linux_install::{LinuxInstallError, LinuxInstallLayout, ICON_NAME, ICON_SIZES};

/// Display name (provisional).
pub const APP_NAME: &str = "OOT Universal";
/// Window class the launcher window must set (provisional, equals the desktop id stem).
pub const STARTUP_WM_CLASS: &str = "oot-universal";

/// Errors from writing or removing the desktop entry and icons.
#[derive(Debug)]
pub enum DesktopEntryError {
    Layout(LinuxInstallError),
    /// The icon bytes are not a PNG of exactly the stated square size.
    InvalidIcon(u32),
    /// The same icon size was supplied twice.
    DuplicateIcon(u32),
    /// A path this module owns exists but is not a regular file; it is never touched.
    NotARegularFile(PathBuf),
    Io(std::io::Error),
}

impl std::fmt::Display for DesktopEntryError {
    // Formats a plain-language diagnostic for desktop entry or icon failures.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Layout(e) => write!(f, "{e}"),
            Self::InvalidIcon(n) => write!(f, "icon is not a {n}x{n} PNG"),
            Self::DuplicateIcon(n) => write!(f, "icon size {n} was supplied twice"),
            Self::NotARegularFile(p) => {
                write!(f, "{} exists and is not a regular file", p.display())
            }
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DesktopEntryError {}

impl From<std::io::Error> for DesktopEntryError {
    // Wraps an I/O error into `DesktopEntryError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<LinuxInstallError> for DesktopEntryError {
    // Wraps a layout/path error into `DesktopEntryError::Layout`.
    fn from(error: LinuxInstallError) -> Self {
        Self::Layout(error)
    }
}

/// The full text of the Desktop Entry file for this layout.
pub fn render_desktop_entry(layout: &LinuxInstallLayout) -> String {
    // `exec_path` holds no backslash (checked at layout construction), so it is
    // already a valid TryExec string value.
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={APP_NAME}\n\
         Exec={exec}\n\
         TryExec={try_exec}\n\
         Icon={ICON_NAME}\n\
         Terminal=false\n\
         Categories=Game;\n\
         StartupWMClass={STARTUP_WM_CLASS}\n",
        exec = layout.desktop_exec_value(),
        try_exec = layout.exec_path(),
    )
}

/// Write the Desktop Entry and the given `(size, PNG bytes)` icons. Returns
/// every path written. Icons are validated before anything is written.
pub fn install_desktop_entry(
    layout: &LinuxInstallLayout,
    icons: &[(u32, &[u8])],
) -> Result<Vec<PathBuf>, DesktopEntryError> {
    let mut targets = vec![(
        layout.desktop_file().to_path_buf(),
        render_desktop_entry(layout).into_bytes(),
    )];
    // Validate all icon sizes, headers, and destination paths before writing any file.
    let mut seen = Vec::new();
    for &(size, bytes) in icons {
        let path = layout.icon_path(size)?;
        if seen.contains(&size) {
            return Err(DesktopEntryError::DuplicateIcon(size));
        }
        if !is_square_png(bytes, size) {
            return Err(DesktopEntryError::InvalidIcon(size));
        }
        seen.push(size);
        targets.push((path, bytes.to_vec()));
    }
    for (path, _) in &targets {
        ensure_replaceable(path)?;
    }
    let mut written = Vec::with_capacity(targets.len());
    for (path, bytes) in targets {
        write_atomic(&path, &bytes)?;
        written.push(path);
    }
    Ok(written)
}

/// Delete the desktop file and the icon files, whichever exist. Returns the
/// paths removed. Refuses, before deleting anything, if one of them is not a
/// regular file.
pub fn remove_desktop_entry(
    layout: &LinuxInstallLayout,
) -> Result<Vec<PathBuf>, DesktopEntryError> {
    let mut owned = vec![layout.desktop_file().to_path_buf()];
    for size in ICON_SIZES {
        owned.push(layout.icon_path(size)?);
    }
    // Inspect every owned target with symlink_metadata first so symlinks/dirs abort before any unlink.
    let mut present = Vec::new();
    for path in owned {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => present.push(path),
            Ok(_) => return Err(DesktopEntryError::NotARegularFile(path)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    for path in &present {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(present)
}

/// PNG signature, then an IHDR chunk declaring exactly `size` x `size`.
fn is_square_png(bytes: &[u8], size: u32) -> bool {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let size = size.to_be_bytes();
    bytes.len() >= 24
        && bytes[..8] == SIGNATURE
        && bytes[12..16] == *b"IHDR"
        && bytes[16..20] == size
        && bytes[20..24] == size
}

/// An existing file or symlink may be replaced; a directory may not.
fn ensure_replaceable(path: &Path) -> Result<(), DesktopEntryError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Err(DesktopEntryError::NotARegularFile(path.to_path_buf())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Write to a temporary sibling, flush it to disk, then rename into place.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), DesktopEntryError> {
    use std::io::Write;

    let dir = path.parent().expect("owned paths have a parent");
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().expect("owned paths have a file name");
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = dir.join(temp_name);
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn layout() -> LinuxInstallLayout {
        LinuxInstallLayout::resolve(Some(OsStr::new("/home/example/.local/share")), None).unwrap()
    }

    /// Entry values per the Desktop Entry spec: `\s \n \t \r \\` escapes.
    fn unescape_value(value: &str) -> String {
        let mut out = String::new();
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('s') => out.push(' '),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => out.push(other),
                    None => panic!("dangling backslash"),
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// Exec argument unquoting per the spec: one double-quoted argument,
    /// `\" \` \$ \\` escapes inside it, then `%%` is a literal percent.
    fn parse_exec(value: &str) -> Vec<String> {
        let value = unescape_value(value);
        let mut args = Vec::new();
        let mut chars = value.chars().peekable();
        while let Some(&c) = chars.peek() {
            if c == ' ' {
                chars.next();
                continue;
            }
            assert_eq!(c, '"', "Exec argument must be quoted: {value}");
            chars.next();
            let mut arg = String::new();
            loop {
                match chars.next().expect("unterminated quote") {
                    '"' => break,
                    '\\' => arg.push(chars.next().expect("dangling escape")),
                    '%' => {
                        assert_eq!(chars.next(), Some('%'), "stray field code");
                        arg.push('%');
                    }
                    other => arg.push(other),
                }
            }
            args.push(arg);
        }
        args
    }

    fn keys(text: &str) -> Vec<(String, String)> {
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("[Desktop Entry]"));
        lines
            .filter(|l| !l.is_empty())
            .map(|l| {
                let (k, v) = l.split_once('=').expect("key=value line");
                (k.to_owned(), v.to_owned())
            })
            .collect()
    }

    fn get<'a>(entries: &'a [(String, String)], key: &str) -> &'a str {
        let mut found = entries.iter().filter(|(k, _)| k == key);
        let value = &found.next().unwrap_or_else(|| panic!("missing {key}")).1;
        assert!(found.next().is_none(), "duplicate {key}");
        value
    }

    #[test]
    fn rendered_entry_has_every_required_key() {
        let layout = layout();
        let text = render_desktop_entry(&layout);
        assert!(text.ends_with('\n') && !text.contains('\r'));
        let entries = keys(&text);
        assert_eq!(get(&entries, "Type"), "Application");
        assert_eq!(get(&entries, "Name"), APP_NAME);
        assert_eq!(get(&entries, "Icon"), "oot-universal");
        assert_eq!(get(&entries, "Terminal"), "false");
        assert_eq!(get(&entries, "Categories"), "Game;");
        assert_eq!(get(&entries, "StartupWMClass"), STARTUP_WM_CLASS);
        assert_eq!(get(&entries, "TryExec"), layout.exec_path());
    }

    #[test]
    fn exec_round_trips_to_the_stable_launcher_path() {
        let layout = layout();
        let text = render_desktop_entry(&layout);
        let entries = keys(&text);
        let exec = get(&entries, "Exec");
        assert_eq!(exec, layout.desktop_exec_value());
        assert_eq!(parse_exec(exec), vec![layout.exec_path().to_owned()]);
        assert!(layout
            .exec_path()
            .ends_with("/app/current/bin/oot-universal"));
    }

    #[test]
    fn exec_round_trips_with_awkward_but_legal_characters() {
        let layout = LinuxInstallLayout::resolve(
            Some(OsStr::new("/home/example/My Games (x86)/it's #1 & more")),
            None,
        )
        .unwrap();
        let text = render_desktop_entry(&layout);
        let entries = keys(&text);
        assert_eq!(
            parse_exec(get(&entries, "Exec")),
            vec![layout.exec_path().to_owned()]
        );
    }

    // Real files need a host path that is also a Linux absolute path, so these
    // run on Unix only.
    #[cfg(unix)]
    mod fs {
        use super::*;
        use crate::linux_install::{DESKTOP_FILE_NAME, ICON_SIZES};
        use std::fs;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Scratch(PathBuf);
        impl Scratch {
            fn new() -> Self {
                static N: AtomicUsize = AtomicUsize::new(0);
                let dir = std::env::temp_dir().join(format!(
                    "oot-desktop-entry-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                let _ = fs::remove_dir_all(&dir);
                fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }
            fn layout(&self) -> LinuxInstallLayout {
                LinuxInstallLayout::resolve(Some(self.0.as_os_str()), None).unwrap()
            }
        }
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        /// Authored PNG header: signature plus an IHDR chunk with the given size.
        fn png(size: u32) -> Vec<u8> {
            let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
            bytes.extend_from_slice(&13u32.to_be_bytes());
            bytes.extend_from_slice(b"IHDR");
            bytes.extend_from_slice(&size.to_be_bytes());
            bytes.extend_from_slice(&size.to_be_bytes());
            bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
            bytes
        }

        fn all_icons() -> Vec<(u32, Vec<u8>)> {
            ICON_SIZES.iter().map(|&n| (n, png(n))).collect()
        }

        fn install_all(layout: &LinuxInstallLayout) -> Result<Vec<PathBuf>, DesktopEntryError> {
            let icons = all_icons();
            let refs: Vec<(u32, &[u8])> = icons.iter().map(|(n, b)| (*n, b.as_slice())).collect();
            install_desktop_entry(layout, &refs)
        }

        #[test]
        fn install_writes_entry_and_icons_and_reports_them() {
            let s = Scratch::new();
            let layout = s.layout();
            let written = install_all(&layout).unwrap();
            let mut expected = vec![layout.desktop_file().to_path_buf()];
            for n in ICON_SIZES {
                expected.push(layout.icon_path(n).unwrap());
            }
            assert_eq!(written, expected);
            assert_eq!(
                fs::read_to_string(layout.desktop_file()).unwrap(),
                render_desktop_entry(&layout)
            );
            assert_eq!(
                layout.desktop_file().file_name().unwrap(),
                DESKTOP_FILE_NAME
            );
            for n in ICON_SIZES {
                assert_eq!(fs::read(layout.icon_path(n).unwrap()).unwrap(), png(n));
            }
        }

        #[test]
        fn install_leaves_no_temporary_files_and_is_repeatable() {
            let s = Scratch::new();
            let layout = s.layout();
            install_all(&layout).unwrap();
            fs::write(layout.desktop_file(), "stale").unwrap();
            install_all(&layout).unwrap();
            assert_eq!(
                fs::read_to_string(layout.desktop_file()).unwrap(),
                render_desktop_entry(&layout)
            );
            let mut dirs = vec![layout.desktop_file().parent().unwrap().to_path_buf()];
            for n in ICON_SIZES {
                dirs.push(layout.icon_path(n).unwrap().parent().unwrap().to_path_buf());
            }
            for dir in dirs {
                for entry in fs::read_dir(dir).unwrap() {
                    let name = entry.unwrap().file_name().into_string().unwrap();
                    assert!(!name.ends_with(".tmp"), "{name}");
                }
            }
        }

        #[test]
        fn invalid_icons_write_nothing() {
            let s = Scratch::new();
            let layout = s.layout();
            let good = png(48);
            let wrong_size = png(64);
            let not_png = b"not a png at all, but long enough to hold a header".to_vec();
            type Icons<'a> = Vec<(u32, &'a [u8])>;
            let cases: Vec<(Icons, &str)> = vec![
                (vec![(48, &good), (128, &wrong_size)], "mismatched"),
                (vec![(48, &not_png)], "not png"),
                (vec![(48, &good[..10])], "truncated"),
                (vec![(48, &good), (48, &good)], "duplicate"),
                (vec![(64, &wrong_size)], "unsupported size"),
            ];
            for (icons, label) in cases {
                assert!(install_desktop_entry(&layout, &icons).is_err(), "{label}");
                assert!(!layout.desktop_file().exists(), "{label}");
                assert!(!layout.data_home().join("icons").exists(), "{label}");
            }
        }

        #[test]
        fn remove_deletes_exactly_what_install_wrote() {
            let s = Scratch::new();
            let layout = s.layout();
            let neighbour = layout.desktop_file().with_file_name("other.desktop");
            let other_icon = layout
                .icon_path(48)
                .unwrap()
                .with_file_name("other-app.png");
            fs::create_dir_all(neighbour.parent().unwrap()).unwrap();
            fs::create_dir_all(other_icon.parent().unwrap()).unwrap();
            fs::write(&neighbour, "keep").unwrap();
            fs::write(&other_icon, "keep").unwrap();

            let written = install_all(&layout).unwrap();
            let mut removed = remove_desktop_entry(&layout).unwrap();
            let mut written_sorted = written.clone();
            written_sorted.sort();
            removed.sort();
            assert_eq!(removed, written_sorted);
            for path in &written {
                assert!(!path.exists());
            }
            assert_eq!(fs::read_to_string(&neighbour).unwrap(), "keep");
            assert_eq!(fs::read_to_string(&other_icon).unwrap(), "keep");
            assert!(layout.desktop_file().parent().unwrap().is_dir());
        }

        #[test]
        fn remove_with_nothing_installed_is_a_no_op() {
            let s = Scratch::new();
            assert!(remove_desktop_entry(&s.layout()).unwrap().is_empty());
        }

        #[test]
        fn remove_refuses_a_directory_in_the_way_and_deletes_nothing() {
            let s = Scratch::new();
            let layout = s.layout();
            install_all(&layout).unwrap();
            let icon = layout.icon_path(256).unwrap();
            fs::remove_file(&icon).unwrap();
            fs::create_dir(&icon).unwrap();
            match remove_desktop_entry(&layout) {
                Err(DesktopEntryError::NotARegularFile(p)) => assert_eq!(p, icon),
                other => panic!("{other:?}"),
            }
            assert!(layout.desktop_file().is_file());
            assert!(layout.icon_path(48).unwrap().is_file());
        }

        #[cfg(unix)]
        #[test]
        fn remove_refuses_a_symlink_it_did_not_write() {
            let s = Scratch::new();
            let layout = s.layout();
            let target = s.0.join("elsewhere");
            fs::write(&target, "keep").unwrap();
            fs::create_dir_all(layout.desktop_file().parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&target, layout.desktop_file()).unwrap();
            assert!(matches!(
                remove_desktop_entry(&layout),
                Err(DesktopEntryError::NotARegularFile(_))
            ));
            assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        }
    }
}
