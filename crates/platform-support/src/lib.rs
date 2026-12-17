//! Platform-specific paths, packaging helpers, and runtime support modules.

pub mod adreno_layer_scratch;
pub mod android_cpu;
pub mod android_pack;
pub mod android_pad;
pub mod android_paths;
pub mod android_runtime;
pub mod android_saf_copy;
pub mod android_thread_name;
pub mod apple_cpu;
pub mod apple_metal;
pub mod apple_provisioning;
pub mod apple_signing;
pub mod desktop_entry;
pub mod desktop_exec;
pub mod linux_install;
#[cfg(target_os = "linux")]
pub mod linux_launch;
pub mod linux_paths;
pub mod linux_udmabuf;
pub mod macos_links;
pub mod macos_paths;
pub mod spirv_shuffle_xor;
pub mod windows_fossilize;
pub mod windows_paths;
