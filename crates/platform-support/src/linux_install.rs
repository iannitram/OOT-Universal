// SPDX-License-Identifier: GPL-3.0-only
//! Per-user XDG install layout for Linux and SteamOS.
//!
//! ```text
//! $XDG_DATA_HOME/oot-universal/app/versions/<version>/   one directory per release
//! $XDG_DATA_HOME/oot-universal/app/current              symlink to versions/<version>
//! $XDG_DATA_HOME/oot-universal/app/install-state.json   installer state file
//! $XDG_DATA_HOME/applications/oot-universal.desktop     Desktop Entry
//! $XDG_DATA_HOME/icons/hicolor/<N>x<N>/apps/oot-universal.png
//! ```
//!
//! The launcher is always started through `app/current/bin/oot-universal`.
//! That string never changes across updates or rollbacks, because Steam
//! derives a non-Steam shortcut's AppID from CRC32(Exe + AppName): moving the
//! Exec path would orphan the shortcut, its artwork and its playtime.
//!
//! The binary name and desktop id are provisional until the owner freezes them.
//! Path computation touches no filesystem; only `activate_version` and
//! `current_version` (Unix only) do, and only below the layout's own `app`
//! directory.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::desktop_exec::{desktop_exec, ExecPathError};
use crate::linux_paths::{resolve_linux_data_home, LinuxSavePathError};

/// Directory below the data home that holds everything this app owns.
pub const APP_DIR_NAME: &str = "oot-universal";
/// Launcher file name inside a version directory's `bin/`.
pub const LAUNCHER_NAME: &str = "oot-universal";
/// Desktop Entry file name (provisional desktop id).
pub const DESKTOP_FILE_NAME: &str = "oot-universal.desktop";
/// Icon base name inside `hicolor/<N>x<N>/apps/`.
pub const ICON_NAME: &str = "oot-universal";
/// Name of the stable symlink that selects the active version.
pub const CURRENT_LINK_NAME: &str = "current";
/// Name of the installer state file.
pub const STATE_FILE_NAME: &str = "install-state.json";
/// Longest accepted version label.
pub const MAX_VERSION_LEN: usize = 64;
/// Square hicolor sizes the installer provides.
pub const ICON_SIZES: [u32; 3] = [48, 128, 256];

/// Errors from layout resolution and version activation.
#[derive(Debug)]
pub enum LinuxInstallError {
    DataHome(LinuxSavePathError),
    /// Version label is empty, too long, `current`, does not start with an
    /// alphanumeric, or has characters outside `[A-Za-z0-9._+-]`.
    InvalidVersion,
    /// Icon size is not one of [`ICON_SIZES`].
    UnsupportedIconSize(u32),
    /// The Exec path fails the Desktop Entry rules.
    Exec(ExecPathError),
    /// The Exec path holds a character Steam shortcut paths forbid.
    ForbiddenExecChar,
    /// The version directory does not exist as a real directory.
    MissingVersionDir,
    /// `bin/oot-universal` in the version directory is not an executable file.
    MissingLauncher,
    /// `current` exists and is not a symlink; it is never replaced.
    CurrentNotSymlink,
    Io(std::io::Error),
}

