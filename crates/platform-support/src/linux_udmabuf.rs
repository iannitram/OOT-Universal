// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux `/dev/udmabuf` preflight classifier and remediation diagnostics.
//!
//! Adapted from GPL-3.0-or-later `Sacrappy/HeyListen` (`engine/host/hos_main.c` at commit
//! `06860a060e4d738fbd4d42b36d11e164472768cd`, snapshot `ebb33f6f309652627bb715c10f0cbff6cab2f530`)
//! together with pinned `pixl27/ProjectReLink` (`host/hos_main.c` at commit
//! `16cba0845075868d211c63674156fa37401d852e`, requiring `/sys/module/udmabuf/parameters/size_limit_mb > 0`)
//! and `MagicBeanDev/Longshot` (`host/hos_main.c` `udmabuf_usable` at commit
//! `2e9affb42c731a9af1195d33cd8ab6c92377382b`, PR `#4308`, author `klimovich008`, 64 MiB container sysfs fallback).
//! See `crates/platform-support/licenses/heylisten-NOTICE.md` and `PEERS.md`.

use std::fmt;
use std::fs;
#[cfg(unix)]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::{self, Read};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

/// Canonical Linux character device node required by the recompiled guest memory host.
pub const DEFAULT_DEV_UDMABUF_PATH: &str = "/dev/udmabuf";

/// Canonical Linux kernel module parameter file governing maximum `udmabuf` allocation size in MiB.
pub const DEFAULT_UDMABUF_SIZE_LIMIT_PATH: &str = "/sys/module/udmabuf/parameters/size_limit_mb";

/// Default assumed `udmabuf` limit (64 MiB) when `/dev/udmabuf` is accessible inside a container
/// (such as Flatpak or SteamOS Pressure Vessel) that hides `/sys/module/udmabuf/parameters/size_limit_mb`.
pub const DEFAULT_CONTAINER_UDMABUF_SIZE_LIMIT_MB: u64 = 64;

/// Filesystem paths inspected by [`probe_udmabuf_at`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UdmabufProbePaths {
    /// Character device path (defaults to [`DEFAULT_DEV_UDMABUF_PATH`]).
    pub dev_udmabuf: PathBuf,
    /// Sysfs `size_limit_mb` parameter path (defaults to [`DEFAULT_UDMABUF_SIZE_LIMIT_PATH`]).
    pub size_limit_mb: PathBuf,
}

impl UdmabufProbePaths {
    /// Constructs probe paths targeting `dev_udmabuf` and `size_limit_mb`.
    pub fn new(dev_udmabuf: impl Into<PathBuf>, size_limit_mb: impl Into<PathBuf>) -> Self {
        Self {
            dev_udmabuf: dev_udmabuf.into(),
            size_limit_mb: size_limit_mb.into(),
        }
    }
}

impl Default for UdmabufProbePaths {
    /// Returns the default host `/dev/udmabuf` and `/sys/module/udmabuf/parameters/size_limit_mb` paths.
    fn default() -> Self {
        Self {
            dev_udmabuf: PathBuf::from(DEFAULT_DEV_UDMABUF_PATH),
            size_limit_mb: PathBuf::from(DEFAULT_UDMABUF_SIZE_LIMIT_PATH),
        }
    }
}

/// Observed `lstat` (`symlink_metadata`) file type at the `/dev/udmabuf` path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UdmabufFileKind {
    /// Unlinked character device node (`S_IFCHR`).
    CharDevice,
    /// Symlink, FIFO, socket, directory, block device, or regular file (rejected before `open`).
    Other,
}

/// Outcome of attempting to open `/dev/udmabuf` read-write after `symlink_metadata` validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UdmabufOpenOutcome {
    /// Open was skipped because `symlink_metadata` already failed or rejected the file type.
    NotAttempted,
    /// Character device opened cleanly with `O_RDWR | O_CLOEXEC`.
    Opened,
    /// Device node vanished (`ENOENT` / `ENODEV` / `ENXIO`).
    NotFound,
    /// Calling user lacks read/write access to `/dev/udmabuf` (`EACCES` / `EPERM`).
    PermissionDenied,
    /// Any other OS error code returned by `open(2)`.
    OtherError(Option<i32>),
}

