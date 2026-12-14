//! Artifact record and verifier for a Linux game install generation.
//!
//! A generation holds the `relink` PIE executable, the `relink_vk.so` renderer
//! and the `image.bin` image, each pinned by size and SHA-256 in
//! `artifact.manifest`. The optional `romfs/` and `cache/` directories are
//! tolerated but never hashed (they can hold gigabytes and change between
//! launches); they may contain only regular files and directories. Anything
//! else, and any symlink, is drift.

use super::{
    encode_hex, open_regular_file, validate_linux_elf, ElfRole, VerifyError, MANIFEST_NAME,
};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Artifact id carried by the manifest of a Linux game install generation.
pub const RELINK_GAME_ARTIFACT_ID: &str = "oot-build.relink-game-linux.v1";

const RELINK_NAME: &str = "relink";
const RELINK_VK_NAME: &str = "relink_vk.so";
const IMAGE_NAME: &str = "image.bin";
const TOLERATED_DIRS: [&str; 2] = ["romfs", "cache"];

/// The manifest is eight short lines; 1 KiB leaves room without inviting abuse.
const MAX_GAME_MANIFEST_BYTES: usize = 1024;
const MAX_RELINK_BYTES: u64 = 256 * 1024 * 1024;
const MAX_RELINK_VK_BYTES: u64 = 128 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 1024 * 1024 * 1024;
/// Bounds the lstat-only walk of `romfs/` and `cache/`.
const MAX_TOLERATED_ENTRIES: usize = 200_000;
const MAX_TOLERATED_DEPTH: usize = 64;

/// Size and digest of one pinned file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameFileRecord {
    pub size: u64,
    pub sha256: String,
}

/// Verified record of a Linux game install generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameArtifactRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub relink: GameFileRecord,
    pub relink_vk: GameFileRecord,
    pub image: GameFileRecord,
}

fn bad_manifest(reason: &'static str) -> VerifyError {
    VerifyError::InvalidGameManifest(reason)
}

/// Check one directory entry set against the allowlist, lstat only.
fn check_layout(dir: &Path, allow_manifest: bool) -> Result<(), VerifyError> {
    if !fs::symlink_metadata(dir)?.file_type().is_dir() {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let mut seen = 0_usize;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        seen += 1;
        if seen > 4 + TOLERATED_DIRS.len() {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        let name = entry.file_name();
        let name = name.to_str().ok_or(VerifyError::UnexpectedGameEntries)?;
        let file_type = fs::symlink_metadata(entry.path())?.file_type();
        let ok = match name {
            RELINK_NAME | RELINK_VK_NAME | IMAGE_NAME => file_type.is_file(),
            MANIFEST_NAME => allow_manifest && file_type.is_file(),
            other if TOLERATED_DIRS.contains(&other) => file_type.is_dir(),
            _ => false,
        };
        if !ok {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        if file_type.is_dir() {
            check_tolerated_tree(&entry.path())?;
        }
    }
    Ok(())
}

/// Walk a tolerated tree without opening files: regular files and directories
/// only, bounded in count and depth.
fn check_tolerated_tree(root: &Path) -> Result<(), VerifyError> {
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_TOLERATED_DEPTH {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            entries += 1;
            if entries > MAX_TOLERATED_ENTRIES {
                return Err(VerifyError::UnexpectedGameEntries);
            }
            let file_type = fs::symlink_metadata(entry.path())?.file_type();
            if file_type.is_dir() {
                stack.push((entry.path(), depth + 1));
            } else if !file_type.is_file() {
                return Err(VerifyError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "symlink or special file inside a tolerated directory",
                )));
            }
        }
    }
    Ok(())
}

fn hash_limited(file: fs::File, limit: u64) -> io::Result<(u64, String)> {
    let mut file = file.take(limit + 1);
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds the verification size limit",
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok((size, encode_hex(&hasher.finalize())))
}

/// Validate one pinned file by role and hash it.
fn measure(dir: &Path, name: &str) -> Result<GameFileRecord, VerifyError> {
    let path = dir.join(name);
    let limit = match name {
        RELINK_NAME => {
            validate_linux_elf(&path, ElfRole::PieExecutable)?;
            let mode = fs::metadata(&path)?.permissions().mode();
            if mode & 0o100 == 0 {
                return Err(VerifyError::InvalidGameExecutable("file is not executable"));
            }
            MAX_RELINK_BYTES
        }
        RELINK_VK_NAME => {
            validate_linux_elf(&path, ElfRole::SharedObject)?;
            MAX_RELINK_VK_BYTES
        }
        _ => MAX_IMAGE_BYTES,
    };
    let (size, sha256) = hash_limited(open_regular_file(&path)?, limit)?;
    if name == IMAGE_NAME && size == 0 {
        return Err(bad_manifest("image is empty"));
    }
    Ok(GameFileRecord { size, sha256 })
}

