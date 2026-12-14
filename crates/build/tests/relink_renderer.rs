#![cfg(target_os = "linux")]

//! Game-free `relink_vk.so` build. The default tests use a fake "python" worker and authored
//! ELF files; the real compile is an ignored, compiler-gated test. No game data is involved.

use oot_build_probe::{
    build_relink_renderer, verify_relink_renderer_generation, BuildError, RendererBuildSpec,
    RendererSandbox, VerifyError, DEFAULT_ALLOWED_NEEDED, RELINK_RENDERER_ARTIFACT_ID,
};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-relink-renderer-{}-{}",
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

/// Minimal x86-64 `ET_DYN` shared object with a real dynamic section naming `needed`.
fn elf_with_needed(needed: &[&str], salt: u8) -> Vec<u8> {
    let dyn_at = 64 + 2 * 56;
    let dyn_len = (needed.len() + 3) * 16;
    let str_at = dyn_at + dyn_len;
    let mut strtab = vec![0_u8];
    let mut name_offsets = Vec::new();
    for name in needed {
        name_offsets.push(strtab.len() as u64);
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
    }
    let total = str_at + strtab.len() + 1;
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
    bytes[56..58].copy_from_slice(&2_u16.to_le_bytes());
    let mut phdr = |index: usize, kind: u32, offset: usize, size: usize| {
        let at = 64 + 56 * index;
        bytes[at..at + 4].copy_from_slice(&kind.to_le_bytes());
        bytes[at + 8..at + 16].copy_from_slice(&(offset as u64).to_le_bytes());
        bytes[at + 16..at + 24].copy_from_slice(&(offset as u64).to_le_bytes());
        bytes[at + 32..at + 40].copy_from_slice(&(size as u64).to_le_bytes());
        bytes[at + 40..at + 48].copy_from_slice(&(size as u64).to_le_bytes());
    };
    phdr(0, 1, 0, total);
    phdr(1, 2, dyn_at, dyn_len);
    let mut entries: Vec<(u64, u64)> = name_offsets.iter().map(|&o| (1, o)).collect();
    entries.push((5, str_at as u64));
    entries.push((10, strtab.len() as u64));
    entries.push((0, 0));
    for (index, (tag, value)) in entries.iter().enumerate() {
        let at = dyn_at + 16 * index;
        bytes[at..at + 8].copy_from_slice(&tag.to_le_bytes());
        bytes[at + 8..at + 16].copy_from_slice(&value.to_le_bytes());
    }
    bytes[str_at..str_at + strtab.len()].copy_from_slice(&strtab);
    bytes[total - 1] = salt;
    bytes
}