/// Pure, side-effect-free snapshot of `/dev/udmabuf` device and `size_limit_mb` observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UdmabufObservation {
    /// `None` when `symlink_metadata` reported `NotFound`; `Some(kind)` when an entry exists.
    pub file_kind: Option<UdmabufFileKind>,
    /// Result of opening the character device with `O_RDWR | O_CLOEXEC`.
    pub open: UdmabufOpenOutcome,
    /// Parsed `size_limit_mb` sysfs value, if readable and valid unsigned decimal.
    pub size_limit_mb: Option<u64>,
}

/// Classified host readiness state for Linux `/dev/udmabuf` fast memory views.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UdmabufStatus {
    /// `/dev/udmabuf` is an accessible character device with `size_limit_mb > 0`.
    Ready {
        /// Maximum `udmabuf` buffer size permitted by the kernel module in MiB.
        size_limit_mb: u64,
    },
    /// `/dev/udmabuf` is absent or its kernel driver is not loaded (`ENOENT`/`ENODEV`/`ENXIO`).
    DeviceMissing,
    /// `/dev/udmabuf` exists as a character device, but the user lacks read/write permission.
    PermissionDenied,
    /// `/dev/udmabuf` is a symlink, regular file, FIFO, directory, or non-character node.
    UnexpectedFileType,
    /// `/dev/udmabuf` opened cleanly, but `size_limit_mb` is `0`.
    SizeLimitZero,
    /// `/dev/udmabuf` opened cleanly, but `size_limit_mb` could not be read or parsed.
    SizeLimitUnavailable,
    /// Opening `/dev/udmabuf` failed with an unexpected OS errno.
    OpenFailed {
        /// Raw OS `errno` value if reported by the kernel.
        raw_os_error: Option<i32>,
    },
}

impl UdmabufStatus {
    /// Returns `true` only when `/dev/udmabuf` is ready for ProjectReLink runtime execution.
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// Returns a concise, path-free Linux/SteamOS remediation hint when status is not [`UdmabufStatus::Ready`].
    pub const fn remediation_hint(&self) -> Option<&'static str> {
        match self {
            Self::Ready { .. } => None,
            Self::DeviceMissing => Some(
                "Linux /dev/udmabuf is missing; load the kernel module (`sudo modprobe udmabuf`) or expose `/dev/udmabuf` into your container before launching.",
            ),
            Self::PermissionDenied => Some(
                "Linux /dev/udmabuf permission denied; grant udev uaccess/kvm device permissions (for example `sudo usermod -aG kvm $USER` or a udev TAG+=\"uaccess\" rule for udmabuf) and re-login.",
            ),
            Self::UnexpectedFileType => Some(
                "Linux /dev/udmabuf is not a real character device node; remove any irregular entry or symlink and reload the `udmabuf` kernel module.",
            ),
            Self::SizeLimitZero => Some(
                "Linux udmabuf `size_limit_mb` is 0; raise `/sys/module/udmabuf/parameters/size_limit_mb` (for example to 128 or higher) before launching.",
            ),
            Self::SizeLimitUnavailable => Some(
                "Linux udmabuf `size_limit_mb` parameter could not be verified; ensure the `udmabuf` kernel module is loaded with a non-zero `size_limit_mb`.",
            ),
            Self::OpenFailed { .. } => Some(
                "Linux /dev/udmabuf could not be opened read-write; verify `udmabuf` kernel module support and device permissions.",
            ),
        }
    }
}

impl fmt::Display for UdmabufStatus {
    /// Formats a path-safe summary of the classified `/dev/udmabuf` readiness state.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready { size_limit_mb } => {
                write!(f, "udmabuf ready (size_limit_mb={size_limit_mb})")
            }
            Self::DeviceMissing => f.write_str("udmabuf device missing"),
            Self::PermissionDenied => f.write_str("udmabuf permission denied"),
            Self::UnexpectedFileType => f.write_str("udmabuf path is not a character device"),
            Self::SizeLimitZero => f.write_str("udmabuf size_limit_mb is zero"),
            Self::SizeLimitUnavailable => f.write_str("udmabuf size_limit_mb unavailable"),
            Self::OpenFailed { raw_os_error } => {
                write!(f, "udmabuf open failed (errno={raw_os_error:?})")
            }
        }
    }
}

