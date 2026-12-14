//! Game-free build of the pinned ProjectReLink `relink_vk.so` renderer (Linux).
//!
//! Runs `python -I -u nx2/build.py --standalone --jobs N` with `RX_VK_ONLY=1 RX_RELEASE=1`
//! against a staged, patched source tree (see [`crate::relink_source`]). At the pinned
//! commit that mode needs no game input: it compiles the Vulkan back end alone. The worker
//! runs through the contained runner with a cleared environment and, in the Flatpak mode,
//! with the network unshared and no host or home access beyond the named directories.
//!
//! The result must be an ELF64 x86-64 `ET_DYN` shared object whose `DT_NEEDED` closure stays
//! inside an allowlist. It is published as an immutable generation holding only
//! `relink_vk.so` and `artifact.manifest`. Nothing here reads game data.
//!
//! Provisional: the real compile is an ignored, compiler-gated test, and the Flatpak argument
//! list follows the earlier hand run but has not been run from this code on a device.

use super::worker::{run_worker, WorkerSpec};
use super::{
    check_cancelled, create_staging_dir, encode_hex, fs, io, open_regular_file, validate_linux_elf,
    BuildError, ElfRole, VerifyError, MANIFEST_NAME,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Artifact id carried by the manifest of a renderer generation.
pub const RELINK_RENDERER_ARTIFACT_ID: &str = "oot-build.relink-renderer-linux.v1";
/// The ReLink version string the build stamps; the pin is v0.7.9.2.
pub const RELINK_VERSION: &str = "v0.7.9.2";
/// Libraries the renderer may list as `DT_NEEDED`: the glibc set. The link uses
/// `-static-libstdc++ -static-libgcc -ldl -lpthread -lm`; Vulkan is loaded at run time.
pub const DEFAULT_ALLOWED_NEEDED: [&str; 6] = [
    "libc.so.6",
    "libm.so.6",
    "libdl.so.2",
    "libpthread.so.0",
    "librt.so.1",
    "ld-linux-x86-64.so.2",
];
/// The user Flatpak SDK the owner ruled.
pub const DEFAULT_SDK_REF: &str = "org.freedesktop.Sdk//26.08";
/// `PATH` inside the SDK sandbox: the llvm22 extension first.
pub const DEFAULT_SDK_PATH: [&str; 2] = ["/usr/lib/sdk/llvm22/bin", "/usr/bin"];

const RENDERER_NAME: &str = "relink_vk.so";
const SCRATCH_NAME: &str = "scratch";
const LOG_NAME: &str = "worker.log";
const MAX_RENDERER_BYTES: u64 = 128 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 4096;
const MAX_JOBS: u32 = 64;
const MAX_LOG_BYTES: u64 = 64 * 1024;
const MAX_DYNAMIC_BYTES: u64 = 64 * 1024;
const MAX_STRTAB_BYTES: u64 = 1024 * 1024;
const MAX_PHNUM: u64 = 256;
const PHDR_SIZE: u64 = 56;

/// How the worker is started.
#[derive(Debug, Clone)]
pub enum RendererSandbox {
    /// Start `python` directly with a cleared environment. For fake-worker tests, or when the
    /// caller is already inside the SDK and has unshared the network itself.
    Direct,
    /// `flatpak run --devel` of the user SDK, with the network unshared, no host or home
    /// filesystem and only the directories the build needs.
    Flatpak {
        /// Absolute path of the `flatpak` program.
        flatpak: PathBuf,
        /// `HOME` and `XDG_DATA_HOME` of the host process, so Flatpak finds the user install.
        home: PathBuf,
        data_home: PathBuf,
        /// `XDG_RUNTIME_DIR` of the host process.
        runtime_dir: PathBuf,
        /// Normally [`DEFAULT_SDK_REF`].
        sdk_ref: String,
    },
}

/// What to build and how.
#[derive(Debug, Clone)]
pub struct RendererBuildSpec {
    /// Staged, patched source tree (absolute). It is only read.
    pub source: PathBuf,
    /// The `RX_CPM` directory, laid out by `tools/probes/steamos/prepare_cpm.sh` (absolute).
    pub cpm: PathBuf,
    /// Absolute path of the Python 3 program, as seen inside the sandbox.
    pub python: PathBuf,
    /// Further read-only directories the sandbox needs (for example the Python venv).
    pub read_only_dirs: Vec<PathBuf>,
    /// `PATH` entries as seen inside the sandbox; must hold clang, clang++, lld and `nm`.
    pub tool_path: Vec<PathBuf>,
    /// `PKG_CONFIG_PATH` and `PKG_CONFIG_LIBDIR` entries as seen inside the sandbox.
    pub pkg_config_path: Vec<PathBuf>,
    /// Parallel compile jobs, 1 to 64.
    pub jobs: u32,
    pub sandbox: RendererSandbox,
    /// Longest the build may run.
    pub deadline: Duration,
    /// Sonames the finished library may need; see [`DEFAULT_ALLOWED_NEEDED`].
    pub allowed_needed: Vec<String>,
}

impl RendererBuildSpec {
    /// A spec with the defaults: two jobs, one hour, the glibc allowlist, the SDK `PATH`.
    pub fn new(source: PathBuf, cpm: PathBuf, python: PathBuf, sandbox: RendererSandbox) -> Self {
        Self {
            source,
            cpm,
            python,
            read_only_dirs: Vec::new(),
            tool_path: DEFAULT_SDK_PATH.iter().map(PathBuf::from).collect(),
            pkg_config_path: Vec::new(),
            jobs: 2,
            sandbox,
            deadline: Duration::from_secs(3600),
            allowed_needed: DEFAULT_ALLOWED_NEEDED
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }
}

/// Verified record of a renderer generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub size: u64,
    pub sha256: String,
    /// The `DT_NEEDED` sonames, sorted and unique.
    pub needed: Vec<String>,
}

pub(crate) fn invalid(message: &'static str) -> BuildError {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}

fn bad_manifest(reason: &'static str) -> VerifyError {
    VerifyError::InvalidSharedLibraryManifest(reason)
}

pub(crate) fn plain_text(path: &Path) -> Result<&str, BuildError> {
    path.to_str()
        .filter(|text| {
            !text.is_empty()
                && !text.contains([':', '=', ','])
                && !text.chars().any(char::is_control)
        })
        .ok_or_else(|| invalid("paths must be plain UTF-8 without ':', '=', ',' or control chars"))
}

pub(crate) fn plain_absolute<'a>(
    path: &'a Path,
    what: &'static str,
) -> Result<&'a str, BuildError> {
    if !path.is_absolute() {
        return Err(invalid(what));
    }
    plain_text(path)
}

