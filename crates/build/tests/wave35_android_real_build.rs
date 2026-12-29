#![forbid(unsafe_code)]
//! Wave 35A integration tests: Android real-build parity, expanded tolerated directories,
//! post-launch runtime-only files, and SA7 16 KiB PT_LOAD ELF64 enforcement.

use oot_build_probe::android_relink_game::{
    is_tolerated_android_runtime_file, validate_android_elf_aarch64_so,
    verify_android_relink_game_generation, ANDROID_GAME_SO_NAME, ANDROID_IMAGE_BIN_NAME,
    ANDROID_OPTIONAL_SIDECAR_FILES, ANDROID_RUNTIME_ONLY_FILES,
};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    #[cfg(windows)]
    let base = std::env::temp_dir();
    #[cfg(not(windows))]
    let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let path = base.join(format!(
        "oot-w35-{label}-{}-{stamp}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn elf64_aarch64_with_pt_load(p_offset: u64, p_vaddr: u64, p_align: u64) -> Vec<u8> {
    let mut b = vec![0u8; 64 + 56];
    b[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    b[4] = 2; // ELFCLASS64
    b[5] = 1; // ELFDATA2LSB
    b[6] = 1; // EV_CURRENT
    b[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    b[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    b[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    b[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    b[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    b[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

    let ph = &mut b[64..120];
    ph[0..4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    ph[8..16].copy_from_slice(&p_offset.to_le_bytes());
    ph[16..24].copy_from_slice(&p_vaddr.to_le_bytes());
    ph[48..56].copy_from_slice(&p_align.to_le_bytes());
    b
}

#[test]
fn sa7_rejects_4kib_and_misaligned_pt_load_and_accepts_16kib() {
    let dir = temp_dir("sa7");

    let bad_4k = dir.join("bad_4k.so");
    fs::write(&bad_4k, elf64_aarch64_with_pt_load(0, 0, 4096)).unwrap();
    let err = validate_android_elf_aarch64_so(&bad_4k).unwrap_err();
    assert!(err.to_string().contains("SA7"));

    let bad_mod = dir.join("bad_mod.so");
    fs::write(&bad_mod, elf64_aarch64_with_pt_load(0x1000, 0x2000, 16_384)).unwrap();
    assert!(validate_android_elf_aarch64_so(&bad_mod).is_err());

    let ok_16k = dir.join("ok_16k.so");
    fs::write(&ok_16k, elf64_aarch64_with_pt_load(0x4000, 0x8000, 16_384)).unwrap();
    validate_android_elf_aarch64_so(&ok_16k).expect("16 KiB aligned PT_LOAD must pass");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn android_generation_tolerates_runtime_files_and_expanded_dirs() {
    let gen = temp_dir("gen");
    let so = elf64_aarch64_with_pt_load(0, 0, 16_384);
    let image = b"synthetic-android-image".to_vec();

    fs::write(gen.join(ANDROID_GAME_SO_NAME), &so).unwrap();
    fs::write(gen.join(ANDROID_IMAGE_BIN_NAME), &image).unwrap();

    let manifest = format!(
        "format_version=1\nartifact_id=oot-build.relink-game-android.v1\nrelink_so_size={}\nrelink_so_sha256={}\nimage_size={}\nimage_sha256={}\n",
        so.len(),
        sha256_hex(&so),
        image.len(),
        sha256_hex(&image),
    );
    fs::write(gen.join("artifact.manifest"), manifest).unwrap();

    for d in [
        "romfs",
        "cache",
        ".relink_exefs",
        "mods",
        "wheel",
        "prompts",
        "teleport_pictures",
        "save_thumbnails",
    ] {
        fs::create_dir_all(gen.join(d)).unwrap();
        fs::write(gen.join(d).join("marker.txt"), b"ok").unwrap();
    }

    for r in ANDROID_RUNTIME_ONLY_FILES {
        fs::write(gen.join(r), b"runtime").unwrap();
        assert!(is_tolerated_android_runtime_file(r));
    }
    fs::write(gen.join("relink_options.ini.tmp"), b"tmp").unwrap();
    assert!(is_tolerated_android_runtime_file("relink_options.ini.tmp"));
    assert!(is_tolerated_android_runtime_file(&format!(
        "{}.tmp",
        ANDROID_OPTIONAL_SIDECAR_FILES[0]
    )));
    assert!(!is_tolerated_android_runtime_file("unexpected.dex"));

    verify_android_relink_game_generation(&gen)
        .expect("android generation with runtime files should verify");
    let _ = fs::remove_dir_all(&gen);
}