/// Pure classifier mapping a [`UdmabufObservation`] into [`UdmabufStatus`].
pub const fn classify_udmabuf(obs: &UdmabufObservation) -> UdmabufStatus {
    match obs.file_kind {
        None => UdmabufStatus::DeviceMissing,
        Some(UdmabufFileKind::Other) => UdmabufStatus::UnexpectedFileType,
        Some(UdmabufFileKind::CharDevice) => match obs.open {
            UdmabufOpenOutcome::Opened => match obs.size_limit_mb {
                Some(0) => UdmabufStatus::SizeLimitZero,
                Some(limit) => UdmabufStatus::Ready {
                    size_limit_mb: limit,
                },
                None => UdmabufStatus::SizeLimitUnavailable,
            },
            UdmabufOpenOutcome::NotFound => UdmabufStatus::DeviceMissing,
            UdmabufOpenOutcome::PermissionDenied => UdmabufStatus::PermissionDenied,
            UdmabufOpenOutcome::NotAttempted => UdmabufStatus::OpenFailed { raw_os_error: None },
            UdmabufOpenOutcome::OtherError(code) => {
                UdmabufStatus::OpenFailed { raw_os_error: code }
            }
        },
    }
}

/// Probes [`UdmabufProbePaths::default`] (`/dev/udmabuf` and `/sys/module/udmabuf/parameters/size_limit_mb`).
pub fn probe_udmabuf() -> UdmabufStatus {
    probe_udmabuf_at(&UdmabufProbePaths::default())
}

/// Probes `paths` safely by checking `symlink_metadata` (`is_char_device()`) before opening `O_RDWR | O_CLOEXEC`.
pub fn probe_udmabuf_at(paths: &UdmabufProbePaths) -> UdmabufStatus {
    let obs = observe_udmabuf_at(paths);
    classify_udmabuf(&obs)
}

/// Collects a [`UdmabufObservation`] from `paths` without blocking on FIFOs or following symlinks.
#[cfg(unix)]
fn observe_udmabuf_at(paths: &UdmabufProbePaths) -> UdmabufObservation {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};

    let sym_meta = match fs::symlink_metadata(&paths.dev_udmabuf) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return UdmabufObservation {
                file_kind: None,
                open: UdmabufOpenOutcome::NotAttempted,
                size_limit_mb: None,
            };
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            return UdmabufObservation {
                file_kind: Some(UdmabufFileKind::CharDevice),
                open: UdmabufOpenOutcome::PermissionDenied,
                size_limit_mb: None,
            };
        }
        Err(err) => {
            return UdmabufObservation {
                file_kind: Some(UdmabufFileKind::CharDevice),
                open: UdmabufOpenOutcome::OtherError(err.raw_os_error()),
                size_limit_mb: None,
            };
        }
    };

    let ft = sym_meta.file_type();
    if ft.is_symlink() || !ft.is_char_device() {
        return UdmabufObservation {
            file_kind: Some(UdmabufFileKind::Other),
            open: UdmabufOpenOutcome::NotAttempted,
            size_limit_mb: None,
        };
    }

    // `std::fs::OpenOptions` sets `O_CLOEXEC` on Unix; add `O_NOFOLLOW | O_NONBLOCK` so a racing
    // swap between `lstat` and `open` cannot follow a symlink or block on a FIFO.
    let flags = unix_o_nofollow() | unix_o_nonblock();
    let open_res = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(flags)
        .open(&paths.dev_udmabuf);

    match open_res {
        Ok(file) => {
            // Re-verify `fstat` on the opened descriptor is still the exact character device.
            let Ok(open_meta) = file.metadata() else {
                return UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::CharDevice),
                    open: UdmabufOpenOutcome::OtherError(None),
                    size_limit_mb: None,
                };
            };
            if !open_meta.file_type().is_char_device()
                || (open_meta.dev(), open_meta.ino()) != (sym_meta.dev(), sym_meta.ino())
            {
                return UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::Other),
                    open: UdmabufOpenOutcome::NotAttempted,
                    size_limit_mb: None,
                };
            }
            let size_limit_mb = read_size_limit_mb(&paths.size_limit_mb);
            drop(file);
            UdmabufObservation {
                file_kind: Some(UdmabufFileKind::CharDevice),
                open: UdmabufOpenOutcome::Opened,
                size_limit_mb,
            }
        }
        Err(err) => {
            // ELOOP (40 on Linux, 62 on Darwin) means a symlink was swapped in at `open` time.
            if err.raw_os_error() == Some(unix_eloop()) {
                return UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::Other),
                    open: UdmabufOpenOutcome::NotAttempted,
                    size_limit_mb: None,
                };
            }
            let open = match err.kind() {
                io::ErrorKind::NotFound => UdmabufOpenOutcome::NotFound,
                io::ErrorKind::PermissionDenied => UdmabufOpenOutcome::PermissionDenied,
                _ => match err.raw_os_error() {
                    // ENXIO (6) or ENODEV (19) when character device has no backing kernel module.
                    Some(6 | 19) => UdmabufOpenOutcome::NotFound,
                    code => UdmabufOpenOutcome::OtherError(code),
                },
            };
            UdmabufObservation {
                file_kind: Some(UdmabufFileKind::CharDevice),
                open,
                size_limit_mb: None,
            }
        }
    }
}

