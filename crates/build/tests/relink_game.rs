#![cfg(target_os = "linux")]

//! Integration tests for C9 (`build_relink_game`), C10 (pre-build extracted-copy
//! re-verification + `accepted_digest` / `ProductionCacheKey` receipt binding),
//! and C11 (published game generation retention, in-use locking, and eviction).
//!
//! Uses authored NUP fixtures, authored fake `make_game.py` shell workers, and
//! authored minimal ELF bytes (no real game copy or real compiler).

use oot_build_probe::relink_progress::{ProgressEvent, RelinkStage};
use oot_build_probe::{
    build_relink_game, evict_relink_game_generation, lookup_verified_relink_game_generation,
    prune_relink_game_generations, read_relink_game_key_receipt,
    verify_keyed_relink_game_generation, verify_relink_game_generation, BuildError,
    CompilerIdentity, GameBuildSpec, GameGenerationLock, GameRetentionError, GameRetentionPolicy,
    GameRetentionRequest, GameSandbox, TargetTriple, VerifyError, RELINK_GAME_ARTIFACT_ID,
};
use oot_copy::extract::{extract_nup, ExtractError, EXTRACT_MANIFEST_NAME};
use oot_copy::nup::{accept_nup_stable, crc32_ieee, AcceptedCopy, FileSource};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const VERSION: u32 = 131_072;
const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;
const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";
const REQUIRED: &str = "Pack/sub/data.bin";

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "oot-relink-game-int-{}-{}-{id}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Minimal 64-bit little-endian x86-64 ET_DYN with PT_LOAD and PT_DYNAMIC,
/// plus PT_INTERP when `interp` is true.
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

/// Build a valid standard Zstandard frame containing one raw uncompressed block.
fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() <= 255);
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&0xFD2F_B528_u32.to_le_bytes());
    // Single_Segment_Flag = 1, Frame_Content_Size_Flag = 0 -> 1-byte FCS.
    out.push(0x20);
    out.push(payload.len() as u8);
    // 3-byte block header: Last_Block=1, Block_Type=0 (Raw), Block_Size=len.
    let block_hdr = ((payload.len() as u32) << 3) | 1;
    out.extend_from_slice(&block_hdr.to_le_bytes()[..3]);
    out.extend_from_slice(payload);
    out
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn npdm() -> Vec<u8> {
    let mut bytes = vec![0; 0x200];
    bytes[..4].copy_from_slice(b"META");
    put32(&mut bytes, 0x70, 0x80);
    put32(&mut bytes, 0x74, 0x40);
    put32(&mut bytes, 0x78, 0xc0);
    put32(&mut bytes, 0x7c, 0x80);
    bytes[0x80..0x84].copy_from_slice(b"ACI0");
    put64(&mut bytes, 0x90, PROGRAM);
    bytes
}

fn nso(build: [u8; 4], extra: u8) -> Vec<u8> {
    let mut bytes = vec![extra; 256];
    bytes[..4].copy_from_slice(b"NSO0");
    bytes[0x40..0x44].copy_from_slice(&build);
    bytes
}

fn restbl(names: &[(&[u8], u32)]) -> Vec<u8> {
    let mut out = b"RESTBL".to_vec();
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&64u32.to_le_bytes());
    let crc = [(crc32_ieee(b"authored/crc.bin"), 4096u32)];
    out.extend_from_slice(&(crc.len() as u32).to_le_bytes());
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    for (c, s) in crc {
        out.extend_from_slice(&c.to_le_bytes());
        out.extend_from_slice(&s.to_le_bytes());
    }
    for &(name, size) in names {
        let mut slot = vec![0u8; 64];
        slot[..name.len()].copy_from_slice(name);
        out.extend_from_slice(&slot);
        out.extend_from_slice(&size.to_le_bytes());
    }
    out
}