fn join_paths(paths: &[PathBuf]) -> Result<String, BuildError> {
    let mut parts = Vec::with_capacity(paths.len());
    for path in paths {
        parts.push(plain_text(path)?);
    }
    Ok(parts.join(":"))
}

/// Shared scrubbed environment fields for ReLink Python workers. Nothing is inherited.
pub(crate) fn base_sandbox_env(
    tool_path: &[PathBuf],
    pkg_config_path: &[PathBuf],
    cpm: &Path,
    scratch: &Path,
) -> Result<Vec<(String, String)>, BuildError> {
    let mut env = vec![
        ("PATH".to_owned(), join_paths(tool_path)?),
        (
            "HOME".to_owned(),
            plain_text(&scratch.join("home"))?.to_owned(),
        ),
        (
            "TMPDIR".to_owned(),
            plain_text(&scratch.join("tmp"))?.to_owned(),
        ),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()),
        ("RX_RELEASE".to_owned(), "1".to_owned()),
        ("RX_CPM".to_owned(), plain_text(cpm)?.to_owned()),
        ("RELINK_VERSION".to_owned(), RELINK_VERSION.to_owned()),
    ];
    if !pkg_config_path.is_empty() {
        let list = join_paths(pkg_config_path)?;
        env.push(("PKG_CONFIG_PATH".to_owned(), list.clone()));
        env.push(("PKG_CONFIG_LIBDIR".to_owned(), list));
    }
    Ok(env)
}

