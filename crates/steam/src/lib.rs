pub mod artwork;
mod fs_util;
pub mod shortcut;

pub use artwork::{
    artwork_filename, install_artwork, install_artwork_for_kind, validate_artwork_filename,
    ArtworkError, ArtworkExtension, ArtworkKind, MAX_ARTWORK_BYTES,
};
pub use shortcut::{
    compute_shortcut_appid, compute_shortcut_game_id, crc32, upsert_shortcut,
    GameModeLaunchOptions, ShortcutEntry, ShortcutError, ShortcutSpec, ShortcutsVdf, UpsertAction,
    UpsertOutcome, VdfField, VdfValue, MAX_LAUNCH_OPTIONS_BYTES, MAX_MAP_FIELDS,
    MAX_SHORTCUT_ENTRIES, MAX_STRING_BYTES, MAX_VDF_BYTES, MAX_VDF_DEPTH,
};