/// Non-Unix metadata preflight classifying missing vs non-character-device paths without opening them.
#[cfg(not(unix))]
fn observe_udmabuf_at(paths: &UdmabufProbePaths) -> UdmabufObservation {
    let Ok(sym_meta) = fs::symlink_metadata(&paths.dev_udmabuf) else {
        return UdmabufObservation {
            file_kind: None,
            open: UdmabufOpenOutcome::NotAttempted,
            size_limit_mb: None,
        };
    };
    let _ = sym_meta;
    UdmabufObservation {
        file_kind: Some(UdmabufFileKind::Other),
        open: UdmabufOpenOutcome::NotAttempted,
        size_limit_mb: None,
    }
}

/// Reads and parses a bounded unsigned integer from `size_limit_path` without following a leaf symlink.
///
/// When `/sys/module/udmabuf/parameters/size_limit_mb` is missing or unreadable due to container
/// sysfs masking (`NotFound` / `PermissionDenied`, e.g., Flatpak or SteamOS Pressure Vessel) while
/// `/dev/udmabuf` itself opened cleanly, returns `Some(DEFAULT_CONTAINER_UDMABUF_SIZE_LIMIT_MB)`.
#[cfg(unix)]
fn read_size_limit_mb(size_limit_path: &Path) -> Option<u64> {
    use std::os::unix::fs::OpenOptionsExt;
    let meta = match fs::symlink_metadata(size_limit_path) {
        Ok(meta) => meta,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Some(DEFAULT_CONTAINER_UDMABUF_SIZE_LIMIT_MB);
        }
        Err(_) => return None,
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(unix_o_nofollow() | unix_o_nonblock())
        .open(size_limit_path)
    {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Some(DEFAULT_CONTAINER_UDMABUF_SIZE_LIMIT_MB);
        }
        Err(_) => return None,
    };
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut buf = String::new();
    file.take(64).read_to_string(&mut buf).ok()?;
    buf.trim().parse::<u64>().ok()
}

/// Selects the target-matched `ELOOP` errno for Unix `open(2)` with `O_NOFOLLOW`.
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
const fn select_unix_eloop(is_apple: bool) -> i32 {
    if is_apple {
        62
    } else {
        40
    }
}

/// Selects the target-matched `O_NOFOLLOW` flag for Unix `open(2)`, checking Apple Darwin
/// targets before Linux ARM/AArch64 so `aarch64-apple-darwin` never receives `0o100_000`
/// (Darwin `O_EVTONLY`).
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
const fn select_unix_o_nofollow(is_apple: bool, is_arm_family: bool) -> i32 {
    if is_apple {
        0x0100
    } else if is_arm_family {
        0o100_000
    } else {
        0o400_000
    }
}