/// The scrubbed build environment, seen inside the sandbox. Nothing is inherited.
fn build_env(
    spec: &RendererBuildSpec,
    scratch: &Path,
) -> Result<Vec<(String, String)>, BuildError> {
    let mut env = base_sandbox_env(&spec.tool_path, &spec.pkg_config_path, &spec.cpm, scratch)?;
    env.push(("RX_VK_ONLY".to_owned(), "1".to_owned()));
    env.push((
        "OOT_WORK".to_owned(),
        plain_text(&scratch.join("work"))?.to_owned(),
    ));
    Ok(env)
}

fn build_args(spec: &RendererBuildSpec) -> Vec<OsString> {
    vec![
        "-I".into(),
        "-u".into(),
        "nx2/build.py".into(),
        "--standalone".into(),
        "--jobs".into(),
        spec.jobs.to_string().into(),
    ]
}

/// The program, its arguments and the environment of the process that is started. The
/// environment is always applied to a cleared one.
pub(crate) struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

fn flatpak_dir(path: &Path, suffix: &str) -> Result<OsString, BuildError> {
    Ok(format!("--filesystem={}{suffix}", plain_text(path)?).into())
}

/// Shared direct/Flatpak sandbox launch builder for ReLink Python workers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_sandbox_launch(
    sandbox: &RendererSandbox,
    python: &Path,
    source: &Path,
    cpm: &Path,
    scratch: &Path,
    extra_read_only_dirs: &[PathBuf],
    read_only_dirs: &[PathBuf],
    env: Vec<(String, String)>,
    script_args: Vec<OsString>,
) -> Result<Launch, BuildError> {
    for dir in read_only_dirs {
        plain_absolute(dir, "read_only_dirs entries must be absolute paths")?;
    }
    match sandbox {
        RendererSandbox::Direct => Ok(Launch {
            program: python.to_path_buf(),
            args: script_args,
            env: env
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        }),
        RendererSandbox::Flatpak {
            flatpak,
            home,
            data_home,
            runtime_dir,
            sdk_ref,
        } => {
            if sdk_ref.is_empty()
                || sdk_ref.starts_with('-')
                || sdk_ref.contains(char::is_whitespace)
                || sdk_ref.chars().any(char::is_control)
            {
                return Err(invalid("invalid Flatpak SDK reference"));
            }
            plain_absolute(flatpak, "flatpak must be an absolute path")?;
            plain_absolute(home, "home must be an absolute path")?;
            plain_absolute(data_home, "data_home must be an absolute path")?;
            plain_absolute(runtime_dir, "runtime_dir must be an absolute path")?;
            let mut args: Vec<OsString> = vec![
                "run".into(),
                "--devel".into(),
                "--unshare=network".into(),
                "--nofilesystem=host".into(),
                "--nofilesystem=home".into(),
                format!("--command={}", plain_text(python)?).into(),
                format!("--cwd={}", plain_text(source)?).into(),
                flatpak_dir(scratch, "")?,
                flatpak_dir(source, ":ro")?,
                flatpak_dir(cpm, ":ro")?,
            ];
            for dir in extra_read_only_dirs {
                plain_absolute(dir, "read-only directory must be an absolute path")?;
                args.push(flatpak_dir(dir, ":ro")?);
            }
            for dir in read_only_dirs {
                args.push(flatpak_dir(dir, ":ro")?);
            }
            for (key, value) in env {
                args.push(format!("--env={key}={value}").into());
            }
            args.push(sdk_ref.clone().into());
            args.extend(script_args);
            Ok(Launch {
                program: flatpak.clone(),
                args,
                env: vec![
                    ("HOME".into(), home.clone().into_os_string()),
                    ("XDG_DATA_HOME".into(), data_home.clone().into_os_string()),
                    (
                        "XDG_RUNTIME_DIR".into(),
                        runtime_dir.clone().into_os_string(),
                    ),
                    ("PATH".into(), "/usr/bin:/bin".into()),
                ],
            })
        }
    }
}