fn write_exec(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fixture {
    temp: TempDir,
    source: PathBuf,
    cpm: PathBuf,
    out: PathBuf,
}

fn fixture() -> Fixture {
    let temp = TempDir::new();
    let source = temp.0.join("src");
    fs::create_dir_all(source.join("nx2")).unwrap();
    fs::write(source.join("nx2/build.py"), "# authored stand-in\n").unwrap();
    let cpm = temp.0.join("cpm");
    fs::create_dir(&cpm).unwrap();
    let out = temp.0.join("out");
    fs::create_dir(&out).unwrap();
    Fixture {
        temp,
        source,
        cpm,
        out,
    }
}

impl Fixture {
    /// A fake python that records its arguments and environment, then runs `body`.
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

    fn drop_elf(&self, needed: &[&str]) -> PathBuf {
        let elf = self.temp.0.join("authored.so");
        fs::write(&elf, elf_with_needed(needed, 7)).unwrap();
        elf
    }

    fn spec(&self, python: PathBuf) -> RendererBuildSpec {
        let mut spec = RendererBuildSpec::new(
            self.source.clone(),
            self.cpm.clone(),
            python,
            RendererSandbox::Direct,
        );
        spec.jobs = 3;
        spec.deadline = Duration::from_secs(20);
        spec
    }
}

const COPY_ELF: &str =
    "mkdir -p \"$OOT_WORK/sa/build\"\ncp '{ELF}' \"$OOT_WORK/sa/build/relink_vk.so\"";

fn copy_elf(elf: &Path) -> String {
    COPY_ELF.replace("{ELF}", &elf.display().to_string())
}

fn allowed() -> Vec<String> {
    DEFAULT_ALLOWED_NEEDED
        .iter()
        .map(|name| (*name).to_owned())
        .collect()
}

fn entries(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn fake_build_publishes_a_verified_generation_with_the_pinned_command_and_scrubbed_env() {
    let fx = fixture();
    let elf = fx.drop_elf(&["libc.so.6", "libm.so.6"]);
    let python = fx.python(&copy_elf(&elf));
    let generation = build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap();

    assert_eq!(
        entries(&generation),
        BTreeSet::from(["relink_vk.so".to_owned(), "artifact.manifest".to_owned()])
    );
    let record = verify_relink_renderer_generation(&generation, &allowed()).unwrap();
    assert_eq!(record.artifact_id, RELINK_RENDERER_ARTIFACT_ID);
    assert_eq!(record.artifact_id, "oot-build.relink-renderer-linux.v1");
    assert_eq!(record.needed, ["libc.so.6", "libm.so.6"]);
    assert_eq!(record.size, fs::metadata(&elf).unwrap().len());
    assert_eq!(entries(&fx.out).len(), 1, "no staging is left behind");

    let args = fs::read_to_string(fx.temp.0.join("args.txt")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(
        &lines[..6],
        ["-I", "-u", "nx2/build.py", "--standalone", "--jobs", "3"]
    );
    assert_eq!(Path::new(lines[6]), fx.source, "runs in the staged source");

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
    let keys: BTreeSet<&str> = pairs.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "HOME",
            "LANG",
            "OOT_WORK",
            "PATH",
            "PYTHONDONTWRITEBYTECODE",
            "RELINK_VERSION",
            "RX_CPM",
            "RX_RELEASE",
            "RX_VK_ONLY",
            "TMPDIR",
        ]),
        "nothing is inherited"
    );
    assert_eq!(pairs["RX_VK_ONLY"], "1");
    assert_eq!(pairs["RX_RELEASE"], "1");
    assert_eq!(pairs["RELINK_VERSION"], "v0.7.9.2");
    assert_eq!(Path::new(&pairs["RX_CPM"]), fx.cpm);
    assert_eq!(pairs["PATH"], "/usr/lib/sdk/llvm22/bin:/usr/bin");
    assert!(pairs["OOT_WORK"].starts_with(fx.out.to_str().unwrap()));
    assert!(
        !pairs.contains_key("RELINK_NGX_SDK"),
        "RELINK_NGX_SDK must stay unset (NGX off)"
    );
}

#[test]
fn parent_ngx_sdk_env_var_is_not_inherited_by_the_renderer_worker() {
    let fx = fixture();
    let elf = fx.drop_elf(&["libc.so.6"]);
    let python = fx.python(&copy_elf(&elf));
    std::env::set_var("RELINK_NGX_SDK", "dummy");
    let result = build_relink_renderer(&fx.spec(python), &fx.out, || false);
    std::env::remove_var("RELINK_NGX_SDK");
    result.expect("renderer build should succeed with parent RELINK_NGX_SDK scrubbed");
    let env = fs::read_to_string(fx.temp.0.join("env.txt")).unwrap();
    assert!(
        !env.lines().any(|line| line.starts_with("RELINK_NGX_SDK=")),
        "RELINK_NGX_SDK must be scrubbed even when set in the parent environment"
    );
}

#[test]
fn pkg_config_directories_are_passed_when_named() {
    let fx = fixture();
    let elf = fx.drop_elf(&[]);
    let python = fx.python(&copy_elf(&elf));
    let mut spec = fx.spec(python);
    spec.pkg_config_path = vec![PathBuf::from("/sdk/a"), PathBuf::from("/sdk/b")];
    let generation = build_relink_renderer(&spec, &fx.out, || false).unwrap();
    let env = fs::read_to_string(fx.temp.0.join("env.txt")).unwrap();
    assert!(env.contains("PKG_CONFIG_PATH=/sdk/a:/sdk/b\n"));
    assert!(env.contains("PKG_CONFIG_LIBDIR=/sdk/a:/sdk/b\n"));
    let record = verify_relink_renderer_generation(&generation, &allowed()).unwrap();
    assert!(record.needed.is_empty());
}

#[test]
fn identical_output_gives_identical_manifest_bytes() {
    let fx = fixture();
    let elf = fx.drop_elf(&["libc.so.6"]);
    let python = fx.python(&copy_elf(&elf));
    let first = build_relink_renderer(&fx.spec(python.clone()), &fx.out, || false).unwrap();
    let second = build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        fs::read(first.join("artifact.manifest")).unwrap(),
        fs::read(second.join("artifact.manifest")).unwrap()
    );
}

