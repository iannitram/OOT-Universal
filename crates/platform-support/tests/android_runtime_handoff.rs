//! Cross-platform integration tests for the Android JNI / `NativeActivity`
//! `dlopen("librelink_game.so")` handoff seam (`oot_platform_support::android_runtime`).
//!
//! Note: These tests validate process-role isolation (`#198`), containment inside the
//! app-local builds root, ELF64 `aarch64` `ET_DYN` gating, and `R11`/`R28` env hygiene;
//! physical Android device `dlopen` execution remains gated on `M15`, `M18`, and `#198`.

use oot_platform_support::adreno_layer_scratch::{
    LayerScratchPolicy, VulkanDeviceObservation, ADRENO_830_DEVICE_ID, QUALCOMM_VENDOR_ID,
};
use oot_platform_support::android_cpu::CpuClock;
use oot_platform_support::android_pad::PadLayoutOverride;
use oot_platform_support::android_runtime::{
    plan_android_vulkan_runtime, prepare_android_native_library_handoff, AndroidElfError,
    AndroidHandoffError, AndroidProcessRole, AndroidVulkanRuntimeInput, ANDROID_GAME_SO_NAME,
    ANDROID_SCRUBBED_ENV_KEYS, DEFAULT_ANDROID_GAME_ENTRYPOINT, DEFAULT_ANDROID_RENDER_THREAD_NAME,
    ELF64_EHDR_SIZE, ELFCLASS64, ELFDATA2LSB, ELF_MAGIC, EM_AARCH64, ET_DYN, EV_CURRENT,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let dir = base.join(format!(
            "oot-android-handoff-{prefix}-{}-{stamp}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn valid_elf64_aarch64_so() -> Vec<u8> {
    let mut buf = vec![0u8; ELF64_EHDR_SIZE + 16];
    buf[0..4].copy_from_slice(&ELF_MAGIC);
    buf[4] = ELFCLASS64;
    buf[5] = ELFDATA2LSB;
    buf[6] = EV_CURRENT;
    buf[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
    buf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
    buf[20..24].copy_from_slice(&u32::from(EV_CURRENT).to_le_bytes());
    buf
}

#[test]
fn handoff_succeeds_for_main_app_with_adreno_plan_and_scrubbed_env() {
    let tmp = TempDir::new("ok");
    let builds_root = tmp.path().join("builds");
    let gen_dir = builds_root.join("generation-0123456789abcdef");
    let saves_dir = tmp.path().join("saves");
    let shader_cache_dir = tmp.path().join("shader-cache");
    fs::create_dir_all(&gen_dir).expect("create gen dir");
    fs::create_dir_all(&saves_dir).expect("create saves dir");
    fs::create_dir_all(&shader_cache_dir).expect("create shader cache dir");
    fs::write(gen_dir.join(ANDROID_GAME_SO_NAME), valid_elf64_aarch64_so()).expect("write .so");

    let clocks = [
        CpuClock {
            cpu_index: 0,
            max_khz: Some(2_000_000),
        },
        CpuClock {
            cpu_index: 1,
            max_khz: Some(3_300_000),
        },
    ];
    let rt_input = AndroidVulkanRuntimeInput {
        device: VulkanDeviceObservation {
            vendor_id: QUALCOMM_VENDOR_ID,
            device_id: ADRENO_830_DEVICE_ID,
            device_name: Some("Adreno (TM) 830"),
            driver_name: Some("Qualcomm Technologies Inc. Adreno Vulkan Driver V@0762.12"),
        },
        layer_scratch_policy: LayerScratchPolicy::AutoHardwareMatch,
        available_cores: 2,
        cpu_clocks: &clocks,
        requested_workers: 4,
        pad_candidates: &[],
        chosen_pad_descriptor: None,
        pad_layout_override: PadLayoutOverride::Auto,
        render_thread_name: DEFAULT_ANDROID_RENDER_THREAD_NAME,
    };
    let rt_plan = plan_android_vulkan_runtime(&rt_input).expect("plan runtime");

    let plan = prepare_android_native_library_handoff(
        AndroidProcessRole::MainApp,
        &builds_root,
        &gen_dir,
        &saves_dir,
        &shader_cache_dir,
        DEFAULT_ANDROID_GAME_ENTRYPOINT,
        Some(&rt_plan),
    )
    .expect("valid MainApp handoff");

    assert_eq!(plan.process_role, AndroidProcessRole::MainApp);
    assert_eq!(plan.library_path, gen_dir.join(ANDROID_GAME_SO_NAME));
    assert_eq!(plan.symbol_entrypoint, DEFAULT_ANDROID_GAME_ENTRYPOINT);
    assert_eq!(plan.saves_dir, saves_dir);
    assert_eq!(plan.shader_cache_dir, shader_cache_dir);

    let env_map: std::collections::BTreeMap<&str, &str> = plan
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(env_map.get("RELINK_NO_UPDATE_CHECK"), Some(&"1"));
    assert_eq!(env_map.get("RELINK_VK_PREBUILT_OFF"), Some(&"1"));
    assert_eq!(env_map.get("OOT_ADRENO_LAYER_SCRATCH"), Some(&"1"));
    assert_eq!(env_map.get("OOT_SPIRV_SHUFFLE_XOR"), Some(&"1"));
    assert!(env_map.contains_key("OOT_ADRENO_SHADER_CACHE_DIR"));
    for scrubbed in ANDROID_SCRUBBED_ENV_KEYS {
        assert!(!env_map.contains_key(scrubbed));
    }
}

#[test]
fn handoff_refuses_compiler_sandbox_and_outside_generation_and_bad_elf() {
    let tmp = TempDir::new("reject");
    let builds_root = tmp.path().join("builds");
    let gen_dir = builds_root.join("generation-aaaaaaaaaaaaaaaa");
    let outside_dir = tmp.path().join("outside-gen");
    let saves_dir = tmp.path().join("saves");
    let shader_cache_dir = tmp.path().join("shader-cache");
    fs::create_dir_all(&gen_dir).expect("create gen dir");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    fs::write(gen_dir.join(ANDROID_GAME_SO_NAME), valid_elf64_aarch64_so()).expect("write .so");
    fs::write(
        outside_dir.join(ANDROID_GAME_SO_NAME),
        valid_elf64_aarch64_so(),
    )
    .expect("write outside .so");

    // #198 boundary: CompilerSandbox must never launch the game.
    let sandbox_err = prepare_android_native_library_handoff(
        AndroidProcessRole::CompilerSandbox,
        &builds_root,
        &gen_dir,
        &saves_dir,
        &shader_cache_dir,
        DEFAULT_ANDROID_GAME_ENTRYPOINT,
        None,
    )
    .unwrap_err();
    assert_eq!(sandbox_err, AndroidHandoffError::CompilerSandboxForbidden);
    assert!(!sandbox_err
        .to_string()
        .contains(&tmp.path().to_string_lossy().into_owned()));

    // Generation outside builds_root is rejected.
    let outside_err = prepare_android_native_library_handoff(
        AndroidProcessRole::MainApp,
        &builds_root,
        &outside_dir,
        &saves_dir,
        &shader_cache_dir,
        DEFAULT_ANDROID_GAME_ENTRYPOINT,
        None,
    )
    .unwrap_err();
    assert_eq!(
        outside_err,
        AndroidHandoffError::GenerationOutsideBuildsRoot
    );

    // Invalid entrypoint symbol rejected.
    assert!(matches!(
        prepare_android_native_library_handoff(
            AndroidProcessRole::MainApp,
            &builds_root,
            &gen_dir,
            &saves_dir,
            &shader_cache_dir,
            "bad symbol!",
            None,
        ),
        Err(AndroidHandoffError::InvalidEntrypointSymbol(_))
    ));

    // x86_64 ELF rejected.
    let mut x86_elf = valid_elf64_aarch64_so();
    x86_elf[18..20].copy_from_slice(&62u16.to_le_bytes());
    fs::write(gen_dir.join(ANDROID_GAME_SO_NAME), x86_elf).expect("write x86_64 .so");
    let elf_err = prepare_android_native_library_handoff(
        AndroidProcessRole::MainApp,
        &builds_root,
        &gen_dir,
        &saves_dir,
        &shader_cache_dir,
        DEFAULT_ANDROID_GAME_ENTRYPOINT,
        None,
    )
    .unwrap_err();
    assert_eq!(
        elf_err,
        AndroidHandoffError::InvalidElf(AndroidElfError::UnsupportedMachine(62))
    );
    assert!(!elf_err
        .to_string()
        .contains(&tmp.path().to_string_lossy().into_owned()));
}

#[cfg(unix)]
#[test]
fn handoff_refuses_symlinked_library_and_symlinked_generation() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlink");
    let builds_root = tmp.path().join("builds");
    let gen_dir = builds_root.join("generation-bbbbbbbbbbbbbbbb");
    let saves_dir = tmp.path().join("saves");
    let shader_cache_dir = tmp.path().join("shader-cache");
    fs::create_dir_all(&gen_dir).expect("create gen dir");

    let real_so = tmp.path().join("real.so");
    fs::write(&real_so, valid_elf64_aarch64_so()).expect("write real.so");
    symlink(&real_so, gen_dir.join(ANDROID_GAME_SO_NAME)).expect("symlink .so");

    let err = prepare_android_native_library_handoff(
        AndroidProcessRole::MainApp,
        &builds_root,
        &gen_dir,
        &saves_dir,
        &shader_cache_dir,
        DEFAULT_ANDROID_GAME_ENTRYPOINT,
        None,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        AndroidHandoffError::SymlinkOrReparseRefused(_)
    ));
}