/// Lay out the worker start. Crate-visible for tests: the Flatpak argument list is part of the
/// contract (no network, no host or home filesystem, only the named directories).
pub(crate) fn launch(spec: &RendererBuildSpec, scratch: &Path) -> Result<Launch, BuildError> {
    let env = build_env(spec, scratch)?;
    build_sandbox_launch(
        &spec.sandbox,
        &spec.python,
        &spec.source,
        &spec.cpm,
        scratch,
        &[],
        &spec.read_only_dirs,
        env,
        build_args(spec),
    )
}

pub(crate) fn require_dir(path: &Path, what: &'static str) -> Result<PathBuf, BuildError> {
    if !path.is_absolute() {
        return Err(invalid(what));
    }
    let canonical = path.canonicalize()?;
    if !canonical.is_dir() {
        return Err(invalid(what));
    }
    Ok(canonical)
}

/// Build and atomically publish a game-free `relink_vk.so` generation under `output_root`.
///
/// All inputs must be absolute trusted paths. On any failure nothing is published and an
/// earlier generation is untouched. When the process group could not be confirmed dead the
/// owned staging directory is left for safe recovery.
pub fn build_relink_renderer<F>(
    spec: &RendererBuildSpec,
    output_root: &Path,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    check_cancelled(&mut cancelled)?;
    if spec.jobs == 0 || spec.jobs > MAX_JOBS {
        return Err(invalid("jobs must be 1 to 64"));
    }
    if !spec.python.is_absolute() || !output_root.is_absolute() {
        return Err(invalid("python and output root must be absolute paths"));
    }
    let source = require_dir(&spec.source, "source must be an absolute directory")?;
    let cpm = require_dir(&spec.cpm, "RX_CPM must be an absolute directory")?;
    if !source.join("nx2/build.py").is_file() {
        return Err(invalid("source has no nx2/build.py"));
    }
    let mut spec = spec.clone();
    spec.source = source.clone();
    spec.cpm = cpm;
    // Refuse bad paths and a bad Flatpak reference before anything is created.
    launch(&spec, Path::new("/scratch"))?;
    fs::create_dir_all(output_root)?;
    let root = output_root.canonicalize()?;
    let (staging, generation) = create_staging_dir(&root)?;
    let scratch = staging.path().join(SCRATCH_NAME);
    let mut worker_drained = true;
    let outcome = (|| {
        for dir in ["home", "tmp", "work"] {
            fs::create_dir_all(scratch.join(dir))?;
        }
        let start = launch(&spec, &scratch)?;
        let worker = WorkerSpec {
            program: start.program,
            args: start.args,
            current_dir: source.clone(),
            clear_env: true,
            env: start.env,
            deadline: spec.deadline,
            log_path: staging.path().join(LOG_NAME),
            max_log_bytes: MAX_LOG_BYTES,
            observer: None,
        };
        let report = match run_worker(&worker, &mut cancelled) {
            Ok(report) => report,
            Err(error) => {
                // Do not remove scratch beneath a worker whose process group could not be
                // confirmed dead.
                worker_drained = !matches!(error, BuildError::SharedLibraryWorkerDrain(_));
                return Err(error);
            }
        };
        if !report.status.success() {
            return Err(BuildError::SharedLibraryWorkerFailed {
                status: report.status.code(),
                stderr: report.diagnostics,
            });
        }
        let work_dir = scratch.join("work");
        let mut cursor = work_dir.clone();
        for component in ["sa", "build"] {
            cursor.push(component);
            let meta = fs::symlink_metadata(&cursor).map_err(|_| {
                BuildError::UnexpectedOutput("the build did not produce relink_vk.so".into())
            })?;
            if !meta.file_type().is_dir() {
                return Err(BuildError::UnexpectedOutput(
                    "the build output directory is not a real directory".into(),
                ));
            }
        }
        let built = cursor.join(RENDERER_NAME);
        // A symlink the worker planted must not be followed out of the stage.
        open_regular_file(&built).map_err(|_| {
            BuildError::UnexpectedOutput("the build did not produce relink_vk.so".into())
        })?;
        fs::rename(&built, staging.path().join(RENDERER_NAME))?;
        fs::remove_dir_all(&scratch)?;
        fs::remove_file(staging.path().join(LOG_NAME))?;
        let record = measure(staging.path(), &spec.allowed_needed)
            .map_err(BuildError::SharedLibraryVerification)?;
        write_manifest(staging.path(), &record)?;
        verify_relink_renderer_generation(staging.path(), &spec.allowed_needed)
            .map_err(BuildError::SharedLibraryVerification)?;
        check_cancelled(&mut cancelled)?;
        fs::rename(staging.path(), &generation).map_err(BuildError::Publication)?;
        Ok(())
    })();
    if outcome.is_err() && worker_drained {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome.map(|()| generation)
}

fn hash_limited(file: fs::File) -> io::Result<(u64, String)> {
    let mut file = file.take(MAX_RENDERER_BYTES + 1);
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > MAX_RENDERER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds the verification size limit",
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok((size, encode_hex(&hasher.finalize())))
}

/// Check the shared object in `dir` and describe it.
fn measure(dir: &Path, allowed: &[String]) -> Result<RendererRecord, VerifyError> {
    let path = dir.join(RENDERER_NAME);
    validate_linux_elf(&path, ElfRole::SharedObject)?;
    let needed = needed_libraries(&path)?;
    // The offending soname is data from the built file and is deliberately not echoed.
    if needed.iter().any(|name| !allowed.contains(name)) {
        return Err(VerifyError::InvalidSharedLibrary(
            "a needed library is outside the allowlist",
        ));
    }
    let (size, sha256) = hash_limited(open_regular_file(&path)?)?;
    Ok(RendererRecord {
        format_version: 1,
        artifact_id: RELINK_RENDERER_ARTIFACT_ID.to_owned(),
        size,
        sha256,
        needed,
    })
}

fn render_manifest(record: &RendererRecord) -> String {
    format!(
        "format_version={}\nartifact_id={}\nrelink_vk_size={}\nrelink_vk_sha256={}\nneeded={}\n",
        record.format_version,
        record.artifact_id,
        record.size,
        record.sha256,
        record.needed.join(","),
    )
}

fn write_manifest(dir: &Path, record: &RendererRecord) -> io::Result<()> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(MANIFEST_NAME))?;
    file.write_all(render_manifest(record).as_bytes())?;
    file.sync_all()
}

