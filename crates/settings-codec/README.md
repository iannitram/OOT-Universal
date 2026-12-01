# oot-settings-codec

A bounded JSON codec and caller-directed file persistence for the dependency-free `oot-contracts` settings contract. `encode` and `decode` both enforce `MAX_SETTINGS_BYTES` (4096 bytes).

`file::read` reads no more than 4097 bytes before decoding. `file::write_atomic` creates a unique short-name sibling staging file with `create_new`, writes and syncs it, closes it, then renames it over the destination. On Unix the staging file is created with mode `0600`. Failed staging or replacement attempts remove the temporary file without deleting the existing destination. Callers must supply a trusted destination directory; this module does not select platform settings directories or enforce a path sandbox. The file is synced before replacement, but the parent directory is not synced, so portable standard-library APIs do not guarantee the rename survives sudden power loss.

Schema version 1 has this exact shape; every value is required and unknown fields are rejected:

```json
{"schema_version":1,"resolution":{"kind":"explicit","width":1280,"height":720},"frame_cap":60,"upscaler":"off","extras_enabled":false}
```

`resolution.kind` is `native` (with no other resolution fields) or `explicit` (with positive `width` and `height`). `frame_cap` is the number `30` or `60`; `upscaler` is `off` or `platform_default`. Defaults are explicitly encoded as native resolution, 60 FPS, off and false. Unsupported schema versions and malformed or invalid values are rejected.

On Windows, `windows_path::resolve_current_user` reads `LOCALAPPDATA` and
returns `LOCALAPPDATA/OOT-Universal/settings.json`. The input-based
`windows_path::resolve_local_app_data` applies the same validation without
reading or changing ambient environment state. Both reject missing, empty,
drive-relative, rooted-without-drive, and device-namespace paths, and preserve
native Unicode and spaces. Resolution does not create directories or write
files; callers explicitly pass the returned path to `file::write_atomic` or
`file::read`. Launcher migration and settings-file migration are not included.

On Windows, `windows_store::load_current_user` and
`windows_store::load_from_local_app_data` return defaults only when the settings
file is genuinely absent; malformed data and other I/O failures are returned
without modifying the file. The matching `save_*` entrypoints create the
application directory on explicit save and use the atomic file writer.

On Linux, `xdg_path::resolve_current_user` resolves the XDG config root from
`XDG_CONFIG_HOME`, falling back to `$HOME/.config` when the XDG value is absent,
empty, or relative. `xdg_path::resolve_config_home` accepts explicit `OsStr`
inputs for deterministic callers and tests. Both produce
`<config-root>/oot-universal/settings.json` without filesystem side effects.
`xdg_store::load_current_user` and `save_current_user` use process environment;
`load_from_config_home` and `save_to_config_home` accept explicit environment
values. Loads return defaults only when settings are absent, while malformed
settings and other I/O errors are preserved. Saves create a missing application
directory with mode `0700` subject to the umask, preserve existing permissions,
and use the shared bounded atomic file writer.
