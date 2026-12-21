pub mod artwork;
mod fs_util;
pub mod locate;
pub mod register;
pub mod running;
pub mod shortcut;
pub mod vdf_compat;

pub use artwork::{
    artwork_filename, install_artwork, install_artwork_for_kind, install_artwork_set,
    install_authored_artwork_set, remove_artwork, validate_artwork_filename, ArtworkError,
    ArtworkExtension, ArtworkKind, ArtworkSet, AUTHORED_HICOLOR_ICONS, MAX_ARTWORK_BYTES,
};
pub use locate::{
    enumerate_userdata, locate_steam_for_platform, locate_steam_root, parse_loginusers,
    read_loginusers, LocateError, LoginUser, SteamInstall, SteamLocateInput, SteamPlatform,
    SteamUserdata, MAX_LOGINUSERS_BYTES, MAX_USERDATA_ENTRIES,
};
pub use register::{
    compat_shortcut_for, in_linux_game_mode, register, status, unregister,
    verify_user_shortcuts_vdf_compat, RegisterError, RegisterReport, Registration, ShortcutState,
    StatusReport, UnregisterReport, UserRegistration, UserRemoval, UserStatus, APP_NAME,
};
pub use running::{
    close_steam_remediation, close_steam_steps_for_platform, guard_vdf_write,
    host_steam_running_compat, is_steam_running_in_process_list, steam_process_names_for_platform,
    steam_running, CompatSteamProbe, FsSteamProbe, ProcessListSteamProbe, RunningError,
    RunningPolicy, SteamProbe, WriteClearance,
};
#[cfg(any(target_os = "macos", windows))]
pub use running::{probe_native_steam_running, NativeProcessSteamProbe};
pub use shortcut::{
    backup_shortcuts_vdf, compute_shortcut_appid, compute_shortcut_game_id, crc32, remove_shortcut,
    restore_shortcuts_vdf, upsert_shortcut, GameModeLaunchOptions, RemoveOutcome, RestoreOutcome,
    ShortcutEntry, ShortcutError, ShortcutSpec, ShortcutsVdf, UpsertAction, UpsertOutcome,
    VdfField, VdfValue, MAX_BACKUPS, MAX_LAUNCH_OPTIONS_BYTES, MAX_MAP_FIELDS,
    MAX_SHORTCUT_ENTRIES, MAX_STRING_BYTES, MAX_VDF_BYTES, MAX_VDF_DEPTH,
};