fn parse_manifest(dir: &Path) -> Result<RendererRecord, VerifyError> {
    let file = open_regular_file(&dir.join(MANIFEST_NAME))?;
    if file.metadata()?.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::MetadataTooLarge);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| bad_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != 5
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={RELINK_RENDERER_ARTIFACT_ID}")
    {
        return Err(bad_manifest("manifest fields are invalid"));
    }
    let size_text = lines[2]
        .strip_prefix("relink_vk_size=")
        .ok_or(bad_manifest("manifest fields are invalid"))?;
    let size: u64 = size_text
        .parse()
        .map_err(|_| bad_manifest("size is invalid"))?;
    if size.to_string() != size_text {
        return Err(bad_manifest("size is not canonical"));
    }
    let digest = lines[3]
        .strip_prefix("relink_vk_sha256=")
        .ok_or(bad_manifest("manifest fields are invalid"))?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(bad_manifest("digest is invalid"));
    }
    let list = lines[4]
        .strip_prefix("needed=")
        .ok_or(bad_manifest("manifest fields are invalid"))?;
    let needed: Vec<String> = if list.is_empty() {
        Vec::new()
    } else {
        list.split(',').map(str::to_owned).collect()
    };
    if needed.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(bad_manifest("needed list is not sorted and unique"));
    }
    Ok(RendererRecord {
        format_version: 1,
        artifact_id: RELINK_RENDERER_ARTIFACT_ID.to_owned(),
        size,
        sha256: digest.to_owned(),
        needed,
    })
}