/// Selects the target-matched `O_NONBLOCK` flag for Unix `open(2)`.
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
const fn select_unix_o_nonblock(is_apple: bool) -> i32 {
    if is_apple {
        0x0004
    } else {
        0o4000
    }
}

/// Target-matched `ELOOP` errno for Unix `open(2)` with `O_NOFOLLOW`.
#[cfg(unix)]
const fn unix_eloop() -> i32 {
    select_unix_eloop(cfg!(target_vendor = "apple"))
}

/// Target-matched `O_NOFOLLOW` flag for Unix `open(2)`.
#[cfg(unix)]
const fn unix_o_nofollow() -> i32 {
    select_unix_o_nofollow(
        cfg!(target_vendor = "apple"),
        cfg!(any(target_arch = "arm", target_arch = "aarch64")),
    )
}

/// Target-matched `O_NONBLOCK` flag for Unix `open(2)`.
#[cfg(unix)]
const fn unix_o_nonblock() -> i32 {
    select_unix_o_nonblock(cfg!(target_vendor = "apple"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn pure_classifier_covers_all_statuses_and_remediation_hints() {
        let ready = classify_udmabuf(&UdmabufObservation {
            file_kind: Some(UdmabufFileKind::CharDevice),
            open: UdmabufOpenOutcome::Opened,
            size_limit_mb: Some(128),
        });
        assert_eq!(ready, UdmabufStatus::Ready { size_limit_mb: 128 });
        assert!(ready.is_ready());
        assert_eq!(ready.remediation_hint(), None);

        let cases = [
            (
                UdmabufObservation {
                    file_kind: None,
                    open: UdmabufOpenOutcome::NotAttempted,
                    size_limit_mb: None,
                },
                UdmabufStatus::DeviceMissing,
                "modprobe udmabuf",
            ),
            (
                UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::CharDevice),
                    open: UdmabufOpenOutcome::PermissionDenied,
                    size_limit_mb: None,
                },
                UdmabufStatus::PermissionDenied,
                "usermod -aG kvm",
            ),
            (
                UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::Other),
                    open: UdmabufOpenOutcome::NotAttempted,
                    size_limit_mb: Some(128),
                },
                UdmabufStatus::UnexpectedFileType,
                "character device",
            ),
            (
                UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::CharDevice),
                    open: UdmabufOpenOutcome::Opened,
                    size_limit_mb: Some(0),
                },
                UdmabufStatus::SizeLimitZero,
                "size_limit_mb",
            ),
            (
                UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::CharDevice),
                    open: UdmabufOpenOutcome::Opened,
                    size_limit_mb: None,
                },
                UdmabufStatus::SizeLimitUnavailable,
                "size_limit_mb",
            ),
            (
                UdmabufObservation {
                    file_kind: Some(UdmabufFileKind::CharDevice),
                    open: UdmabufOpenOutcome::OtherError(Some(16)),
                    size_limit_mb: None,
                },
                UdmabufStatus::OpenFailed {
                    raw_os_error: Some(16),
                },
                "read-write",
            ),
        ];

        for (obs, expected, needle) in cases {
            let status = classify_udmabuf(&obs);
            assert_eq!(status, expected);
            assert!(!status.is_ready());
            let hint = status.remediation_hint().expect("non-ready has hint");
            assert!(
                hint.contains(needle),
                "expected `{needle}` in hint `{hint}`"
            );
        }
    }

    #[test]
    fn probe_rejects_missing_regular_file_and_directory_before_open() {
        let scratch = std::env::temp_dir().join(format!(
            "oot-udmabuf-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&scratch).unwrap();
        let limit_file = scratch.join("size_limit_mb");
        fs::write(&limit_file, "128\n").unwrap();

        // Missing path -> DeviceMissing.
        let missing_paths = UdmabufProbePaths::new(scratch.join("absent"), &limit_file);
        assert_eq!(
            probe_udmabuf_at(&missing_paths),
            UdmabufStatus::DeviceMissing
        );

        // Regular file -> UnexpectedFileType.
        let reg = scratch.join("fake-reg");
        fs::write(&reg, b"not a char dev").unwrap();
        assert_eq!(
            probe_udmabuf_at(&UdmabufProbePaths::new(&reg, &limit_file)),
            UdmabufStatus::UnexpectedFileType
        );

        // Directory -> UnexpectedFileType.
        let sub = scratch.join("fake-dir");
        fs::create_dir(&sub).unwrap();
        assert_eq!(
            probe_udmabuf_at(&UdmabufProbePaths::new(&sub, &limit_file)),
            UdmabufStatus::UnexpectedFileType
        );

        let _ = fs::remove_dir_all(&scratch);
    }

    #[cfg(unix)]
    #[test]
    fn probe_exercises_char_device_open_and_rejects_symlinks_and_sockets() {
        use std::os::unix::net::UnixListener;

        // Keep socket directory path short so `UnixListener::bind` stays well below
        // macOS's 104-byte `sun_path` limit (where `TMPDIR` is `/var/folders/...`).
        let base = if cfg!(target_os = "macos") {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let scratch = base.join(format!(
            "oot-u-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000_000
        ));
        fs::create_dir_all(&scratch).unwrap();
        let limit_ok = scratch.join("limit_ok");
        fs::write(&limit_ok, "64\n").unwrap();
        let limit_zero = scratch.join("limit_zero");
        fs::write(&limit_zero, "0\n").unwrap();

        // Symlink to `/dev/null` MUST be rejected by `symlink_metadata` before `open`.
        let sym = scratch.join("sym-null");
        std::os::unix::fs::symlink("/dev/null", &sym).unwrap();
        assert_eq!(
            probe_udmabuf_at(&UdmabufProbePaths::new(&sym, &limit_ok)),
            UdmabufStatus::UnexpectedFileType
        );

        // Unix domain socket MUST be rejected by `symlink_metadata` before `open`.
        let sock = scratch.join("sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        assert_eq!(
            probe_udmabuf_at(&UdmabufProbePaths::new(&sock, &limit_ok)),
            UdmabufStatus::UnexpectedFileType
        );

        // Real character device (`/dev/null`) exercises `CharDevice` + `O_RDWR | O_CLOEXEC` + `size_limit_mb`.
        if Path::new("/dev/null").exists() {
            assert_eq!(
                probe_udmabuf_at(&UdmabufProbePaths::new("/dev/null", &limit_ok)),
                UdmabufStatus::Ready { size_limit_mb: 64 }
            );
            assert_eq!(
                probe_udmabuf_at(&UdmabufProbePaths::new("/dev/null", &limit_zero)),
                UdmabufStatus::SizeLimitZero
            );
            assert_eq!(
                probe_udmabuf_at(&UdmabufProbePaths::new(
                    "/dev/null",
                    scratch.join("missing_limit")
                )),
                UdmabufStatus::Ready {
                    size_limit_mb: DEFAULT_CONTAINER_UDMABUF_SIZE_LIMIT_MB
                }
            );
            let limit_bad = scratch.join("limit_bad");
            fs::write(&limit_bad, "not-a-number\n").unwrap();
            assert_eq!(
                probe_udmabuf_at(&UdmabufProbePaths::new("/dev/null", &limit_bad)),
                UdmabufStatus::SizeLimitUnavailable
            );
        }

        let _ = fs::remove_dir_all(&scratch);
    }

    #[test]
    fn apple_silicon_selects_darwin_open_flags_before_linux_arm_bits() {
        assert_eq!(select_unix_o_nofollow(true, true), 0x0100);
        assert_eq!(select_unix_o_nofollow(true, false), 0x0100);
        assert_eq!(select_unix_o_nofollow(false, true), 0o100_000);
        assert_eq!(select_unix_o_nofollow(false, false), 0o400_000);
        assert_eq!(select_unix_o_nonblock(true), 0x0004);
        assert_eq!(select_unix_o_nonblock(false), 0o4000);
        assert_eq!(select_unix_eloop(true), 62);
        assert_eq!(select_unix_eloop(false), 40);
    }
}