fn assemble_authored_nup(salt: u8) -> Vec<u8> {
    struct DirSpec {
        name: &'static [u8],
        children: Vec<u32>,
    }
    struct FileSpec {
        name: &'static [u8],
        bytes: Vec<u8>,
    }
    let table_inner = restbl(&[(REQUIRED.as_bytes(), 128)]);
    let table_bytes = raw_zstd_frame(&table_inner);
    let dirs = [
        DirSpec {
            name: b"root",
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs",
            children: vec![7, 8, 9],
        },
        DirSpec {
            name: b"romfs",
            children: vec![3, 5],
        },
        DirSpec {
            name: b"System",
            children: vec![4],
        },
        DirSpec {
            name: b"Resource",
            children: vec![10],
        },
        DirSpec {
            name: b"Pack",
            children: vec![6],
        },
        DirSpec {
            name: b"sub",
            children: vec![11],
        },
    ];
    let files = [
        FileSpec {
            name: b"main",
            bytes: nso(BUILD, 0x11),
        },
        FileSpec {
            name: b"main.npdm",
            bytes: npdm(),
        },
        FileSpec {
            name: b"sdk",
            bytes: nso([1, 2, 3, 4], salt),
        },
        FileSpec {
            name: TABLE,
            bytes: table_bytes,
        },
        FileSpec {
            name: b"data.bin",
            bytes: format!("authored-data-{salt}").into_bytes(),
        },
    ];

    let mut names = Vec::new();
    let mut dir_names = Vec::with_capacity(dirs.len());
    for d in &dirs {
        dir_names.push((names.len(), d.name.len()));
        names.extend_from_slice(d.name);
    }
    let mut file_names = Vec::with_capacity(files.len());
    for f in &files {
        file_names.push((names.len(), f.name.len()));
        names.extend_from_slice(f.name);
    }
    let children: Vec<u32> = dirs
        .iter()
        .flat_map(|d| d.children.iter().copied())
        .collect();
    let dirs_at = TOC_HEADER + TITLE;
    let files_at = dirs_at + dirs.len() * DIR;
    let children_at = files_at + files.len() * FILE;
    let names_at = children_at + children.len() * 4;
    let toc_size = names_at + names.len();
    let blob = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob];
    let mut extents = Vec::with_capacity(files.len());
    for f in &files {
        let at = bytes.len().next_multiple_of(16);
        bytes.resize(at, 0);
        extents.push((at as u64, f.bytes.len() as u64));
        bytes.extend_from_slice(&f.bytes);
    }

    bytes[..4].copy_from_slice(b"NUP\x01");
    put64(&mut bytes, 8, HEADER as u64);
    put64(&mut bytes, 16, toc_size as u64);
    put64(&mut bytes, 0x38, blob as u64);
    let total_len = bytes.len() as u64;
    put64(&mut bytes, 0x40, total_len);

    let toc = HEADER;
    bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
    put32(&mut bytes, toc + 4, 1);
    put64(&mut bytes, toc + 8, dirs.len() as u64);
    put64(&mut bytes, toc + 16, files.len() as u64);
    put64(&mut bytes, toc + 24, names_at as u64);
    put64(&mut bytes, toc + 32, names.len() as u64);

    let title = toc + TOC_HEADER;
    put64(&mut bytes, title, PROGRAM);
    put32(&mut bytes, title + 8, 0);
    put32(&mut bytes, title + 12, 1);
    put32(&mut bytes, title + 16, 2);
    put32(&mut bytes, title + 20, VERSION);

    let mut first = 0u32;
    for (i, d) in dirs.iter().enumerate() {
        let off = toc + dirs_at + i * DIR;
        let (no, nl) = dir_names[i];
        put32(&mut bytes, off, no as u32);
        put32(&mut bytes, off + 4, nl as u32);
        put32(&mut bytes, off + 8, first);
        put32(&mut bytes, off + 12, d.children.len() as u32);
        first += d.children.len() as u32;
    }
    for (i, &c) in children.iter().enumerate() {
        put32(&mut bytes, toc + children_at + i * 4, c);
    }
    bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
    for (i, f) in files.iter().enumerate() {
        let off = toc + files_at + i * FILE;
        let (no, nl) = file_names[i];
        let (offset, size) = extents[i];
        let digest: [u8; 32] = Sha256::digest(&f.bytes).into();
        put32(&mut bytes, off, no as u32);
        put32(&mut bytes, off + 4, nl as u32);
        put64(&mut bytes, off + 8, size);
        put64(&mut bytes, off + 16, offset);
        put64(&mut bytes, off + 24, size);
        bytes[off + 32..off + 64].copy_from_slice(&digest);
        bytes[off + 64] = 0;
    }
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
    bytes[0x18..0x38].copy_from_slice(&digest);
    bytes
}

