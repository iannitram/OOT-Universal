pub mod artwork;
mod fs_util;
pub mod locate;
pub mod register;
pub mod running;
pub mod shortcut;

pub use artwork::{
    artwork_filename, install_artwork, install_artwork_for_kind, install_artwork_set,
    install_authored_artwork_set, remove_artwork, validate_artwork_filename, ArtworkError,
    ArtworkExtension, ArtworkKind, ArtworkSet, AUTHORED_HICOLOR_ICONS, MAX_ARTWORK_BYTES,
};
pub use locate::{
    enumerate_userdata, locate_steam_root, parse_loginusers, read_loginusers, LocateError,
    LoginUser, SteamInstall, SteamLocateInput, SteamUserdata, MAX_LOGINUSERS_BYTES,
    MAX_USERDATA_ENTRIES,
};
pub use register::{
    register, status, unregister, RegisterError, RegisterReport, Registration, ShortcutState,
    StatusReport, UnregisterReport, UserRegistration, UserRemoval, UserStatus, APP_NAME,
};
pub use running::{
    guard_vdf_write, steam_running, FsSteamProbe, RunningError, RunningPolicy, SteamProbe,
    WriteClearance,
};
pub use shortcut::{
    backup_shortcuts_vdf, compute_shortcut_appid, compute_shortcut_game_id, crc32, remove_shortcut,
    restore_shortcuts_vdf, upsert_shortcut, GameModeLaunchOptions, RemoveOutcome, RestoreOutcome,
    ShortcutEntry, ShortcutError, ShortcutSpec, ShortcutsVdf, UpsertAction, UpsertOutcome,
    VdfField, VdfValue, MAX_BACKUPS, MAX_LAUNCH_OPTIONS_BYTES, MAX_MAP_FIELDS,
    MAX_SHORTCUT_ENTRIES, MAX_STRING_BYTES, MAX_VDF_BYTES, MAX_VDF_DEPTH,
};
