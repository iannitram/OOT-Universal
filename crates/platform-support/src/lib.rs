pub mod android_cpu;
pub mod android_pack;
pub mod android_paths;
pub mod apple_cpu;
pub mod desktop_entry;
pub mod desktop_exec;
pub mod linux_install;
#[cfg(target_os = "linux")]
pub mod linux_launch;
pub mod linux_paths;
/// Linux `/dev/udmabuf` device preflight probing, classification, and remediation hints.
pub mod linux_udmabuf;
pub mod macos_links;