fn assert_nothing_new(fx: &Fixture, before: &BTreeSet<String>) {
    assert_eq!(&entries(&fx.out), before, "failure leaves no new entry");
}

#[test]
fn failed_worker_publishes_nothing_and_keeps_the_last_good_generation() {
    let fx = fixture();
    let prior = fx.out.join("generation-last-good");
    fs::create_dir(&prior).unwrap();
    fs::write(prior.join("keep"), b"good").unwrap();
    let before = entries(&fx.out);
    let python = fx.python("echo 'boom: undefined symbol' >&2\nexit 19");
    let error = build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap_err();
    match error {
        BuildError::SharedLibraryWorkerFailed { status, stderr } => {
            assert_eq!(status, Some(19));
            assert!(stderr.contains("boom: undefined symbol"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(fs::read(prior.join("keep")).unwrap(), b"good");
    assert_nothing_new(&fx, &before);
}

#[test]
fn success_without_the_library_is_refused() {
    let fx = fixture();
    let before = entries(&fx.out);
    let python = fx.python("exit 0");
    let error = build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap_err();
    assert!(
        matches!(error, BuildError::UnexpectedOutput(_)),
        "{error:?}"
    );
    assert_nothing_new(&fx, &before);
}

#[test]
fn a_symlinked_library_is_refused() {
    let fx = fixture();
    let before = entries(&fx.out);
    let elf = fx.drop_elf(&[]);
    let python = fx.python(&format!(
        "mkdir -p \"$OOT_WORK/sa/build\"\nln -s '{}' \"$OOT_WORK/sa/build/relink_vk.so\"",
        elf.display()
    ));
    let error = build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap_err();
    assert!(
        matches!(error, BuildError::UnexpectedOutput(_)),
        "{error:?}"
    );
    assert_nothing_new(&fx, &before);
}

#[test]
fn a_library_that_is_not_an_elf_shared_object_is_refused() {
    let fx = fixture();
    let before = entries(&fx.out);
    let python = fx.python("mkdir -p \"$OOT_WORK/sa/build\"\nprintf 'not an elf' > \"$OOT_WORK/sa/build/relink_vk.so\"");
    let error = build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap_err();
    assert!(
        matches!(
            error,
            BuildError::SharedLibraryVerification(VerifyError::InvalidSharedLibrary(_))
                | BuildError::SharedLibraryVerification(VerifyError::Io(_))
        ),
        "{error:?}"
    );
    assert_nothing_new(&fx, &before);
}

#[test]
fn a_needed_library_outside_the_allowlist_is_refused() {
    let fx = fixture();
    let before = entries(&fx.out);
    let elf = fx.drop_elf(&["libc.so.6", "libSDL2-2.0.so.0"]);
    let python = fx.python(&copy_elf(&elf));
    let error = build_relink_renderer(&fx.spec(python.clone()), &fx.out, || false).unwrap_err();
    assert!(
        matches!(
            error,
            BuildError::SharedLibraryVerification(VerifyError::InvalidSharedLibrary(_))
        ),
        "{error:?}"
    );
    assert!(
        !format!("{error:?}").contains("SDL2"),
        "sonames are not echoed"
    );
    assert_nothing_new(&fx, &before);
    // Naming the library in the allowlist accepts it.
    let mut spec = fx.spec(python);
    spec.allowed_needed.push("libSDL2-2.0.so.0".to_owned());
    let generation = build_relink_renderer(&spec, &fx.out, || false).unwrap();
    let record = verify_relink_renderer_generation(&generation, &spec.allowed_needed).unwrap();
    assert_eq!(record.needed, ["libSDL2-2.0.so.0", "libc.so.6"]);
}

#[test]
fn a_stalled_worker_times_out_and_leaves_no_stage() {
    let fx = fixture();
    let before = entries(&fx.out);
    let python = fx.python("sleep 60 &\nwait");
    let mut spec = fx.spec(python);
    spec.deadline = Duration::from_millis(200);
    let started = std::time::Instant::now();
    let error = build_relink_renderer(&spec, &fx.out, || false).unwrap_err();
    assert!(matches!(error, BuildError::SharedLibraryWorkerTimeout));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_nothing_new(&fx, &before);
}

#[test]
fn cancellation_before_and_during_the_build_publishes_nothing() {
    let fx = fixture();
    let before = entries(&fx.out);
    let python = fx.python("sleep 60 &\nwait");
    assert!(matches!(
        build_relink_renderer(&fx.spec(python.clone()), &fx.out, || true),
        Err(BuildError::Cancelled)
    ));
    let marker = fx.temp.0.join("args.txt");
    let error = build_relink_renderer(&fx.spec(python), &fx.out, || marker.exists()).unwrap_err();
    assert!(matches!(error, BuildError::Cancelled), "{error:?}");
    assert_nothing_new(&fx, &before);
}

#[test]
fn invalid_inputs_are_refused_before_anything_runs() {
    let fx = fixture();
    let elf = fx.drop_elf(&[]);
    let python = fx.python(&copy_elf(&elf));
    let invalid = |spec: &RendererBuildSpec, out: &Path| {
        matches!(
            build_relink_renderer(spec, out, || false),
            Err(BuildError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput
        )
    };
    let mut spec = fx.spec(python.clone());
    spec.jobs = 0;
    assert!(invalid(&spec, &fx.out));
    spec.jobs = 65;
    assert!(invalid(&spec, &fx.out));
    let mut spec = fx.spec(python.clone());
    spec.source = PathBuf::from("relative-source");
    assert!(invalid(&spec, &fx.out));
    let mut spec = fx.spec(python.clone());
    spec.cpm = PathBuf::from("relative-cpm");
    assert!(invalid(&spec, &fx.out));
    assert!(invalid(&fx.spec(python.clone()), Path::new("relative-out")));
    let mut spec = fx.spec(PathBuf::from("python"));
    spec.jobs = 1;
    assert!(invalid(&spec, &fx.out));
    let mut spec = fx.spec(python.clone());
    spec.tool_path = vec![PathBuf::from("/a:b")];
    assert!(invalid(&spec, &fx.out));
    let empty = fx.temp.0.join("empty-src");
    fs::create_dir(&empty).unwrap();
    let mut spec = fx.spec(python);
    spec.source = empty;
    assert!(invalid(&spec, &fx.out));
    assert!(!fx.temp.0.join("args.txt").exists(), "worker never ran");
    assert!(entries(&fx.out).is_empty());
}

fn published(fx: &Fixture, needed: &[&str]) -> PathBuf {
    let elf = fx.drop_elf(needed);
    let python = fx.python(&copy_elf(&elf));
    build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap()
}

#[test]
fn verification_rejects_tampering_extra_entries_and_manifest_drift() {
    let fx = fixture();
    let generation = published(&fx, &["libc.so.6"]);
    let copy = |name: &str| -> PathBuf {
        let dir = fx.temp.0.join(name);
        fs::create_dir(&dir).unwrap();
        for file in ["relink_vk.so", "artifact.manifest"] {
            fs::copy(generation.join(file), dir.join(file)).unwrap();
        }
        dir
    };
    let ok = copy("ok");
    assert!(verify_relink_renderer_generation(&ok, &allowed()).is_ok());

    let flipped = copy("flipped");
    let mut bytes = fs::read(flipped.join("relink_vk.so")).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(flipped.join("relink_vk.so"), bytes).unwrap();
    assert!(matches!(
        verify_relink_renderer_generation(&flipped, &allowed()),
        Err(VerifyError::DigestMismatch)
    ));

    let extra = copy("extra");
    fs::write(extra.join("extra"), b"x").unwrap();
    assert!(matches!(
        verify_relink_renderer_generation(&extra, &allowed()),
        Err(VerifyError::UnexpectedSharedLibraryEntries)
    ));

    let linked = copy("linked");
    fs::remove_file(linked.join("relink_vk.so")).unwrap();
    std::os::unix::fs::symlink(generation.join("relink_vk.so"), linked.join("relink_vk.so"))
        .unwrap();
    assert!(matches!(
        verify_relink_renderer_generation(&linked, &allowed()),
        Err(VerifyError::UnexpectedSharedLibraryEntries)
    ));

    let missing = copy("missing");
    fs::remove_file(missing.join("artifact.manifest")).unwrap();
    assert!(verify_relink_renderer_generation(&missing, &allowed()).is_err());

    let drift = copy("drift");
    let manifest = fs::read_to_string(drift.join("artifact.manifest")).unwrap();
    fs::write(
        drift.join("artifact.manifest"),
        manifest.replace("needed=libc.so.6", "needed=libm.so.6"),
    )
    .unwrap();
    assert!(matches!(
        verify_relink_renderer_generation(&drift, &allowed()),
        Err(VerifyError::InvalidSharedLibraryManifest(_))
    ));

    let size = copy("size");
    let manifest = fs::read_to_string(size.join("artifact.manifest")).unwrap();
    let wrong = manifest
        .lines()
        .map(|l| {
            if l.starts_with("relink_vk_size=") {
                "relink_vk_size=1".to_owned()
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(size.join("artifact.manifest"), wrong).unwrap();
    assert!(matches!(
        verify_relink_renderer_generation(&size, &allowed()),
        Err(VerifyError::SizeMismatch { .. })
    ));

    let junk = copy("junk");
    fs::write(junk.join("artifact.manifest"), b"format_version=1\n").unwrap();
    assert!(matches!(
        verify_relink_renderer_generation(&junk, &allowed()),
        Err(VerifyError::InvalidSharedLibraryManifest(_))
    ));
}

#[test]
fn malformed_elf_headers_and_segments_are_refused() {
    let fx = fixture();
    let gen_with = |name: &str, bytes: Vec<u8>| {
        let dir = fx.temp.0.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("relink_vk.so"), bytes).unwrap();
        verify_relink_renderer_generation(&dir, &allowed())
    };
    // Write a minimal valid manifest so we reach ELF inspection via a direct build or test:
    // Actually verify_relink_renderer_generation checks manifest first, so test via build_relink_renderer.
    let build_with = |bytes: Vec<u8>| {
        let elf = fx.temp.0.join("malformed.so");
        fs::write(&elf, bytes).unwrap();
        let python = fx.python(&copy_elf(&elf));
        build_relink_renderer(&fx.spec(python), &fx.out, || false)
    };
    let _ = gen_with;

    // 1. e_phentsize != 56
    let mut bad_phent = elf_with_needed(&["libc.so.6"], 1);
    bad_phent[54..56].copy_from_slice(&32_u16.to_le_bytes());
    assert!(matches!(
        build_with(bad_phent),
        Err(BuildError::SharedLibraryVerification(
            VerifyError::InvalidSharedLibrary(_)
        ))
    ));

    // 2. huge e_phnum (> MAX_PHNUM)
    let mut bad_phnum = elf_with_needed(&["libc.so.6"], 2);
    bad_phnum[56..58].copy_from_slice(&500_u16.to_le_bytes());
    assert!(matches!(
        build_with(bad_phnum),
        Err(BuildError::SharedLibraryVerification(
            VerifyError::InvalidSharedLibrary(_)
        ))
    ));

    // 3. out-of-bounds table_offset
    let mut bad_phoff = elf_with_needed(&["libc.so.6"], 3);
    let phoff_end = bad_phoff.len() as u64;
    bad_phoff[32..40].copy_from_slice(&phoff_end.to_le_bytes());
    assert!(matches!(
        build_with(bad_phoff),
        Err(BuildError::SharedLibraryVerification(
            VerifyError::InvalidSharedLibrary(_)
        ))
    ));

    // 4. duplicate PT_DYNAMIC
    let mut dup_dyn = elf_with_needed(&["libc.so.6"], 4);
    dup_dyn[64..68].copy_from_slice(&2_u32.to_le_bytes()); // overwrite PT_LOAD with PT_DYNAMIC
    assert!(matches!(
        build_with(dup_dyn),
        Err(BuildError::SharedLibraryVerification(
            VerifyError::InvalidSharedLibrary(_)
        ))
    ));

    // 5. DT_STRTAB extending past PT_LOAD.p_filesz
    let mut bad_strtab = elf_with_needed(&["libc.so.6"], 5);
    // Shrink PT_LOAD.p_filesz (at offset 64 + 32) to 16 bytes.
    bad_strtab[64 + 32..64 + 40].copy_from_slice(&16_u64.to_le_bytes());
    assert!(matches!(
        build_with(bad_strtab),
        Err(BuildError::SharedLibraryVerification(
            VerifyError::InvalidSharedLibrary(_)
        ))
    ));
}

#[test]
fn symlinked_output_parent_dir_is_refused() {
    let fx = fixture();
    let before = entries(&fx.out);
    let outside = fx.temp.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("relink_vk.so"), elf_with_needed(&[], 9)).unwrap();
    let python = fx.python(&format!(
        "mkdir -p \"$OOT_WORK/sa\"\nln -s '{}' \"$OOT_WORK/sa/build\"",
        outside.display()
    ));
    let error = build_relink_renderer(&fx.spec(python), &fx.out, || false).unwrap_err();
    assert!(
        matches!(error, BuildError::UnexpectedOutput(_)),
        "{error:?}"
    );
    assert_nothing_new(&fx, &before);
}

#[test]
fn invalid_flatpak_and_readonly_paths_are_refused() {
    let fx = fixture();
    let elf = fx.drop_elf(&[]);
    let python = fx.python(&copy_elf(&elf));

    let mut spec = fx.spec(python.clone());
    spec.read_only_dirs.push(PathBuf::from("relative/venv"));
    assert!(matches!(
        build_relink_renderer(&spec, &fx.out, || false),
        Err(BuildError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidInput
    ));

    let mut spec = fx.spec(python);
    spec.sandbox = RendererSandbox::Flatpak {
        flatpak: PathBuf::from("flatpak"),
        home: PathBuf::from("/h"),
        data_home: PathBuf::from("/h/.local/share"),
        runtime_dir: PathBuf::from("/run/user/1"),
        sdk_ref: oot_build_probe::DEFAULT_SDK_REF.to_owned(),
    };
    assert!(matches!(
        build_relink_renderer(&spec, &fx.out, || false),
        Err(BuildError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidInput
    ));
}

/// The real compile. Needs the Freedesktop SDK with the llvm22 extension, a Python venv with
/// capstone, lz4, numpy and zstandard, a staged pinned and patched source tree, and an `RX_CPM`
/// laid out by `tools/probes/steamos/prepare_cpm.sh`. It takes minutes cold and must not run
/// while device measurements are in progress.
///
/// Environment: `OOT_RENDERER_SOURCE`, `OOT_RENDERER_CPM`, `OOT_RENDERER_PYTHON` (absolute, as
/// seen in the sandbox), optional `OOT_RENDERER_VENV` (read-only mount), and either
/// `OOT_RENDERER_FLATPAK` (absolute flatpak path, runs the user SDK sandbox) or nothing to run
/// directly with `OOT_RENDERER_TOOL_PATH` as the tool `PATH`.
#[test]
#[ignore = "compiler-gated: needs the Freedesktop 26.08 SDK + llvm22, a Python venv, the staged pinned source and prepared RX_CPM"]
fn real_renderer_build_produces_a_verified_et_dyn_generation() {
    let var = |name: &str| -> PathBuf {
        PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")))
    };
    let sandbox = match std::env::var_os("OOT_RENDERER_FLATPAK") {
        Some(flatpak) => RendererSandbox::Flatpak {
            flatpak: PathBuf::from(flatpak),
            home: var("HOME"),
            data_home: std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| var("HOME").join(".local/share")),
            runtime_dir: var("XDG_RUNTIME_DIR"),
            sdk_ref: oot_build_probe::DEFAULT_SDK_REF.to_owned(),
        },
        None => RendererSandbox::Direct,
    };
    let mut spec = RendererBuildSpec::new(
        var("OOT_RENDERER_SOURCE"),
        var("OOT_RENDERER_CPM"),
        var("OOT_RENDERER_PYTHON"),
        sandbox,
    );
    if let Some(venv) = std::env::var_os("OOT_RENDERER_VENV") {
        spec.read_only_dirs.push(PathBuf::from(venv));
    }
    if let Some(path) = std::env::var_os("OOT_RENDERER_TOOL_PATH") {
        spec.tool_path = std::env::split_paths(&path).collect();
    }
    spec.deadline = Duration::from_secs(3600);
    let temp = TempDir::new();
    let generation =
        build_relink_renderer(&spec, &temp.0.join("out"), || false).expect("renderer build failed");
    let record = verify_relink_renderer_generation(&generation, &spec.allowed_needed)
        .expect("generation verifies");
    assert!(record.size > 0);
    let library = generation.join("relink_vk.so");
    for tool in ["readelf", "ldd"] {
        let mut command = std::process::Command::new(tool);
        if tool == "readelf" {
            command.arg("-d");
        }
        let Ok(output) = command.arg(&library).output() else {
            continue;
        };
        assert!(output.status.success(), "{tool} failed");
        if tool == "ldd" {
            assert!(
                !String::from_utf8_lossy(&output.stdout).contains("not found"),
                "unresolved dependency"
            );
        }
    }
}