fn write_exec(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_exec_bytes(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fixture {
    temp: TempDir,
    source: PathBuf,
    extracted: PathBuf,
    cpm: PathBuf,
    out: PathBuf,
    accepted: AcceptedCopy,
    relink_bin: PathBuf,
    relink_vk_so: PathBuf,
    image_bin: PathBuf,
}

fn accept_and_extract(root: &Path, label: &str, salt: u8) -> (AcceptedCopy, PathBuf) {
    let nup_path = root.join(format!("{label}.nup"));
    fs::write(&nup_path, assemble_authored_nup(salt)).unwrap();
    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    let extracted = root.join(format!("extracted-{label}"));
    extract_nup(
        &accepted,
        &mut source,
        &extracted,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    (accepted, extracted)
}

fn fixture() -> Fixture {
    let temp = TempDir::new();
    let source = temp.0.join("src");
    fs::create_dir_all(source.join("nx2")).unwrap();
    fs::write(source.join("nx2/make_game.py"), "# authored stand-in\n").unwrap();
    let cpm = temp.0.join("cpm");
    fs::create_dir(&cpm).unwrap();
    let out = temp.0.join("out");
    fs::create_dir(&out).unwrap();
    let (accepted, extracted) = accept_and_extract(&temp.0, "main", 0x22);

    let relink_bin = temp.0.join("authored-relink");
    write_exec_bytes(&relink_bin, &elf(true, 1));
    let relink_vk_so = temp.0.join("authored-relink_vk.so");
    fs::write(&relink_vk_so, elf(false, 2)).unwrap();
    let image_bin = temp.0.join("authored-image.bin");
    fs::write(&image_bin, b"authored game image bytes").unwrap();

    Fixture {
        temp,
        source,
        extracted,
        cpm,
        out,
        accepted,
        relink_bin,
        relink_vk_so,
        image_bin,
    }
}

impl Fixture {
    fn python(&self, body: &str) -> PathBuf {
        let path = self.temp.0.join("fake-python");
        let args = self.temp.0.join("args.txt");
        let env = self.temp.0.join("env.txt");
        write_exec(
            &path,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\npwd >> '{}'\nenv > '{}'\n{body}\n",
                args.display(),
                args.display(),
                env.display()
            ),
        );
        path
    }

    fn copy_outputs_script(&self) -> String {
        format!(
            "out_dir=\"\"\nwhile [ $# -gt 0 ]; do\n  case \"$1\" in\n    --out) out_dir=\"$2\"; shift 2;;\n    *) shift;;\n  esac\ndone\nmkdir -p \"$out_dir/romfs/Pack\"\ncp '{}' \"$out_dir/relink\"\nchmod 0755 \"$out_dir/relink\"\ncp '{}' \"$out_dir/relink_vk.so\"\ncp '{}' \"$out_dir/image.bin\"\nprintf 'copied-asset' > \"$out_dir/romfs/Pack/asset.bin\"\n",
            self.relink_bin.display(),
            self.relink_vk_so.display(),
            self.image_bin.display(),
        )
    }

    fn spec(&self, python: PathBuf) -> GameBuildSpec {
        let mut spec = GameBuildSpec::new(
            self.source.clone(),
            self.extracted.clone(),
            self.cpm.clone(),
            python,
            GameSandbox::Direct,
            "b".repeat(64),
            CompilerIdentity::new("clang version 22.1.8").unwrap(),
            TargetTriple::new("x86_64-unknown-linux-gnu").unwrap(),
        );
        spec.jobs = 3;
        spec.deadline = Duration::from_secs(20);
        spec
    }
}

fn entries(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn fake_make_game_publishes_verified_keyed_generation_with_scrubbed_env_and_args() {
    let fx = fixture();
    let python = fx.python(&fx.copy_outputs_script());
    let spec = fx.spec(python);
    let expected_key = spec.cache_key(&fx.accepted).unwrap();

    let generation = build_relink_game(&spec, &fx.accepted, &fx.out, |_| {}, || false)
        .expect("game build should succeed");

    assert_eq!(
        entries(&generation),
        BTreeSet::from([
            "artifact.key".to_owned(),
            "artifact.manifest".to_owned(),
            "image.bin".to_owned(),
            "relink".to_owned(),
            "relink_vk.so".to_owned(),
            "romfs".to_owned(),
        ])
    );
    assert_eq!(entries(&fx.out).len(), 1, "no staging left behind");

    let record = verify_relink_game_generation(&generation).unwrap();
    assert_eq!(record.artifact_id, RELINK_GAME_ARTIFACT_ID);
    assert_eq!(record.relink.size, elf(true, 1).len() as u64);
    assert_eq!(record.relink_vk.size, elf(false, 2).len() as u64);
    assert_eq!(record.image.size, b"authored game image bytes".len() as u64);

    let keyed = verify_keyed_relink_game_generation(
        &generation,
        expected_key,
        fx.accepted.accepted_digest(),
    )
    .unwrap();
    assert_eq!(keyed.artifact, record);
    assert_eq!(keyed.receipt.cache_key, expected_key);
    assert_eq!(keyed.receipt.accepted_digest, fx.accepted.accepted_digest());

    let args = fs::read_to_string(fx.temp.0.join("args.txt")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(&lines[..3], ["-I", "-u", "nx2/make_game.py"]);
    assert_eq!(lines[3], "--exefs");
    assert_eq!(Path::new(lines[4]), fx.extracted.join("exefs"));
    assert_eq!(lines[5], "--romfs");
    assert_eq!(Path::new(lines[6]), fx.extracted.join("romfs"));
    assert_eq!(lines[7], "--out");
    assert!(Path::new(lines[8]).starts_with(&fx.out));
    assert_eq!(lines[9], "--work");
    assert!(Path::new(lines[10]).starts_with(&fx.out));
    assert_eq!(&lines[11..14], ["--jobs", "3", "--progress-lines"]);
    assert_eq!(Path::new(lines[14]), fx.source, "runs in staged source");

    let env = fs::read_to_string(fx.temp.0.join("env.txt")).unwrap();
    let mut pairs = std::collections::BTreeMap::new();
    for line in env.lines() {
        if let Some((key, value)) = line.split_once('=') {
            pairs.insert(key.to_owned(), value.to_owned());
        }
    }
    for shell_added in ["PWD", "SHLVL", "_", "OLDPWD"] {
        pairs.remove(shell_added);
    }
    assert_eq!(
        pairs.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "HOME",
            "LANG",
            "PATH",
            "PYTHONDONTWRITEBYTECODE",
            "RELINK_VERSION",
            "RX_CPM",
            "RX_RELEASE",
            "TMPDIR",
        ])
    );
    assert!(!pairs.contains_key("RELINK_NGX_SDK"));
    assert!(!pairs.contains_key("RX_VK_ONLY"));
}

#[test]
fn progress_lines_from_stdout_are_forwarded_and_redacted() {
    let fx = fixture();
    let body = format!(
        "printf '@@stage read Reading /secret/home/alice/copy.nup\\n'\n\
         printf '@@progress 0.5\\n'\n\
         printf 'progress 0.250 Translating /home/bob/work\\n'\n\
         printf '@@stage compile Compiling\\n'\n\
         printf '@@times 12 8 -1\\n'\n\
         printf '@@done /tmp/private/out dir\\n'\n\
         {}",
        fx.copy_outputs_script()
    );
    let python = fx.python(&body);
    let mut events = Vec::new();
    let generation = build_relink_game(
        &fx.spec(python),
        &fx.accepted,
        &fx.out,
        |e| events.push(e),
        || false,
    )
    .unwrap();
    assert!(generation.is_dir());

    assert!(events.contains(&ProgressEvent::Stage {
        stage: RelinkStage::Read,
        text: "Reading <path>".to_owned(),
    }));
    assert!(events.contains(&ProgressEvent::Progress { fraction: 0.5 }));
    assert!(events.contains(&ProgressEvent::Step {
        fraction: 0.25,
        text: "Translating <path>".to_owned(),
    }));
    assert!(events.contains(&ProgressEvent::Stage {
        stage: RelinkStage::Compile,
        text: "Compiling".to_owned(),
    }));
    assert!(events.contains(&ProgressEvent::Times {
        total_secs: 12.0,
        compile_secs: 8.0,
        previous_secs: None,
    }));
    assert!(events.contains(&ProgressEvent::Done));
    // Verify no private path leaked in any event.
    let debug = format!("{events:?}");
    assert!(!debug.contains("alice") && !debug.contains("bob") && !debug.contains("private"));
}

#[test]
fn cancellation_and_timeout_clean_staging_and_preserve_prior_generation() {
    let fx = fixture();
    let prior = fx.out.join("generation-prior");
    fs::create_dir(&prior).unwrap();
    fs::write(prior.join("keep"), b"good").unwrap();
    let before = entries(&fx.out);

    // Pre-start cancel.
    let python = fx.python("sleep 60 &\nwait");
    assert!(matches!(
        build_relink_game(
            &fx.spec(python.clone()),
            &fx.accepted,
            &fx.out,
            |_| {},
            || true
        ),
        Err(BuildError::Cancelled)
    ));
    assert_eq!(entries(&fx.out), before);

    // Mid-run cancel.
    let marker = fx.temp.0.join("args.txt");
    let err = build_relink_game(
        &fx.spec(python.clone()),
        &fx.accepted,
        &fx.out,
        |_| {},
        || marker.exists(),
    )
    .unwrap_err();
    assert!(matches!(err, BuildError::Cancelled), "{err:?}");
    assert_eq!(entries(&fx.out), before);

    // Deadline timeout.
    let mut spec = fx.spec(python);
    spec.deadline = Duration::from_millis(200);
    let err = build_relink_game(&spec, &fx.accepted, &fx.out, |_| {}, || false).unwrap_err();
    assert!(
        matches!(err, BuildError::SharedLibraryWorkerTimeout),
        "{err:?}"
    );
    assert_eq!(entries(&fx.out), before);
    assert_eq!(fs::read(prior.join("keep")).unwrap(), b"good");
}

#[test]
fn worker_failure_and_bad_outputs_are_refused() {
    let fx = fixture();
    let before = entries(&fx.out);

    // Non-zero exit.
    let fail_py = fx.python("echo 'compile failed: boom' >&2\nexit 17");
    let err =
        build_relink_game(&fx.spec(fail_py), &fx.accepted, &fx.out, |_| {}, || false).unwrap_err();
    match err {
        BuildError::GameWorkerFailed { status, stderr } => {
            assert_eq!(status, Some(17));
            assert!(stderr.contains("compile failed: boom"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(entries(&fx.out), before);

    // Symlinked `relink` output is refused.
    let sym_py = fx.python(&format!(
        "out_dir=\"\"\nwhile [ $# -gt 0 ]; do case \"$1\" in --out) out_dir=\"$2\"; shift 2;; *) shift;; esac; done\n\
         ln -s '{}' \"$out_dir/relink\"\ncp '{}' \"$out_dir/relink_vk.so\"\ncp '{}' \"$out_dir/image.bin\"\n",
        fx.relink_bin.display(),
        fx.relink_vk_so.display(),
        fx.image_bin.display(),
    ));
    let err =
        build_relink_game(&fx.spec(sym_py), &fx.accepted, &fx.out, |_| {}, || false).unwrap_err();
    assert!(matches!(err, BuildError::UnexpectedOutput(_)), "{err:?}");
    assert_eq!(entries(&fx.out), before);

    // Wrong ELF role (`relink` missing PT_INTERP).
    let non_pie = fx.temp.0.join("non-pie");
    write_exec_bytes(&non_pie, &elf(false, 9));
    let bad_elf_py = fx.python(&format!(
        "out_dir=\"\"\nwhile [ $# -gt 0 ]; do case \"$1\" in --out) out_dir=\"$2\"; shift 2;; *) shift;; esac; done\n\
         cp '{}' \"$out_dir/relink\"\nchmod 0755 \"$out_dir/relink\"\ncp '{}' \"$out_dir/relink_vk.so\"\ncp '{}' \"$out_dir/image.bin\"\n",
        non_pie.display(),
        fx.relink_vk_so.display(),
        fx.image_bin.display(),
    ));
    let err = build_relink_game(
        &fx.spec(bad_elf_py),
        &fx.accepted,
        &fx.out,
        |_| {},
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::GameVerification(VerifyError::InvalidGameExecutable(_))
        ),
        "{err:?}"
    );
    assert_eq!(entries(&fx.out), before);
}

#[test]
fn pre_build_reverification_refuses_tampered_extracted_copy_without_invoking_worker() {
    let fx = fixture();
    let invoked = fx.temp.0.join("worker-ran");
    let python = fx.python(&format!(
        "touch '{}'\n{}",
        invoked.display(),
        fx.copy_outputs_script()
    ));

    // 1. Wrong AcceptedCopy.
    let (other_accepted, _) = accept_and_extract(&fx.temp.0, "other", 0x99);
    let err = build_relink_game(
        &fx.spec(python.clone()),
        &other_accepted,
        &fx.out,
        |_| {},
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::ExtractedCopyVerification(ExtractError::DigestMismatch { .. })
        ),
        "{err:?}"
    );
    assert!(
        !invoked.exists(),
        "worker must not run on wrong AcceptedCopy"
    );

    // 2. Tampered extract.manifest.
    let extract_manifest = fx.extracted.join(EXTRACT_MANIFEST_NAME);
    let orig_manifest = fs::read(&extract_manifest).unwrap();
    fs::write(&extract_manifest, b"format_version=99\n").unwrap();
    let err = build_relink_game(
        &fx.spec(python.clone()),
        &fx.accepted,
        &fx.out,
        |_| {},
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::ExtractedCopyVerification(ExtractError::InvalidManifest(_))
        ),
        "{err:?}"
    );
    assert!(!invoked.exists());
    fs::write(&extract_manifest, &orig_manifest).unwrap();

    // 3. Tampered ExeFS file.
    let sdk_path = fx.extracted.join("exefs/sdk");
    let orig_sdk = fs::read(&sdk_path).unwrap();
    let mut bad_sdk = orig_sdk.clone();
    bad_sdk[8] ^= 0xff;
    fs::write(&sdk_path, &bad_sdk).unwrap();
    let err = build_relink_game(
        &fx.spec(python.clone()),
        &fx.accepted,
        &fx.out,
        |_| {},
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::ExtractedCopyVerification(ExtractError::DigestMismatch { .. })
        ),
        "{err:?}"
    );
    assert!(!invoked.exists());
    fs::write(&sdk_path, &orig_sdk).unwrap();

    // 3. Extra drift file inside extracted/romfs.
    let drift = fx.extracted.join("romfs/Pack/drift.bin");
    fs::write(&drift, b"drift").unwrap();
    let err = build_relink_game(
        &fx.spec(python.clone()),
        &fx.accepted,
        &fx.out,
        |_| {},
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::ExtractedCopyVerification(ExtractError::UnsafePath(_))
        ),
        "{err:?}"
    );
    assert!(!invoked.exists());
    fs::remove_file(&drift).unwrap();

    // 4. Symlink inside extracted/exefs.
    let link = fx.extracted.join("exefs/evil_link");
    symlink("/etc/passwd", &link).unwrap();
    let err = build_relink_game(
        &fx.spec(python.clone()),
        &fx.accepted,
        &fx.out,
        |_| {},
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::ExtractedCopyVerification(ExtractError::SymlinkRefused(_))
        ),
        "{err:?}"
    );
    assert!(!invoked.exists());
    fs::remove_file(&link).unwrap();

    // 5. Restored copy succeeds.
    let generation =
        build_relink_game(&fx.spec(python), &fx.accepted, &fx.out, |_| {}, || false).unwrap();
    assert!(invoked.exists());
    assert!(generation.is_dir());
}