impl std::fmt::Display for LinuxInstallError {
    // Formats a plain-language install layout or version activation error.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DataHome(e) => write!(f, "{e}"),
            Self::InvalidVersion => f.write_str("install version label is not allowed"),
            Self::UnsupportedIconSize(n) => write!(f, "icon size {n} is not provided"),
            Self::Exec(e) => write!(f, "{e}"),
            Self::ForbiddenExecChar => {
                f.write_str("launcher path contains a character Steam shortcuts forbid")
            }
            Self::MissingVersionDir => f.write_str("version directory does not exist"),
            Self::MissingLauncher => {
                f.write_str("version directory has no executable launcher in bin/")
            }
            Self::CurrentNotSymlink => f.write_str("`current` exists and is not a symlink"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for LinuxInstallError {}

impl From<std::io::Error> for LinuxInstallError {
    // Wraps an I/O error into `LinuxInstallError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Every path of the per-user install, derived from one data home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxInstallLayout {
    data_home: PathBuf,
    exec_path: String,
    app_root: PathBuf,
    versions_dir: PathBuf,
    current_link: PathBuf,
    state_file: PathBuf,
    desktop_file: PathBuf,
}

impl LinuxInstallLayout {
    /// Build the layout from explicit `XDG_DATA_HOME` and `HOME` values.
    pub fn resolve(
        xdg_data_home: Option<&OsStr>,
        home: Option<&OsStr>,
    ) -> Result<Self, LinuxInstallError> {
        let data_home =
            resolve_linux_data_home(xdg_data_home, home).map_err(LinuxInstallError::DataHome)?;
        Self::from_data_home(data_home)
    }

    /// Build the layout from the process environment.
    pub fn resolve_from_env() -> Result<Self, LinuxInstallError> {
        let xdg = std::env::var_os("XDG_DATA_HOME");
        let home = std::env::var_os("HOME");
        Self::resolve(xdg.as_deref(), home.as_deref())
    }

    /// Validates `data_home` for Desktop Entry and Steam shortcut compatibility
    /// and computes every path in the per-user install layout.
    fn from_data_home(data_home: PathBuf) -> Result<Self, LinuxInstallError> {
        let text = data_home
            .to_str()
            .ok_or(LinuxInstallError::DataHome(LinuxSavePathError::NonUtf8))?;
        // Built with '/' on purpose: the Exec string is a Linux path on every host.
        // Windows `join` adds backslashes; they are separators there, not content.
        let text = if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text.to_owned()
        };
        // One directory, one spelling: `.` segments and repeated or trailing
        // slashes would otherwise change the Exec string, and with it the AppID.
        let normalised = text
            .split('/')
            .filter(|segment| !segment.is_empty() && *segment != ".")
            .collect::<Vec<_>>()
            .join("/");
        let exec_path =
            format!("/{normalised}/{APP_DIR_NAME}/app/{CURRENT_LINK_NAME}/bin/{LAUNCHER_NAME}");
        // Steam shortcut paths forbid these on top of the Desktop Entry rules.
        if exec_path
            .bytes()
            .any(|b| matches!(b, b'"' | b'\\' | b'$' | b'`' | b'%'))
        {
            return Err(LinuxInstallError::ForbiddenExecChar);
        }
        desktop_exec(&exec_path).map_err(LinuxInstallError::Exec)?;

        let app_root = data_home.join(APP_DIR_NAME).join("app");
        Ok(Self {
            versions_dir: app_root.join("versions"),
            current_link: app_root.join(CURRENT_LINK_NAME),
            state_file: app_root.join(STATE_FILE_NAME),
            desktop_file: data_home.join("applications").join(DESKTOP_FILE_NAME),
            app_root,
            exec_path,
            data_home,
        })
    }

    /// `<data home>/oot-universal/app`.
    pub fn app_root(&self) -> &Path {
        &self.app_root
    }

    /// `<app>/versions`.
    pub fn versions_dir(&self) -> &Path {
        &self.versions_dir
    }

    /// `<app>/current`, the symlink naming the active version.
    pub fn current_link(&self) -> &Path {
        &self.current_link
    }

    /// `<app>/install-state.json`.
    pub fn state_file(&self) -> &Path {
        &self.state_file
    }

    /// `<data home>/applications/oot-universal.desktop`.
    pub fn desktop_file(&self) -> &Path {
        &self.desktop_file
    }

    /// The validated XDG data home all paths hang from.
    pub fn data_home(&self) -> &Path {
        &self.data_home
    }

    /// The stable launcher path used for the desktop `Exec` and the Steam
    /// shortcut `Exe`. It goes through `current` and never names a version.
    pub fn exec_path(&self) -> &str {
        &self.exec_path
    }

    /// The `Exec` key value for this layout's launcher.
    pub fn desktop_exec_value(&self) -> String {
        // Checked in `from_data_home`.
        desktop_exec(&self.exec_path).expect("exec path validated at construction")
    }

    /// `<app>/versions/<version>`.
    pub fn version_dir(&self, version: &str) -> Result<PathBuf, LinuxInstallError> {
        validate_version(version)?;
        Ok(self.versions_dir.join(version))
    }

    /// The launcher inside a specific version directory (what `current` resolves to).
    pub fn version_launcher(&self, version: &str) -> Result<PathBuf, LinuxInstallError> {
        Ok(self.version_dir(version)?.join("bin").join(LAUNCHER_NAME))
    }

    /// `<data home>/icons/hicolor/<N>x<N>/apps/oot-universal.png`.
    pub fn icon_path(&self, size: u32) -> Result<PathBuf, LinuxInstallError> {
        if !ICON_SIZES.contains(&size) {
            return Err(LinuxInstallError::UnsupportedIconSize(size));
        }
        Ok(self
            .data_home
            .join("icons")
            .join("hicolor")
            .join(format!("{size}x{size}"))
            .join("apps")
            .join(format!("{ICON_NAME}.png")))
    }
}

/// Accept `[A-Za-z0-9._+-]{1,64}` starting alphanumeric, and not `current`.
pub fn validate_version(version: &str) -> Result<(), LinuxInstallError> {
    let ok = version.len() <= MAX_VERSION_LEN
        && version
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
        && version != CURRENT_LINK_NAME;
    if ok {
        Ok(())
    } else {
        Err(LinuxInstallError::InvalidVersion)
    }
}

/// Point `current` at `versions/<version>` with one atomic rename. Used for
/// both update and rollback. The link target is relative, so the tree can move.
#[cfg(unix)]
pub fn activate_version(
    layout: &LinuxInstallLayout,
    version: &str,
) -> Result<(), LinuxInstallError> {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = layout.version_dir(version)?;
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {}
        _ => return Err(LinuxInstallError::MissingVersionDir),
    }
    // Fail closed: `current` must keep resolving to a runnable launcher.
    match std::fs::metadata(layout.version_launcher(version)?) {
        Ok(meta) if meta.is_file() && meta.permissions().mode() & 0o111 != 0 => {}
        _ => return Err(LinuxInstallError::MissingLauncher),
    }
    match std::fs::symlink_metadata(layout.current_link()) {
        Ok(meta) if !meta.file_type().is_symlink() => {
            return Err(LinuxInstallError::CurrentNotSymlink)
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    let temp = layout
        .app_root()
        .join(format!(".current.{}.tmp", std::process::id()));
    match std::fs::remove_file(&temp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Stage a relative symlink (`versions/<version>`) and atomically rename it onto `current`.
    symlink(Path::new("versions").join(version), &temp)?;
    if let Err(e) = std::fs::rename(&temp, layout.current_link()) {
        let _ = std::fs::remove_file(&temp);
        return Err(e.into());
    }
    Ok(())
}

/// The version `current` names, or `None` when no version is active.
#[cfg(unix)]
pub fn current_version(layout: &LinuxInstallLayout) -> Result<Option<String>, LinuxInstallError> {
    let target = match std::fs::read_link(layout.current_link()) {
        Ok(target) => target,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
            return Err(LinuxInstallError::CurrentNotSymlink)
        }
        Err(e) => return Err(e.into()),
    };
    let name = target
        .strip_prefix("versions")
        .ok()
        .and_then(|rest| rest.to_str())
        .ok_or(LinuxInstallError::InvalidVersion)?;
    validate_version(name)?;
    Ok(Some(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> LinuxInstallLayout {
        LinuxInstallLayout::resolve(
            Some(OsStr::new("/home/example/.local/share")),
            Some(OsStr::new("/home/example")),
        )
        .unwrap()
    }

    #[test]
    fn paths_follow_the_xdg_layout() {
        let l = layout();
        let base = PathBuf::from("/home/example/.local/share");
        assert_eq!(l.app_root(), base.join("oot-universal/app"));
        assert_eq!(l.versions_dir(), base.join("oot-universal/app/versions"));
        assert_eq!(l.current_link(), base.join("oot-universal/app/current"));
        assert_eq!(
            l.state_file(),
            base.join("oot-universal/app/install-state.json")
        );
        assert_eq!(
            l.desktop_file(),
            base.join("applications/oot-universal.desktop")
        );
        assert_eq!(
            l.version_dir("1.2.3").unwrap(),
            base.join("oot-universal/app/versions/1.2.3")
        );
        assert_eq!(
            l.version_launcher("1.2.3").unwrap(),
            base.join("oot-universal/app/versions/1.2.3/bin/oot-universal")
        );
        assert_eq!(
            l.icon_path(128).unwrap(),
            base.join("icons/hicolor/128x128/apps/oot-universal.png")
        );
    }

    #[test]
    fn falls_back_to_home_local_share() {
        let l = LinuxInstallLayout::resolve(None, Some(OsStr::new("/home/example"))).unwrap();
        assert_eq!(
            l.exec_path(),
            "/home/example/.local/share/oot-universal/app/current/bin/oot-universal"
        );
    }

    #[test]
    fn exec_path_goes_through_current_and_never_names_a_version() {
        let l = layout();
        assert_eq!(
            l.exec_path(),
            "/home/example/.local/share/oot-universal/app/current/bin/oot-universal"
        );
        assert!(!l.exec_path().contains("versions"));
        assert_eq!(l.desktop_exec_value(), format!("\"{}\"", l.exec_path()));
    }

    #[test]
    fn equivalent_data_home_spellings_give_one_exec_path() {
        let canonical = "/home/example/.local/share/oot-universal/app/current/bin/oot-universal";
        for spelling in [
            "/home/example/.local/share",
            "/home/example/.local/share/",
            "/home/example/./.local/share",
            "/home/example//.local/share",
            "//home/example/.local/./share//",
            "/home/example/.local/share/.",
        ] {
            let l = LinuxInstallLayout::resolve(Some(OsStr::new(spelling)), None).unwrap();
            assert_eq!(l.exec_path(), canonical, "{spelling:?}");
        }
        let from_home =
            LinuxInstallLayout::resolve(None, Some(OsStr::new("/home/example/./"))).unwrap();
        assert_eq!(from_home.exec_path(), canonical);
    }

    #[test]
    fn data_home_errors_pass_through() {
        assert!(matches!(
            LinuxInstallLayout::resolve(None, None),
            Err(LinuxInstallError::DataHome(LinuxSavePathError::MissingHome))
        ));
        assert!(matches!(
            LinuxInstallLayout::resolve(Some(OsStr::new("rel")), None),
            Err(LinuxInstallError::DataHome(
                LinuxSavePathError::RelativeRoot
            ))
        ));
    }

    #[test]
    fn rejects_data_homes_whose_exec_path_is_unusable() {
        for bad in ["/home/a=b", "/home/caf\u{e9}", "/home/a b\u{1}"] {
            assert!(
                matches!(
                    LinuxInstallLayout::resolve(Some(OsStr::new(bad)), None),
                    Err(LinuxInstallError::Exec(_))
                ),
                "{bad:?}"
            );
        }
        for bad in ["/home/a\"b", "/home/$x", "/home/`x`", "/home/50%"] {
            assert!(
                matches!(
                    LinuxInstallLayout::resolve(Some(OsStr::new(bad)), None),
                    Err(LinuxInstallError::ForbiddenExecChar)
                ),
                "{bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_backslash_in_the_data_home() {
        assert!(matches!(
            LinuxInstallLayout::resolve(Some(OsStr::new("/home/a\\b")), None),
            Err(LinuxInstallError::ForbiddenExecChar)
        ));
    }

    #[test]
    fn version_labels_are_validated() {
        for ok in ["1", "0.1.0", "1.2.3-rc.1+build_5", "a"] {
            assert!(validate_version(ok).is_ok(), "{ok}");
        }
        let long = "1".repeat(MAX_VERSION_LEN + 1);
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "-x",
            "a/b",
            "a\\b",
            "..\\x",
            "current",
            "a b",
            "a=b",
            "v\u{e9}",
            "a\0b",
            long.as_str(),
        ] {
            assert!(
                matches!(
                    validate_version(bad),
                    Err(LinuxInstallError::InvalidVersion)
                ),
                "{bad:?}"
            );
            assert!(layout().version_dir(bad).is_err());
        }
        assert!(validate_version(&"1".repeat(MAX_VERSION_LEN)).is_ok());
    }

    #[test]
    fn only_provided_icon_sizes_resolve() {
        let l = layout();
        for size in ICON_SIZES {
            assert!(l.icon_path(size).is_ok());
        }
        assert!(matches!(
            l.icon_path(64),
            Err(LinuxInstallError::UnsupportedIconSize(64))
        ));
    }

    #[cfg(unix)]
    mod fs {
        use super::*;
        use std::fs;

        struct Scratch(PathBuf);
        impl Scratch {
            fn new(tag: &str) -> Self {
                let dir =
                    std::env::temp_dir().join(format!("oot-install-{tag}-{}", std::process::id()));
                let _ = fs::remove_dir_all(&dir);
                fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }
        }
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn layout_in(scratch: &Scratch) -> LinuxInstallLayout {
            let layout = LinuxInstallLayout::resolve(Some(scratch.0.as_os_str()), None).unwrap();
            fs::create_dir_all(layout.versions_dir()).unwrap();
            layout
        }

        fn install(layout: &LinuxInstallLayout, version: &str) {
            let bin = layout.version_dir(version).unwrap().join("bin");
            fs::create_dir_all(&bin).unwrap();
            write_launcher(&bin, version, 0o755);
        }

        fn write_launcher(bin: &Path, body: &str, mode: u32) {
            use std::os::unix::fs::PermissionsExt;
            let file = bin.join(LAUNCHER_NAME);
            fs::write(&file, body).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        }

        #[test]
        fn activation_switches_current_and_the_exec_path_still_resolves() {
            let scratch = Scratch::new("switch");
            let layout = layout_in(&scratch);
            assert_eq!(current_version(&layout).unwrap(), None);
            install(&layout, "1.0.0");
            install(&layout, "1.1.0");

            activate_version(&layout, "1.0.0").unwrap();
            assert_eq!(current_version(&layout).unwrap().as_deref(), Some("1.0.0"));
            assert_eq!(fs::read_to_string(layout.exec_path()).unwrap(), "1.0.0");

            let exec_before = layout.exec_path().to_owned();
            activate_version(&layout, "1.1.0").unwrap();
            assert_eq!(fs::read_to_string(layout.exec_path()).unwrap(), "1.1.0");
            // Rollback.
            activate_version(&layout, "1.0.0").unwrap();
            assert_eq!(fs::read_to_string(layout.exec_path()).unwrap(), "1.0.0");
            assert_eq!(layout.exec_path(), exec_before);
            // The link target is relative.
            assert_eq!(
                fs::read_link(layout.current_link()).unwrap(),
                Path::new("versions/1.0.0")
            );
        }

        #[test]
        fn activation_refuses_missing_versions_and_real_current() {
            let scratch = Scratch::new("refuse");
            let layout = layout_in(&scratch);
            assert!(matches!(
                activate_version(&layout, "9.9.9"),
                Err(LinuxInstallError::MissingVersionDir)
            ));
            assert!(matches!(
                activate_version(&layout, "../x"),
                Err(LinuxInstallError::InvalidVersion)
            ));
            assert!(fs::symlink_metadata(layout.current_link()).is_err());

            install(&layout, "1.0.0");
            fs::create_dir(layout.current_link()).unwrap();
            assert!(matches!(
                activate_version(&layout, "1.0.0"),
                Err(LinuxInstallError::CurrentNotSymlink)
            ));
            assert!(matches!(
                current_version(&layout),
                Err(LinuxInstallError::CurrentNotSymlink)
            ));
            assert!(layout.current_link().is_dir());
        }

        #[test]
        fn a_failed_activation_keeps_the_previous_version() {
            let scratch = Scratch::new("keep");
            let layout = layout_in(&scratch);
            install(&layout, "1.0.0");
            activate_version(&layout, "1.0.0").unwrap();
            assert!(activate_version(&layout, "2.0.0").is_err());
            assert_eq!(current_version(&layout).unwrap().as_deref(), Some("1.0.0"));
        }

        #[test]
        fn activation_refuses_a_version_without_a_usable_launcher() {
            let scratch = Scratch::new("launcher");
            let layout = layout_in(&scratch);
            install(&layout, "1.0.0");
            activate_version(&layout, "1.0.0").unwrap();

            // Empty directory, as left by an interrupted unpack.
            fs::create_dir_all(layout.version_dir("2.0.0").unwrap()).unwrap();
            // bin/ exists but the launcher is missing.
            fs::create_dir_all(layout.version_dir("2.1.0").unwrap().join("bin")).unwrap();
            // Launcher is not executable.
            let plain = layout.version_dir("2.2.0").unwrap().join("bin");
            fs::create_dir_all(&plain).unwrap();
            write_launcher(&plain, "x", 0o644);
            // Launcher is a directory.
            fs::create_dir_all(
                layout
                    .version_dir("2.3.0")
                    .unwrap()
                    .join("bin")
                    .join(LAUNCHER_NAME),
            )
            .unwrap();
            // Launcher is a dangling symlink.
            let dangling = layout.version_dir("2.4.0").unwrap().join("bin");
            fs::create_dir_all(&dangling).unwrap();
            std::os::unix::fs::symlink("gone", dangling.join(LAUNCHER_NAME)).unwrap();

            for bad in ["2.0.0", "2.1.0", "2.2.0", "2.3.0", "2.4.0"] {
                assert!(
                    matches!(
                        activate_version(&layout, bad),
                        Err(LinuxInstallError::MissingLauncher)
                    ),
                    "{bad}"
                );
                assert_eq!(current_version(&layout).unwrap().as_deref(), Some("1.0.0"));
                assert_eq!(fs::read_to_string(layout.exec_path()).unwrap(), "1.0.0");
            }
        }
    }
}
