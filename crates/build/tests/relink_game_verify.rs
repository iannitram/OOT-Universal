#![cfg(target_os = "linux")]

//! Artifact record and verifier for a Linux game install. Every ELF here is
//! authored in this file; no game data is involved.

use oot_build_probe::{
    publish_relink_game_generation, verify_relink_game_generation, VerifyError,
    RELINK_GAME_ARTIFACT_ID,
};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-relink-game-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Minimal 64-bit little-endian x86-64 ET_DYN with PT_LOAD and PT_DYNAMIC,
/// plus PT_INTERP when `interp` is set. `salt` varies the bytes.
fn elf(interp: bool, salt: u8) -> Vec<u8> {
    let kinds: &[u32] = if interp { &[3, 1, 2] } else { &[1, 2] };
    let table_end = 64 + 56 * kinds.len();
    let total = table_end + 16;
    let mut bytes = vec![0_u8; total];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    bytes[16..18].copy_from_slice(&3_u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&62_u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[32..40].copy_from_slice(&64_u64.to_le_bytes());
    bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
    bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
    bytes[56..58].copy_from_slice(&(kinds.len() as u16).to_le_bytes());
    for (index, kind) in kinds.iter().enumerate() {
        let at = 64 + 56 * index;
        bytes[at..at + 4].copy_from_slice(&kind.to_le_bytes());
        bytes[at + 32..at + 40].copy_from_slice(&(total as u64).to_le_bytes());
        bytes[at + 40..at + 48].copy_from_slice(&(total as u64).to_le_bytes());
    }
    bytes[total - 1] = salt;
    bytes
}

fn write_exec(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A staged install: the three files, no manifest yet.
fn stage(root: &Path) -> PathBuf {
    let dir = root.join("staged");
    fs::create_dir(&dir).unwrap();
    write_exec(&dir.join("relink"), &elf(true, 1));
    fs::write(dir.join("relink_vk.so"), elf(false, 2)).unwrap();
    fs::write(dir.join("image.bin"), b"authored image bytes").unwrap();
    dir
}

/// Publish a staged install and return the generation directory.
fn published(temp: &TempDir) -> PathBuf {
    let staged = stage(&temp.0);
    let out = temp.0.join("out");
    fs::create_dir(&out).unwrap();
    publish_relink_game_generation(&out, &staged).unwrap()
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn publish_then_verify_round_trips_and_records_each_file() {
    let temp = TempDir::new();
    let generation = published(&temp);
    let record = verify_relink_game_generation(&generation).unwrap();
    assert_eq!(record.format_version, 1);
    assert_eq!(record.artifact_id, RELINK_GAME_ARTIFACT_ID);
    assert_eq!(record.artifact_id, "oot-build.relink-game-linux.v1");
    assert_eq!(record.relink.size, elf(true, 1).len() as u64);
    assert_eq!(record.relink.sha256, sha(&elf(true, 1)));
    assert_eq!(record.relink_vk.sha256, sha(&elf(false, 2)));
    assert_eq!(record.image.size, 20);
    assert_eq!(record.image.sha256, sha(b"authored image bytes"));
    // Publication moved the stage; the generation holds the manifest.
    assert!(!temp.0.join("staged").exists());
    assert!(generation.join("artifact.manifest").is_file());
}

#[test]
fn publishing_the_same_install_twice_reuses_the_generation() {
    let temp = TempDir::new();
    let first = published(&temp);
    let again = stage(&temp.0);
    let second = publish_relink_game_generation(&temp.0.join("out"), &again).unwrap();
    assert_eq!(first, second);
}

#[test]
fn romfs_and_cache_are_tolerated_and_not_hashed() {
    let temp = TempDir::new();
    let generation = published(&temp);
    let before = verify_relink_game_generation(&generation).unwrap();
    fs::create_dir_all(generation.join("romfs/nested")).unwrap();
    fs::write(generation.join("romfs/nested/asset"), b"one").unwrap();
    fs::create_dir(generation.join("cache")).unwrap();
    fs::write(generation.join("cache/shader.bin"), b"cached").unwrap();
    assert_eq!(verify_relink_game_generation(&generation).unwrap(), before);
    // Contents may change between launches without invalidating the record.
    fs::write(generation.join("romfs/nested/asset"), b"two, longer").unwrap();
    fs::write(generation.join("cache/new"), b"x").unwrap();
    assert_eq!(verify_relink_game_generation(&generation).unwrap(), before);
}

#[test]
fn symlinks_are_rejected_everywhere() {
    let temp = TempDir::new();
    let generation = published(&temp);
    fs::create_dir_all(generation.join("romfs")).unwrap();
    symlink("/", generation.join("romfs/link")).unwrap();
    assert!(verify_relink_game_generation(&generation).is_err());
    fs::remove_file(generation.join("romfs/link")).unwrap();
    verify_relink_game_generation(&generation).unwrap();

    fs::remove_dir(generation.join("romfs")).unwrap();
    fs::create_dir(temp.0.join("elsewhere")).unwrap();
    symlink(temp.0.join("elsewhere"), generation.join("romfs")).unwrap();
    assert!(verify_relink_game_generation(&generation).is_err());
    fs::remove_file(generation.join("romfs")).unwrap();

    let bytes = fs::read(generation.join("image.bin")).unwrap();
    fs::write(temp.0.join("real-image"), bytes).unwrap();
    fs::remove_file(generation.join("image.bin")).unwrap();
    symlink(temp.0.join("real-image"), generation.join("image.bin")).unwrap();
    assert!(verify_relink_game_generation(&generation).is_err());
}

#[test]
fn unexpected_top_level_entries_are_drift() {
    let temp = TempDir::new();
    let generation = published(&temp);
    fs::write(generation.join("extra"), b"x").unwrap();
    assert!(matches!(
        verify_relink_game_generation(&generation),
        Err(VerifyError::UnexpectedGameEntries)
    ));
    fs::remove_file(generation.join("extra")).unwrap();
    // A file where a tolerated directory belongs is also drift.
    fs::write(generation.join("romfs"), b"x").unwrap();
    assert!(matches!(
        verify_relink_game_generation(&generation),
        Err(VerifyError::UnexpectedGameEntries)
    ));
    fs::remove_file(generation.join("romfs")).unwrap();
    fs::remove_file(generation.join("image.bin")).unwrap();
    assert!(verify_relink_game_generation(&generation).is_err());
}

#[test]
fn tampered_or_resized_files_fail() {
    let temp = TempDir::new();
    let generation = published(&temp);
    let relink = generation.join("relink");
    let original = fs::read(&relink).unwrap();
    let mut same_size = original.clone();
    *same_size.last_mut().unwrap() ^= 0xff;
    write_exec(&relink, &same_size);
    assert!(matches!(
        verify_relink_game_generation(&generation),
        Err(VerifyError::DigestMismatch)
    ));
    let mut longer = original.clone();
    longer.push(0);
    write_exec(&relink, &longer);
    assert!(matches!(
        verify_relink_game_generation(&generation),
        Err(VerifyError::SizeMismatch { .. })
    ));
    write_exec(&relink, &original);
    verify_relink_game_generation(&generation).unwrap();
    fs::write(generation.join("image.bin"), b"authored image byteZ").unwrap();
    assert!(matches!(
        verify_relink_game_generation(&generation),
        Err(VerifyError::DigestMismatch)
    ));
}

#[test]
fn elf_roles_are_enforced_on_publish() {
    let publish = |relink: &[u8], vk: &[u8], mode: u32, image: &[u8]| {
        let temp = TempDir::new();
        let staged = stage(&temp.0);
        fs::write(staged.join("relink"), relink).unwrap();
        fs::set_permissions(staged.join("relink"), fs::Permissions::from_mode(mode)).unwrap();
        fs::write(staged.join("relink_vk.so"), vk).unwrap();
        fs::write(staged.join("image.bin"), image).unwrap();
        let out = temp.0.join("out");
        fs::create_dir(&out).unwrap();
        publish_relink_game_generation(&out, &staged)
    };
    publish(&elf(true, 1), &elf(false, 2), 0o755, b"i").unwrap();
    // The game binary is a PIE executable: it must name an interpreter.
    assert!(matches!(
        publish(&elf(false, 1), &elf(false, 2), 0o755, b"i"),
        Err(VerifyError::InvalidGameExecutable(_))
    ));
    // The renderer is a shared object: it must not.
    assert!(matches!(
        publish(&elf(true, 1), &elf(true, 2), 0o755, b"i"),
        Err(VerifyError::InvalidSharedLibrary(_))
    ));
    // Not executable.
    assert!(matches!(
        publish(&elf(true, 1), &elf(false, 2), 0o644, b"i"),
        Err(VerifyError::InvalidGameExecutable(_))
    ));
    // Not ELF at all.
    assert!(publish(b"MZ not elf", &elf(false, 2), 0o755, b"i").is_err());
    assert!(publish(&elf(true, 1), b"", 0o755, b"i").is_err());
    // An empty image is no image.
    assert!(matches!(
        publish(&elf(true, 1), &elf(false, 2), 0o755, b""),
        Err(VerifyError::InvalidGameManifest(_))
    ));
}

#[test]
fn image_larger_than_the_probe_limit_is_accepted() {
    let temp = TempDir::new();
    let staged = stage(&temp.0);
    let image = fs::File::create(staged.join("image.bin")).unwrap();
    image.set_len(80 * 1024 * 1024).unwrap();
    drop(image);
    let out = temp.0.join("out");
    fs::create_dir(&out).unwrap();
    let generation = publish_relink_game_generation(&out, &staged).unwrap();
    assert_eq!(
        verify_relink_game_generation(&generation)
            .unwrap()
            .image
            .size,
        80 * 1024 * 1024
    );
}

#[test]
fn malformed_manifests_are_rejected() {
    let temp = TempDir::new();
    let generation = published(&temp);
    let path = generation.join("artifact.manifest");
    let good = fs::read_to_string(&path).unwrap();
    let cases: Vec<String> = vec![
        good.replace("relink-game-linux.v1", "relink-game-linux.v2"),
        good.replace("format_version=1", "format_version=2"),
        good.trim_end().to_owned(),
        format!("{good}extra=1\n"),
        good.lines().rev().collect::<Vec<_>>().join("\n") + "\n",
        good.replace("image_size=20", "image_size=-1"),
        good.replacen("sha256=", "sha256=XX", 1),
        "x".repeat(64 * 1024),
    ];
    for bad in cases {
        fs::write(&path, bad).unwrap();
        assert!(verify_relink_game_generation(&generation).is_err());
    }
    fs::remove_file(&path).unwrap();
    assert!(verify_relink_game_generation(&generation).is_err());
}

#[test]
fn publish_refuses_a_stage_with_extra_entries_or_a_manifest() {
    let temp = TempDir::new();
    let staged = stage(&temp.0);
    fs::write(staged.join("artifact.manifest"), b"forged\n").unwrap();
    let out = temp.0.join("out");
    fs::create_dir(&out).unwrap();
    assert!(publish_relink_game_generation(&out, &staged).is_err());
    fs::remove_file(staged.join("artifact.manifest")).unwrap();
    fs::write(staged.join("stray"), b"x").unwrap();
    assert!(matches!(
        publish_relink_game_generation(&out, &staged),
        Err(VerifyError::UnexpectedGameEntries)
    ));
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
}

#[test]
fn reuse_refuses_a_generation_that_does_not_hold_the_staged_install() {
    let temp = TempDir::new();
    let out = temp.0.join("out");
    fs::create_dir(&out).unwrap();
    let generation = publish_relink_game_generation(&out, &stage(&temp.0)).unwrap();

    // Replace the generation with a different, self-consistent install.
    let other_root = temp.0.join("other");
    fs::create_dir(&other_root).unwrap();
    let other_stage = stage(&other_root);
    fs::write(other_stage.join("image.bin"), b"different").unwrap();
    let other_out = other_root.join("out");
    fs::create_dir(&other_out).unwrap();
    let other = publish_relink_game_generation(&other_out, &other_stage).unwrap();
    fs::remove_dir_all(&generation).unwrap();
    fs::rename(&other, &generation).unwrap();
    verify_relink_game_generation(&generation).unwrap();

    let again = stage(&temp.0);
    assert!(matches!(
        publish_relink_game_generation(&out, &again),
        Err(VerifyError::DigestMismatch)
    ));
    // The stage is left untouched.
    assert!(again.join("image.bin").is_file());
}

#[test]
fn a_symlinked_generation_is_refused_on_reuse_and_on_verify() {
    let temp = TempDir::new();
    let out = temp.0.join("out");
    fs::create_dir(&out).unwrap();
    let generation = publish_relink_game_generation(&out, &stage(&temp.0)).unwrap();
    let real = temp.0.join("real-generation");
    fs::rename(&generation, &real).unwrap();
    symlink(&real, &generation).unwrap();

    assert!(verify_relink_game_generation(&generation).is_err());
    assert!(publish_relink_game_generation(&out, &stage(&temp.0)).is_err());
}