#[test]
fn key_receipt_binds_accepted_digest_production_key_and_lookup() {
    let fx = fixture();
    let py1 = fx.python(&fx.copy_outputs_script());
    let spec1 = fx.spec(py1);
    let key1 = spec1.cache_key(&fx.accepted).unwrap();

    let image2 = fx.temp.0.join("authored-image-2.bin");
    fs::write(&image2, b"different authored game image bytes").unwrap();
    let py2 = fx.temp.0.join("fake-python-2");
    write_exec(
        &py2,
        &format!(
            "#!/bin/sh\nout_dir=\"\"\nwhile [ $# -gt 0 ]; do case \"$1\" in --out) out_dir=\"$2\"; shift 2;; *) shift;; esac; done\n\
             mkdir -p \"$out_dir\"\ncp '{}' \"$out_dir/relink\"\nchmod 0755 \"$out_dir/relink\"\n\
             cp '{}' \"$out_dir/relink_vk.so\"\ncp '{}' \"$out_dir/image.bin\"\n",
            fx.relink_bin.display(),
            fx.relink_vk_so.display(),
            image2.display(),
        ),
    );
    let mut spec2 = fx.spec(py2);
    spec2.build_options.push("-march=x86-64-v3".to_owned());
    let key2 = spec2.cache_key(&fx.accepted).unwrap();
    assert_ne!(key1, key2);

    let gen1 = build_relink_game(&spec1, &fx.accepted, &fx.out, |_| {}, || false).unwrap();
    let gen2 = build_relink_game(&spec2, &fx.accepted, &fx.out, |_| {}, || false).unwrap();
    assert_ne!(gen1, gen2);

    let receipt1 = read_relink_game_key_receipt(&gen1).unwrap();
    assert_eq!(receipt1.cache_key, key1);
    assert_eq!(receipt1.accepted_digest, fx.accepted.accepted_digest());

    assert_eq!(
        lookup_verified_relink_game_generation(&fx.out, key1, fx.accepted.accepted_digest())
            .unwrap(),
        Some(gen1.clone())
    );
    assert_eq!(
        lookup_verified_relink_game_generation(&fx.out, key2, fx.accepted.accepted_digest())
            .unwrap(),
        Some(gen2.clone())
    );
    assert_eq!(
        lookup_verified_relink_game_generation(&fx.out, key1, [0xaa; 32]).unwrap(),
        None
    );

    // Wrong key fails keyed verification.
    assert!(matches!(
        verify_keyed_relink_game_generation(&gen1, key2, fx.accepted.accepted_digest()),
        Err(VerifyError::KeyMismatch)
    ));

    // Swap artifact.key from gen2 into gen1 -> KeyManifestMismatch (or KeyMismatch on key1).
    let receipt2_bytes = fs::read(gen2.join("artifact.key")).unwrap();
    fs::write(gen1.join("artifact.key"), &receipt2_bytes).unwrap();
    assert!(matches!(
        verify_relink_game_generation(&gen1),
        Err(VerifyError::KeyManifestMismatch)
    ));
    assert!(matches!(
        verify_keyed_relink_game_generation(&gen1, key2, fx.accepted.accepted_digest()),
        Err(VerifyError::KeyManifestMismatch)
    ));
    assert_eq!(
        lookup_verified_relink_game_generation(&fx.out, key2, fx.accepted.accepted_digest())
            .unwrap(),
        Some(gen2)
    );

    // Missing artifact.key fails keyed verification.
    fs::remove_file(gen1.join("artifact.key")).unwrap();
    assert!(matches!(
        verify_keyed_relink_game_generation(&gen1, key1, fx.accepted.accepted_digest()),
        Err(VerifyError::KeyReceiptMissing)
    ));
    // Unkeyed verifier still accepts a valid unkeyed generation.
    assert!(verify_relink_game_generation(&gen1).is_ok());

    // Tampered manifest fails.
    fs::write(gen1.join("artifact.manifest"), b"format_version=2\n").unwrap();
    assert!(verify_relink_game_generation(&gen1).is_err());
}