fn render_manifest(record: &GameArtifactRecord) -> String {
    format!(
        "format_version={}\nartifact_id={}\nrelink_size={}\nrelink_sha256={}\nrelink_vk_size={}\nrelink_vk_sha256={}\nimage_size={}\nimage_sha256={}\n",
        record.format_version,
        record.artifact_id,
        record.relink.size,
        record.relink.sha256,
        record.relink_vk.size,
        record.relink_vk.sha256,
        record.image.size,
        record.image.sha256,
    )
}

fn parse_manifest(dir: &Path) -> Result<GameArtifactRecord, VerifyError> {
    let file = open_regular_file(&dir.join(MANIFEST_NAME))?;
    if file.metadata()?.len() > MAX_GAME_MANIFEST_BYTES as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_GAME_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_GAME_MANIFEST_BYTES {
        return Err(VerifyError::MetadataTooLarge);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| bad_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != 8
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={RELINK_GAME_ARTIFACT_ID}")
    {
        return Err(bad_manifest("manifest fields are invalid"));
    }
    let size = |line: &str, key: &str| -> Result<u64, VerifyError> {
        let text = line
            .strip_prefix(key)
            .ok_or(bad_manifest("manifest fields are invalid"))?;
        let value: u64 = text.parse().map_err(|_| bad_manifest("size is invalid"))?;
        if value.to_string() != text {
            return Err(bad_manifest("size is not canonical"));
        }
        Ok(value)
    };
    let digest = |line: &str, key: &str| -> Result<String, VerifyError> {
        let text = line
            .strip_prefix(key)
            .ok_or(bad_manifest("manifest fields are invalid"))?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(bad_manifest("digest is invalid"));
        }
        Ok(text.to_owned())
    };
    Ok(GameArtifactRecord {
        format_version: 1,
        artifact_id: RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink: GameFileRecord {
            size: size(lines[2], "relink_size=")?,
            sha256: digest(lines[3], "relink_sha256=")?,
        },
        relink_vk: GameFileRecord {
            size: size(lines[4], "relink_vk_size=")?,
            sha256: digest(lines[5], "relink_vk_sha256=")?,
        },
        image: GameFileRecord {
            size: size(lines[6], "image_size=")?,
            sha256: digest(lines[7], "image_sha256=")?,
        },
    })
}

/// Verify an immutable published (or staged) game install generation: strict
/// allowlisted layout, no symlinks, ELF roles, then size and digest of the
/// three pinned files against the manifest. `romfs/` and `cache/` are checked
/// for shape only and never hashed.
pub fn verify_relink_game_generation(generation: &Path) -> Result<GameArtifactRecord, VerifyError> {
    check_layout(generation, true)?;
    let expected = parse_manifest(generation)?;
    for (name, want) in [
        (RELINK_NAME, &expected.relink),
        (RELINK_VK_NAME, &expected.relink_vk),
        (IMAGE_NAME, &expected.image),
    ] {
        let actual = measure(generation, name)?;
        if actual.size != want.size {
            return Err(VerifyError::SizeMismatch {
                expected: want.size,
                actual: actual.size,
            });
        }
        if actual.sha256 != want.sha256 {
            return Err(VerifyError::DigestMismatch);
        }
    }
    Ok(expected)
}

/// Seal a staged install into an immutable generation under `output_root`.
///
/// `staged` must hold exactly `relink`, `relink_vk.so`, `image.bin` and
/// optionally `romfs/` and `cache/`, and no manifest. The manifest is written,
/// the result verified, and the stage renamed to a content-addressed
/// `generation-*` directory. If that generation already exists and verifies it
/// holds exactly the measured record it is reused and the stage is left
/// untouched; one that verifies but holds a different record is refused. A failure leaves the stage as it
/// was given.
pub fn publish_relink_game_generation(
    output_root: &Path,
    staged: &Path,
) -> Result<PathBuf, VerifyError> {
    check_layout(staged, false)?;
    let record = GameArtifactRecord {
        format_version: 1,
        artifact_id: RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink: measure(staged, RELINK_NAME)?,
        relink_vk: measure(staged, RELINK_VK_NAME)?,
        image: measure(staged, IMAGE_NAME)?,
    };
    let manifest = render_manifest(&record);
    let digest = encode_hex(&Sha256::digest(manifest.as_bytes()));
    let generation = output_root.join(format!("generation-{}", &digest[..16]));
    match fs::symlink_metadata(&generation) {
        Ok(_) => {
            if verify_relink_game_generation(&generation)? != record {
                return Err(VerifyError::DigestMismatch);
            }
            return Ok(generation);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let manifest_path = staged.join(MANIFEST_NAME);
    let outcome = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&manifest_path)?;
        file.write_all(manifest.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if verify_relink_game_generation(staged)? != record {
            return Err(VerifyError::DigestMismatch);
        }
        fs::rename(staged, &generation)?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&manifest_path);
    }
    outcome.map(|()| generation)
}
