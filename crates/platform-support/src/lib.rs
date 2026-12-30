//! Platform-specific paths, packaging helpers, and runtime support modules.

pub mod adreno_layer_scratch;
pub mod android_adpf;
pub mod android_cpu;
pub mod android_driver_file;
pub mod android_driver_trial;
pub mod android_fold;
pub mod android_game_mode;
pub mod android_gpu;
pub mod android_keyboard;
pub mod android_mali;
pub mod android_pack;
pub mod android_pad;
pub mod android_paths;
pub mod android_perf_hint;
pub mod android_placement;
pub mod android_proof;
pub mod android_runtime;
pub mod android_saf_copy;
pub mod android_saf_tree;
pub mod android_screen;
pub mod android_thermal;
pub mod android_thread_name;
pub mod app_dirs;
pub use app_dirs::redact_host_paths;
pub mod apple_cpu;
pub mod apple_metal;
pub mod aspect;
pub mod atomic_io;
pub mod audio_knee;
pub mod bug_report_zip;
pub mod build_version;
pub mod buildtools_pins;
pub mod cli_scanner;
pub mod compile_budget;
pub mod cpu_level;
pub mod deck_haptics;
pub mod desktop_entry;
pub mod desktop_exec;
pub mod device_profile;
pub mod device_targets;
pub mod dir_link;
pub mod display_runtime;
pub mod envflag;
pub mod ffi_header;
pub mod frame_pacing;
pub mod fsutil;
pub mod game_root;
pub mod gpu_caps;
pub mod input_script;
pub mod linux_apu_memory;
pub mod linux_bench;
pub mod linux_install;
#[cfg(target_os = "linux")]
pub mod linux_launch;
pub mod linux_paths;
pub mod linux_pressure;
pub mod linux_udmabuf;
pub mod macos_app_bundle;
pub mod macos_build_platform;
pub mod macos_links;
pub mod macos_mach;
pub mod macos_paths;
pub mod metal_framegen_cadence;
pub mod metal_pin;
pub mod metal_rt_lossy;
pub mod metal_shared_page_guard;
pub mod metal_texview_cache;
pub mod no_game_data;
pub mod output_guard;
pub mod pad_choice;
pub mod pad_layout;
pub mod player_assemble;
pub mod radv_wait_gpu;
pub mod release_tag;
pub mod run_logs;
pub mod sbs_video;
pub mod screen_fit;
pub mod settings_store;
pub mod spdx_licences;
pub mod spirv_shuffle_xor;
pub mod stage_stamp;
pub mod staged_backup;
pub mod stereo_sbs;
pub mod toolchain_check;
pub mod vblank_pacing;
pub mod vk_image_budget;
pub mod vk_readback_early;
pub mod vk_rt_fetch;
pub mod windows_fossilize;
pub mod windows_paths;
pub mod windows_timing;

// Wave 36-38 foundations (thin-installer pull, compiler bounds, Switch formats).
pub mod android_compiler_bounds;
pub mod relay_pull;
pub mod switch_dump;
pub mod switch_nso;
pub mod switch_sarc;
/// Thin-installer `save-relay` `GameFilesManifest` bridge (`M18`).
pub mod thin_install;

pub use sbs_video::{
    plan_sbs_video_conversion, plan_sbs_video_conversion_with_guard, probe_video_variants_on_disk,
    select_video_asset_for_display, validate_canonical_video_rel_path, variant_relative_path,
    AvailableVideoVariants, SbsVideoConversionParams, SbsVideoError, SbsVideoJob, SbsVideoVariant,
    VideoSwapDecision, VideoSwapFallbackReason, VideoVariantStatus,
};
pub use stereo_sbs::{
    compute_sbs_eye_viewports, detect_sbs_display_capability, detect_xreal_display,
    resolve_stereo_mode, DisplayDescriptor, ResolvedStereoMode, SbsDisplayCapability,
    StereoEyeLayout, StereoEyeRect, StereoLayoutError, StereoModeResolution, StereoPolicyNote,
    StereoSbsMode, StereoTargetPlatform, XrealDisplayMatch, XrealModel, XREAL_USB_VENDOR_ID,
};