fn build_distinct_generation(fx: &Fixture, salt: u8, image_size: usize) -> PathBuf {
    let relink_src = fx.temp.0.join(format!("relink-{salt}"));
    write_exec_bytes(&relink_src, &elf(true, salt));
    let image_src = fx.temp.0.join(format!("image-{salt}"));
    fs::write(&image_src, vec![salt; image_size]).unwrap();
    let py = fx.temp.0.join(format!("py-{salt}"));
    write_exec(
        &py,
        &format!(
            "#!/bin/sh\nout_dir=\"\"\nwhile [ $# -gt 0 ]; do case \"$1\" in --out) out_dir=\"$2\"; shift 2;; *) shift;; esac; done\n\
             mkdir -p \"$out_dir\"\ncp '{}' \"$out_dir/relink\"\nchmod 0755 \"$out_dir/relink\"\n\
             cp '{}' \"$out_dir/relink_vk.so\"\ncp '{}' \"$out_dir/image.bin\"\n",
            relink_src.display(),
            fx.relink_vk_so.display(),
            image_src.display(),
        ),
    );
    let mut spec = fx.spec(py);
    spec.build_options.push(format!("-Dsalt={salt}"));
    build_relink_game(&spec, &fx.accepted, &fx.out, |_| {}, || false).unwrap()
}