/// Verify an immutable published (or staged) renderer generation: exactly the shared object
/// and its manifest, no symlinks, the ELF role, the manifest's size, digest and `DT_NEEDED`
/// list, and every needed soname inside `allowed_needed`.
pub fn verify_relink_renderer_generation(
    generation: &Path,
    allowed_needed: &[String],
) -> Result<RendererRecord, VerifyError> {
    if !fs::symlink_metadata(generation)?.file_type().is_dir() {
        return Err(VerifyError::UnexpectedSharedLibraryEntries);
    }
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(generation)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| VerifyError::UnexpectedSharedLibraryEntries)?;
        if !fs::symlink_metadata(entry.path())?.file_type().is_file()
            || ![RENDERER_NAME, MANIFEST_NAME].contains(&name.as_str())
        {
            return Err(VerifyError::UnexpectedSharedLibraryEntries);
        }
        seen.insert(name);
    }
    if seen.len() != 2 {
        return Err(VerifyError::UnexpectedSharedLibraryEntries);
    }
    let expected = parse_manifest(generation)?;
    let actual = measure(generation, allowed_needed)?;
    if actual.size != expected.size {
        return Err(VerifyError::SizeMismatch {
            expected: expected.size,
            actual: actual.size,
        });
    }
    if actual.sha256 != expected.sha256 {
        return Err(VerifyError::DigestMismatch);
    }
    if actual.needed != expected.needed {
        return Err(bad_manifest("needed list differs from the library"));
    }
    Ok(expected)
}

