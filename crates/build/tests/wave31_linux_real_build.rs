#![forbid(unsafe_code)]
//! Wave 31 integration tests: Linux/SteamOS multi-patch default manifest materialization,
//! optional sidecar allowlist, and post-launch runtime file tolerance.

use oot_build_probe::relink_source::{
    default_linux_relink_patch_manifest, write_default_linux_relink_patches,
    DEFAULT_LINUX_RELINK_PATCH_FILES,
};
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
        "oot-w31-{label}-{}-{stamp}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

#[test]
fn default_linux_patch_manifest_materializes_and_verifies() {
    let manifest = default_linux_relink_patch_manifest();
    assert_eq!(manifest.pin, "16cba0845075868d211c63674156fa37401d852e");
    assert_eq!(manifest.patches.len(), 3);
    assert_eq!(
        manifest.patches[0].name,
        "0000-relink-linux-portability.patch"
    );
    assert_eq!(
        manifest.patches[0].sha256,
        "786095049d8edadee7a54108d58f7db7f254fb0600bf9700c0ee12a5d433f809"
    );
    assert_eq!(
        manifest.patches[1].name,
        "0001-adaptive-controller-prompts.patch"
    );
    assert_eq!(
        manifest.patches[2].name,
        "0002-radv-igpu-visual-and-taau-fixes.patch"
    );
    assert_eq!(
        manifest.patches[2].sha256,
        "abf5c5ce13bfe41a6db8a7b3021e9b58f076d409a441a7d94324fcbc0626952e"
    );
    assert_eq!(DEFAULT_LINUX_RELINK_PATCH_FILES.len(), 3);

    let dir = temp_dir("patches");
    let written = write_default_linux_relink_patches(&dir).expect("write default linux patches");
    assert_eq!(written.series_digest(), manifest.series_digest());
    assert!(dir.join("patches-linux.manifest").is_file());
    assert!(dir.join("0000-relink-linux-portability.patch").is_file());
    assert!(dir.join("0001-adaptive-controller-prompts.patch").is_file());
    assert!(dir
        .join("0002-radv-igpu-visual-and-taau-fixes.patch")
        .is_file());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
mod linux_generation_tests {
    use super::temp_dir;
    use oot_build_probe::verify_relink_game_generation;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn sha256_hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(64);
        for b in digest {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }

    fn minimal_x86_64_elf(interp: bool, salt: u8) -> Vec<u8> {
        let kinds: &[u32] = if interp { &[3, 1, 2] } else { &[1, 2] };
        let table_end = 64 + 56 * kinds.len();
        let total = table_end + 16;
        let mut bytes = vec![0_u8; total];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2; // ELFCLASS64
        bytes[5] = 1; // ELFDATA2LSB
        bytes[6] = 1; // EV_CURRENT
        bytes[16..18].copy_from_slice(&3_u16.to_le_bytes()); // ET_DYN
        bytes[18..20].copy_from_slice(&62_u16.to_le_bytes()); // EM_X86_64
        bytes[20..24].copy_from_slice(&1_u32.to_le_bytes()); // EV_CURRENT
        bytes[32..40].copy_from_slice(&64_u64.to_le_bytes()); // e_phoff
        bytes[52..54].copy_from_slice(&64_u16.to_le_bytes()); // e_ehsize
        bytes[54..56].copy_from_slice(&56_u16.to_le_bytes()); // e_phentsize
        bytes[56..58].copy_from_slice(&(kinds.len() as u16).to_le_bytes()); // e_phnum
        for (index, kind) in kinds.iter().enumerate() {
            let at = 64 + 56 * index;
            bytes[at..at + 4].copy_from_slice(&kind.to_le_bytes());
            bytes[at + 32..at + 40].copy_from_slice(&(total as u64).to_le_bytes());
            bytes[at + 40..at + 48].copy_from_slice(&(total as u64).to_le_bytes());
        }
        bytes[total - 1] = salt;
        bytes
    }

    #[test]
    fn linux_generation_tolerates_sidecars_runtime_files_and_expanded_dirs() {
        let gen = temp_dir("gen");
        let relink = minimal_x86_64_elf(true, 1); // ET_DYN (PIE + PT_INTERP)
        let relink_vk = minimal_x86_64_elf(false, 2); // ET_DYN (SO)
        let image = b"synthetic-image-payload".to_vec();

        let relink_path = gen.join("relink");
        fs::write(&relink_path, &relink).unwrap();
        fs::set_permissions(&relink_path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(gen.join("relink_vk.so"), &relink_vk).unwrap();
        fs::write(gen.join("image.bin"), &image).unwrap();

        let manifest = format!(
            "format_version=1\nartifact_id=oot-build.relink-game-linux.v1\nrelink_size={}\nrelink_sha256={}\nrelink_vk_size={}\nrelink_vk_sha256={}\nimage_size={}\nimage_sha256={}\n",
            relink.len(),
            sha256_hex(&relink),
            relink_vk.len(),
            sha256_hex(&relink_vk),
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

        let sidecars = [
            "relink_shaders.bin",
            "relink_programs.idx",
            "relink_pipelines_warm.txt",
            "relink_hot_chunks.txt",
            "relink_symbol_order.txt",
            "relink_pgo_seeds.txt",
        ];
        for s in sidecars {
            fs::write(gen.join(s), b"sidecar").unwrap();
        }
        let runtime_files = [
            "relink_options.ini",
            "relink_env.txt",
            "relink_env.txt.txt",
            "relink_pipelines_warm.txt.stuck",
            "relink_exefs_mods_told.txt",
        ];
        for r in runtime_files {
            fs::write(gen.join(r), b"runtime").unwrap();
        }
        fs::write(gen.join("relink_options.ini.tmp"), b"tmp").unwrap();
        fs::write(gen.join("relink_shaders.bin.tmp"), b"tmp").unwrap();

        verify_relink_game_generation(&gen)
            .expect("generation with runtime sidecars should verify");

        fs::write(gen.join("unexpected.sh"), b"nope").unwrap();
        assert!(
            verify_relink_game_generation(&gen).is_err(),
            "unexpected file must be rejected"
        );
        let _ = fs::remove_dir_all(&gen);
    }
}