#[test]
fn retention_keeps_active_and_n_rollbacks_and_evicts_older_generations() {
    let fx = fixture();
    let g1 = build_distinct_generation(&fx, 1, 1024);
    let g2 = build_distinct_generation(&fx, 2, 1024);
    let g3 = build_distinct_generation(&fx, 3, 1024);
    let g4 = build_distinct_generation(&fx, 4, 1024);
    let g5 = build_distinct_generation(&fx, 5, 1024);

    let stale_staging = fx.out.join("staging-leftover");
    fs::create_dir(&stale_staging).unwrap();
    fs::write(stale_staging.join("partial"), b"stale-bytes").unwrap();

    let policy = GameRetentionPolicy {
        keep_rollbacks: 2,
        max_bytes: u64::MAX,
    };
    let report = prune_relink_game_generations(&GameRetentionRequest {
        output_root: &fx.out,
        active: Some(&g5),
        rollback_order: &[g4.clone(), g3.clone(), g2.clone(), g1.clone()],
        in_use: &[],
        policy: &policy,
    })
    .unwrap();

    assert_eq!(report.kept, vec![g5.clone(), g4.clone(), g3.clone()]);
    assert_eq!(
        report.removed.iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([&g2, &g1])
    );
    assert_eq!(report.removed_staging, vec![stale_staging.clone()]);
    assert!(!report.over_budget);
    assert!(!stale_staging.exists());
    assert!(g5.is_dir() && g4.is_dir() && g3.is_dir());
    assert!(!g2.exists() && !g1.exists());
}

#[test]
fn retention_enforces_bounded_disk_use_without_deleting_active() {
    let fx = fixture();
    let g1 = build_distinct_generation(&fx, 1, 100_000);
    let g2 = build_distinct_generation(&fx, 2, 100_000);
    let g3 = build_distinct_generation(&fx, 3, 100_000);
    let g4 = build_distinct_generation(&fx, 4, 100_000);

    let one_gen_bytes = fs::metadata(g4.join("image.bin")).unwrap().len() + 4096;
    // Budget allows 2 generations total (active g4 + 1 rollback g3), even though keep_rollbacks is 5.
    let policy = GameRetentionPolicy {
        keep_rollbacks: 5,
        max_bytes: one_gen_bytes * 2,
    };
    let report = prune_relink_game_generations(&GameRetentionRequest {
        output_root: &fx.out,
        active: Some(&g4),
        rollback_order: &[g3.clone(), g2.clone(), g1.clone()],
        in_use: &[],
        policy: &policy,
    })
    .unwrap();

    assert_eq!(report.kept, vec![g4.clone(), g3.clone()]);
    assert_eq!(
        report.removed.iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([&g2, &g1])
    );
    assert!(report.retained_bytes <= policy.max_bytes);
    assert!(!report.over_budget);

    // Budget smaller than `active` alone still refuses deleting `active`.
    let tiny_policy = GameRetentionPolicy {
        keep_rollbacks: 5,
        max_bytes: 16,
    };
    let report = prune_relink_game_generations(&GameRetentionRequest {
        output_root: &fx.out,
        active: Some(&g4),
        rollback_order: std::slice::from_ref(&g3),
        in_use: &[],
        policy: &tiny_policy,
    })
    .unwrap();
    assert_eq!(report.kept, vec![g4.clone()]);
    assert_eq!(report.removed, vec![g3.clone()]);
    assert!(report.over_budget);
    assert!(g4.is_dir());
    assert!(!g3.exists());
}

#[test]
fn retention_and_eviction_refuse_deleting_active_or_in_use_generation() {
    let fx = fixture();
    let g1 = build_distinct_generation(&fx, 1, 2048);
    let g2 = build_distinct_generation(&fx, 2, 2048);
    let g3 = build_distinct_generation(&fx, 3, 2048);

    // Direct eviction refuses `active`.
    let err = evict_relink_game_generation(&fx.out, &g3, Some(&g3)).unwrap_err();
    assert!(matches!(
        err,
        GameRetentionError::ActiveGenerationProtected(_)
    ));
    assert!(g3.is_dir());

    // Direct eviction refuses locked in-use generation.
    let lock = GameGenerationLock::acquire(&g2).unwrap();
    let err = evict_relink_game_generation(&fx.out, &g2, Some(&g3)).unwrap_err();
    assert!(matches!(err, GameRetentionError::GenerationInUse(_)));
    assert!(g2.is_dir());

    // Prune with keep_rollbacks=0 keeps `active` (g3), locked (g2), and `in_use` (g1).
    let policy = GameRetentionPolicy {
        keep_rollbacks: 0,
        max_bytes: 0,
    };
    let report = prune_relink_game_generations(&GameRetentionRequest {
        output_root: &fx.out,
        active: Some(&g3),
        rollback_order: &[],
        in_use: std::slice::from_ref(&g1),
        policy: &policy,
    })
    .unwrap();
    assert_eq!(
        report.kept.iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([&g3, &g2, &g1])
    );
    assert!(report.removed.is_empty());

    // Once lock is dropped and g1 is no longer in `in_use`, eviction succeeds.
    drop(lock);
    let freed = evict_relink_game_generation(&fx.out, &g2, Some(&g3)).unwrap();
    assert!(freed >= 2048);
    assert!(!g2.exists());
}