fn le_u64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_at(file: &mut fs::File, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    if len > MAX_STRTAB_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ELF section read exceeds limit",
        ));
    }
    let mut bytes = vec![0_u8; len as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// The `DT_NEEDED` sonames of an ELF64 little-endian shared object, sorted and unique: what
/// `readelf -d` prints as `(NEEDED)`. The file must already have passed the ELF role check.
fn needed_libraries(path: &Path) -> Result<Vec<String>, VerifyError> {
    const DT_NULL: u64 = 0;
    const DT_NEEDED: u64 = 1;
    const DT_STRTAB: u64 = 5;
    const DT_STRSZ: u64 = 10;
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    let malformed = VerifyError::InvalidSharedLibrary;
    let mut file = open_regular_file(path)?;
    let file_size = file.metadata()?.len();
    let header = read_at(&mut file, 0, 64)?;
    let table_offset = le_u64(&header, 32).ok_or(malformed("ELF header is truncated"))?;
    let phentsize = u16::from_le_bytes([header[54], header[55]]);
    if u64::from(phentsize) != PHDR_SIZE {
        return Err(malformed("unexpected program header entry size"));
    }
    let count = u64::from(u16::from_le_bytes([header[56], header[57]]));
    if count > MAX_PHNUM {
        return Err(malformed("too many program headers"));
    }
    let table_bytes = count
        .checked_mul(PHDR_SIZE)
        .ok_or(malformed("program header table size overflows"))?;
    if table_offset
        .checked_add(table_bytes)
        .is_none_or(|end| end > file_size)
    {
        return Err(malformed("program header table is out of bounds"));
    }
    let table = read_at(&mut file, table_offset, table_bytes)?;
    let mut loads = Vec::new();
    let mut dynamic = None;
    for entry in table.as_chunks::<56>().0.iter() {
        let kind = le_u32(entry, 0).ok_or(malformed("program header is truncated"))?;
        let field = |at| le_u64(entry, at).ok_or(malformed("program header is truncated"));
        match kind {
            PT_LOAD => loads.push((field(8)?, field(16)?, field(32)?)),
            PT_DYNAMIC => {
                if dynamic.is_some() {
                    return Err(malformed("duplicate dynamic segment"));
                }
                dynamic = Some((field(8)?, field(32)?));
            }
            _ => {}
        }
    }
    let (dyn_offset, dyn_size) = dynamic.ok_or(malformed("dynamic segment is missing"))?;
    if dyn_size > MAX_DYNAMIC_BYTES
        || dyn_offset
            .checked_add(dyn_size)
            .is_none_or(|end| end > file_size)
    {
        return Err(malformed("dynamic segment is out of bounds"));
    }
    let dynamic_bytes = read_at(&mut file, dyn_offset, dyn_size)?;
    let (mut strtab, mut strsz) = (None, None);
    let mut needed_offsets = Vec::new();
    for entry in dynamic_bytes.as_chunks::<16>().0.iter() {
        let tag = le_u64(entry, 0).ok_or(malformed("dynamic entry is truncated"))?;
        let value = le_u64(entry, 8).ok_or(malformed("dynamic entry is truncated"))?;
        match tag {
            DT_NULL => break,
            DT_NEEDED => needed_offsets.push(value),
            DT_STRTAB => strtab = Some(value),
            DT_STRSZ => strsz = Some(value),
            _ => {}
        }
    }
    if needed_offsets.is_empty() {
        return Ok(Vec::new());
    }
    let (Some(vaddr), Some(size)) = (strtab, strsz) else {
        return Err(malformed("string table is missing"));
    };
    if size == 0 || size > MAX_STRTAB_BYTES {
        return Err(malformed("string table size is invalid"));
    }
    let file_offset = loads
        .iter()
        .find_map(|(offset, start, filesz)| {
            let delta = vaddr.checked_sub(*start)?;
            if delta.checked_add(size)? <= *filesz {
                offset.checked_add(delta)
            } else {
                None
            }
        })
        .ok_or(malformed("string table is outside the loaded segments"))?;
    if file_offset
        .checked_add(size)
        .is_none_or(|end| end > file_size)
    {
        return Err(malformed("string table is out of bounds"));
    }
    let strings = read_at(&mut file, file_offset, size)?;
    let mut names = BTreeSet::new();
    for offset in needed_offsets {
        let tail = usize::try_from(offset)
            .ok()
            .and_then(|offset| strings.get(offset..))
            .ok_or(malformed("needed name is outside the string table"))?;
        let end = tail
            .iter()
            .position(|&b| b == 0)
            .ok_or(malformed("needed name is unterminated"))?;
        let name = std::str::from_utf8(&tail[..end])
            .ok()
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            })
            .ok_or(malformed("needed name is not a plain soname"))?;
        names.insert(name.to_owned());
    }
    Ok(names.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(sandbox: RendererSandbox) -> RendererBuildSpec {
        let mut spec = RendererBuildSpec::new(
            PathBuf::from("/b/src"),
            PathBuf::from("/b/cpm"),
            PathBuf::from("/b/venv/bin/python"),
            sandbox,
        );
        spec.read_only_dirs.push(PathBuf::from("/b/venv"));
        spec.jobs = 4;
        spec
    }

    fn flatpak(sdk_ref: &str) -> RendererSandbox {
        RendererSandbox::Flatpak {
            flatpak: PathBuf::from("/usr/bin/flatpak"),
            home: PathBuf::from("/h"),
            data_home: PathBuf::from("/h/.local/share"),
            runtime_dir: PathBuf::from("/run/user/1"),
            sdk_ref: sdk_ref.to_owned(),
        }
    }

    #[test]
    fn flatpak_launch_unshares_the_network_and_grants_only_named_directories() {
        let start = launch(&spec(flatpak(DEFAULT_SDK_REF)), Path::new("/b/scratch")).unwrap();
        assert_eq!(start.program, Path::new("/usr/bin/flatpak"));
        let args: Vec<String> = start
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[..2], ["run", "--devel"]);
        for want in [
            "--unshare=network",
            "--nofilesystem=host",
            "--nofilesystem=home",
            "--command=/b/venv/bin/python",
            "--cwd=/b/src",
            "--filesystem=/b/scratch",
            "--filesystem=/b/src:ro",
            "--filesystem=/b/cpm:ro",
            "--filesystem=/b/venv:ro",
            "--env=RX_VK_ONLY=1",
            "--env=RX_RELEASE=1",
            "--env=RX_CPM=/b/cpm",
            "--env=OOT_WORK=/b/scratch/work",
            "--env=PATH=/usr/lib/sdk/llvm22/bin:/usr/bin",
        ] {
            assert!(args.iter().any(|arg| arg == want), "missing {want}");
        }
        assert!(
            !args.iter().any(|arg| arg.starts_with("--share=")
                || arg == "--filesystem=host"
                || arg == "--filesystem=home"
                || arg.starts_with("--socket=")),
            "no extra grants"
        );
        let tail = &args[args.len() - 7..];
        assert_eq!(
            tail,
            [
                "org.freedesktop.Sdk//26.08",
                "-I",
                "-u",
                "nx2/build.py",
                "--standalone",
                "--jobs",
                "4"
            ]
        );
        let keys: BTreeSet<String> = start
            .env
            .iter()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            keys,
            ["HOME", "PATH", "XDG_DATA_HOME", "XDG_RUNTIME_DIR"]
                .map(String::from)
                .into()
        );
    }

    #[test]
    fn flatpak_launch_refuses_odd_references_and_paths() {
        for bad in ["", "--share=network", "a b"] {
            assert!(launch(&spec(flatpak(bad)), Path::new("/b/scratch")).is_err());
        }
        let mut odd = spec(flatpak(DEFAULT_SDK_REF));
        odd.cpm = PathBuf::from("/b/cp:m");
        assert!(launch(&odd, Path::new("/b/scratch")).is_err());
        let mut odd = spec(flatpak(DEFAULT_SDK_REF));
        odd.read_only_dirs.push(PathBuf::from("/b/x=y"));
        assert!(launch(&odd, Path::new("/b/scratch")).is_err());
    }

    #[test]
    fn direct_launch_runs_python_itself() {
        let start = launch(&spec(RendererSandbox::Direct), Path::new("/b/scratch")).unwrap();
        assert_eq!(start.program, Path::new("/b/venv/bin/python"));
        assert_eq!(start.args.first().unwrap(), "-I");
    }

    #[test]
    fn ngx_sdk_stays_unset_in_direct_and_flatpak_launches() {
        for sandbox in [RendererSandbox::Direct, flatpak(DEFAULT_SDK_REF)] {
            let start = launch(&spec(sandbox), Path::new("/b/scratch")).unwrap();
            assert!(
                !start
                    .env
                    .iter()
                    .any(|(key, _)| key.to_string_lossy() == "RELINK_NGX_SDK"),
                "RELINK_NGX_SDK must stay unset in process env"
            );
            assert!(
                !start
                    .args
                    .iter()
                    .any(|arg| arg.to_string_lossy().contains("RELINK_NGX_SDK")),
                "RELINK_NGX_SDK must stay unset in sandbox args"
            );
        }
    }
}