#[test]
fn retention_and_eviction_refuse_traversing_symlinks() {
    let fx = fixture();
    let g1 = build_distinct_generation(&fx, 1, 512);
    let outside = fx.temp.0.join("outside-secret");
    fs::create_dir(&outside).unwrap();
    let sentinel = outside.join("keep.txt");
    fs::write(&sentinel, b"must-survive").unwrap();

    // Symlinked generation-* entry inside output_root.
    let link_gen = fx.out.join("generation-symlinked");
    symlink(&outside, &link_gen).unwrap();
    let policy = GameRetentionPolicy::default();
    let err = prune_relink_game_generations(&GameRetentionRequest {
        output_root: &fx.out,
        active: Some(&g1),
        rollback_order: &[],
        in_use: &[],
        policy: &policy,
    })
    .unwrap_err();
    assert!(matches!(err, GameRetentionError::SymlinkRefused(_)));
    let err = evict_relink_game_generation(&fx.out, &link_gen, Some(&g1)).unwrap_err();
    assert!(matches!(err, GameRetentionError::SymlinkRefused(_)));
    assert_eq!(fs::read(&sentinel).unwrap(), b"must-survive");
    fs::remove_file(&link_gen).unwrap();

    // Symlink inside a generation's romfs/ directory.
    let g2 = build_distinct_generation(&fx, 2, 512);
    fs::create_dir(g2.join("romfs")).unwrap();
    symlink(&outside, g2.join("romfs/escape")).unwrap();
    let err = prune_relink_game_generations(&GameRetentionRequest {
        output_root: &fx.out,
        active: Some(&g1),
        rollback_order: &[],
        in_use: &[],
        policy: &policy,
    })
    .unwrap_err();
    assert!(matches!(err, GameRetentionError::SymlinkRefused(_)));
    let err = evict_relink_game_generation(&fx.out, &g2, Some(&g1)).unwrap_err();
    assert!(matches!(err, GameRetentionError::SymlinkRefused(_)));
    assert_eq!(fs::read(&sentinel).unwrap(), b"must-survive");
}

#[test]
fn parent_ngx_sdk_subprocess_entry() {
    if std::env::var_os("OOT_RELINK_GAME_NGX_CHILD").is_none() {
        return;
    }
    assert_eq!(
        std::env::var_os("RELINK_NGX_SDK").as_deref(),
        Some(std::ffi::OsStr::new("dummy-parent-ngx"))
    );
    let fx = fixture();
    let python = fx.python(&fx.copy_outputs_script());
    let spec = fx.spec(python);
    let generation = build_relink_game(&spec, &fx.accepted, &fx.out, |_| {}, || false)
        .expect("game build should succeed with parent RELINK_NGX_SDK set");
    assert!(generation.is_dir());
    let env = fs::read_to_string(fx.temp.0.join("env.txt")).unwrap();
    assert!(
        !env.lines().any(|line| line.starts_with("RELINK_NGX_SDK=")),
        "RELINK_NGX_SDK must be scrubbed even when set in parent environment"
    );
}

#[test]
fn parent_ngx_sdk_env_var_is_scrubbed_in_subprocess() {
    let exe = std::env::current_exe().unwrap();
    let output = std::process::Command::new(exe)
        .args(["--exact", "parent_ngx_sdk_subprocess_entry", "--nocapture"])
        .env("OOT_RELINK_GAME_NGX_CHILD", "1")
        .env("RELINK_NGX_SDK", "dummy-parent-ngx")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "subprocess failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn trailing_slash_dot_and_parent_traversal_symlinks_are_refused() {
    let fx = fixture();
    let invoked = fx.temp.0.join("worker-ran");
    let python = fx.python(&format!(
        "touch '{}'\n{}",
        invoked.display(),
        fx.copy_outputs_script()
    ));

    // 1. Symlinked `extracted` with trailing `/` and `/.` must be refused.
    let linked_extracted = fx.temp.0.join("linked-extracted");
    symlink(&fx.extracted, &linked_extracted).unwrap();
    for bad_path in [
        PathBuf::from(format!("{}/", linked_extracted.display())),
        linked_extracted.join("."),
        fx.extracted.join("../extracted-main"),
    ] {
        let mut spec = fx.spec(python.clone());
        spec.extracted = bad_path;
        let err = build_relink_game(&spec, &fx.accepted, &fx.out, |_| {}, || false).unwrap_err();
        assert!(
            matches!(err, BuildError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{err:?}"
        );
    }

    // 2. Symlinked `output_root` (including trailing `/` / `/.`) and symlinked ancestor before create_dir_all.
    let linked_out = fx.temp.0.join("linked-out");
    symlink(&fx.out, &linked_out).unwrap();
    for bad_out in [
        PathBuf::from(format!("{}/", linked_out.display())),
        linked_out.join("."),
        linked_out.join("nested/uncreated"),
        fx.out.join("../out"),
    ] {
        let err = build_relink_game(
            &fx.spec(python.clone()),
            &fx.accepted,
            &bad_out,
            |_| {},
            || false,
        )
        .unwrap_err();
        assert!(
            matches!(err, BuildError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{err:?}"
        );
    }
    assert!(
        !fx.out.join("nested").exists(),
        "create_dir_all must never traverse symlinked ancestor"
    );

    // 3. Symlinked `nx2/make_game.py` and `..` in `tool_path` / `read_only_dirs` / `Flatpak`.
    let real_script = fx.temp.0.join("real_make_game.py");
    fs::write(&real_script, "# real\n").unwrap();
    fs::remove_file(fx.source.join("nx2/make_game.py")).unwrap();
    symlink(&real_script, fx.source.join("nx2/make_game.py")).unwrap();
    let err = build_relink_game(
        &fx.spec(python.clone()),
        &fx.accepted,
        &fx.out,
        |_| {},
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(err, BuildError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput),
        "{err:?}"
    );
    fs::remove_file(fx.source.join("nx2/make_game.py")).unwrap();
    fs::write(fx.source.join("nx2/make_game.py"), "# authored\n").unwrap();

    for mutate in [
        (|s: &mut GameBuildSpec| s.tool_path = vec![PathBuf::from("/usr/../usr/bin")])
            as fn(&mut GameBuildSpec),
        |s| s.pkg_config_path = vec![PathBuf::from("/sdk/../a")],
        |s| s.read_only_dirs = vec![PathBuf::from("/venv/../other")],
        |s| s.python = PathBuf::from("/usr/../bin/python3"),
    ] {
        let mut spec = fx.spec(python.clone());
        mutate(&mut spec);
        let err = build_relink_game(&spec, &fx.accepted, &fx.out, |_| {}, || false).unwrap_err();
        assert!(
            matches!(err, BuildError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{err:?}"
        );
    }
    assert!(!invoked.exists(), "worker must never run on rejected paths");

    // 4. Trailing `/` and `/.` on symlinked generation for verify, lock, prune, and evict.
    let gen1 =
        build_relink_game(&fx.spec(python), &fx.accepted, &fx.out, |_| {}, || false).unwrap();
    let link_gen = fx.out.join("generation-linked");
    symlink(&gen1, &link_gen).unwrap();
    let expected_key = fx
        .spec(PathBuf::from("/bin/true"))
        .cache_key(&fx.accepted)
        .unwrap();

    for bad_gen in [
        PathBuf::from(format!("{}/", link_gen.display())),
        link_gen.join("."),
        fx.out.join("../out").join(gen1.file_name().unwrap()),
    ] {
        assert!(verify_relink_game_generation(&bad_gen).is_err());
        assert!(verify_keyed_relink_game_generation(
            &bad_gen,
            expected_key,
            fx.accepted.accepted_digest()
        )
        .is_err());
        assert!(GameGenerationLock::acquire(&bad_gen).is_err());
        assert!(evict_relink_game_generation(&fx.out, &bad_gen, None).is_err());
    }
    let policy = GameRetentionPolicy::default();
    for bad_out in [
        PathBuf::from(format!("{}/", linked_out.display())),
        linked_out.join("."),
        fx.out.join("../out"),
    ] {
        assert!(prune_relink_game_generations(&GameRetentionRequest {
            output_root: &bad_out,
            active: None,
            rollback_order: &[],
            in_use: &[],
            policy: &policy,
        })
        .is_err());
    }
    fs::remove_file(&link_gen).unwrap();
    assert!(verify_relink_game_generation(&gen1).is_ok());
}

#[test]
fn cancellation_during_extracted_copy_reverification_stops_before_worker() {
    let fx = fixture();
    let invoked = fx.temp.0.join("worker-ran");
    let python = fx.python(&format!(
        "touch '{}'\n{}",
        invoked.display(),
        fx.copy_outputs_script()
    ));

    // Return false for the initial check, then true on the 3rd poll (mid-verification).
    let mut polls = 0usize;
    let err = build_relink_game(
        &fx.spec(python),
        &fx.accepted,
        &fx.out,
        |_| {},
        || {
            polls += 1;
            polls >= 3
        },
    )
    .unwrap_err();
    assert!(matches!(err, BuildError::Cancelled), "{err:?}");
    assert!(
        !invoked.exists(),
        "worker must not run after verification cancel"
    );
    assert!(
        entries(&fx.out).is_empty(),
        "no staging created on verification cancel"
    );
}

#[test]
fn concurrent_lock_acquire_and_eviction_never_race_into_deleted_generation() {
    let fx = fixture();
    for round in 0..8u8 {
        let g = build_distinct_generation(&fx, 10 + round, 512);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

        let b1 = barrier.clone();
        let g1 = g.clone();
        let lock_thread = std::thread::spawn(move || {
            b1.wait();
            GameGenerationLock::acquire(&g1)
        });

        let b2 = barrier.clone();
        let out = fx.out.clone();
        let g2 = g.clone();
        let evict_thread = std::thread::spawn(move || {
            b2.wait();
            evict_relink_game_generation(&out, &g2, None)
        });

        let lock_res = lock_thread.join().unwrap();
        let evict_res = evict_thread.join().unwrap();

        match (lock_res, evict_res) {
            (Ok(lock), Err(GameRetentionError::GenerationInUse(_))) => {
                // Lock won: generation must still exist until lock is dropped.
                assert!(lock.generation().is_dir());
                drop(lock);
                evict_relink_game_generation(&fx.out, &g, None).unwrap();
            }
            (Err(_), Ok(_)) => {
                // Evict won: generation must be gone and lock acquisition failed closed.
                assert!(!g.exists());
            }
            (Ok(_), Ok(_)) => {
                panic!("lock acquire and eviction must never both succeed on round {round}");
            }
            (other_lock, other_evict) => {
                panic!("unexpected race outcome on round {round}: lock={other_lock:?}, evict={other_evict:?}");
            }
        }
    }
}
