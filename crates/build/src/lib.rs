use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
mod win32 {
    use super::{Command, RunningChild};
    use std::io;
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::os::windows::process::{ChildExt, CommandExt};
    use std::ptr::null_mut;

    use std::time::{Duration, Instant};

    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: u32 = 1;

    #[repr(C)]
    struct JobBasicLimitInformation {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    struct JobExtendedLimitInformation {
        basic: JobBasicLimitInformation,
        io: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }
    #[repr(C)]
    struct JobBasicAccountingInformation {
        total_user_time: i64,
        total_kernel_time: i64,
        period_user_time: i64,
        period_kernel_time: i64,
        page_faults: u32,
        total_processes: u32,
        active_processes: u32,
        terminated_processes: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        // Allocate an anonymous Windows Job Object handle.
        fn CreateJobObjectW(attributes: *mut core::ffi::c_void, name: *const u16) -> RawHandle;
        // Configure Job Object limit flags (e.g. `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
        fn SetInformationJobObject(
            job: RawHandle,
            class: u32,
            info: *const core::ffi::c_void,
            len: u32,
        ) -> i32;
        // Bind a suspended child process handle into the Job Object before it can fork.
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        // Terminate every process currently assigned to the Job Object.
        fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
        // Query active/terminated process counts in the Job Object to confirm drain.
        fn QueryInformationJobObject(
            job: RawHandle,
            class: u32,
            info: *mut core::ffi::c_void,
            len: u32,
            returned: *mut u32,
        ) -> i32;
        // Resume the child's primary thread once it is bound to the Job Object.
        fn ResumeThread(thread: RawHandle) -> u32;
    }

    /// Spawn `command` suspended, assign it to a `KILL_ON_JOB_CLOSE` Windows Job
    /// Object, and resume the main thread so descendants cannot escape cleanup.
    pub fn spawn(mut command: Command) -> io::Result<RunningChild> {
        let handle = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let limits = JobExtendedLimitInformation {
            basic: JobBasicLimitInformation {
                per_process_user_time: 0,
                per_job_user_time: 0,
                limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                minimum_working_set_size: 0,
                maximum_working_set_size: 0,
                active_process_limit: 0,
                affinity: 0,
                priority_class: 0,
                scheduling_class: 0,
            },
            io: [0; 6],
            process_memory_limit: 0,
            job_memory_limit: 0,
            peak_process_memory_used: 0,
            peak_job_memory_used: 0,
        };
        let configured = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                (&limits as *const JobExtendedLimitInformation).cast(),
                size_of::<JobExtendedLimitInformation>() as u32,
            ) != 0
        };
        if !configured {
            return Err(io::Error::last_os_error());
        }

        // The primary thread cannot create descendants before assignment.
        command.creation_flags(CREATE_SUSPENDED);
        let mut child = command.spawn()?;
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        if unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } == u32::MAX {
            let error = io::Error::last_os_error();
            // Closing the assigned job terminates the still-suspended process.
            drop(job);
            let _ = child.wait();
            return Err(error);
        }
        Ok(RunningChild {
            child,
            job: Some(job),
            worker_drain: false,
        })
    }

    /// Terminate all processes in `job` and poll until `active_processes == 0`
    /// (up to 5 seconds) so staging files are not still held open on return.
    pub fn terminate_job(job: OwnedHandle) -> io::Result<()> {
        if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut info = JobBasicAccountingInformation {
                total_user_time: 0,
                total_kernel_time: 0,
                period_user_time: 0,
                period_kernel_time: 0,
                page_faults: 0,
                total_processes: 0,
                active_processes: 0,
                terminated_processes: 0,
            };
            let ok = unsafe {
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                    (&mut info as *mut JobBasicAccountingInformation).cast(),
                    size_of::<JobBasicAccountingInformation>() as u32,
                    null_mut(),
                )
            } != 0;
            if !ok {
                return Err(io::Error::last_os_error());
            }
            if info.active_processes == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Windows process job did not drain",
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Build-stage stamp tracking and generated C FFI header symbol auditing.
pub mod abi_and_stage;
/// Android ARM64 (`aarch64-linux-android24+`) ELF64 verification, game build orchestration, C10 receipts, and C11 retention.
#[cfg(any(unix, windows))]
pub mod android_relink_game;
/// Typed Android ARM64 (`aarch64-linux-android24+`) app-local `:compiler` build-toolchain preflight.
#[cfg(any(unix, windows))]
pub mod android_toolchain;
mod cache_key;
/// Memory-bounded worker planning for `nx2/build.py` and `nx2/make_game.py`.
pub mod job_budget;
/// macOS Apple Silicon (`arm64`) Mach-O verification, game build orchestration, C10 receipts, and C11 retention.
#[cfg(any(unix, windows))]
pub mod macos_relink_game;
/// Typed macOS Apple Silicon (`arm64`) build-toolchain preflight.
#[cfg(any(unix, windows))]
pub mod macos_toolchain;
/// Self-contained pinned build-tool downloads, SHA-256 verification, logged execution, and MSVC env capture.
pub mod pinned_tools;
/// Git-commit-SHA-pinned `RX_CPM` header provisioning (`Vulkan-Headers`, `SPIRV-Headers`, `VulkanMemoryAllocator`).
#[cfg(any(unix, windows))]
pub mod prepare_cpm;
#[cfg(target_os = "linux")]
pub mod provision;
#[cfg(target_os = "linux")]
mod relink_game;
pub mod relink_progress;
#[cfg(target_os = "linux")]
mod relink_renderer;
#[cfg(target_os = "linux")]
mod relink_so;
pub mod relink_source;
pub mod setup;
#[cfg(target_os = "linux")]
pub mod toolchain;
/// SHA-256-pinned Windows `x86_64` toolchain and PGO profile archive provisioner (`v0.7.9.2`).
#[cfg(any(unix, windows))]
pub mod windows_provision;
/// Windows `x86_64` PE32+ verification, renderer/game build orchestration, C10 receipts, and C11 retention.
#[cfg(any(unix, windows))]
pub mod windows_relink_game;
// Platform production build orchestrators sit alongside `relink_game` (Linux),
// `windows_relink_game` (Windows), `macos_relink_game` (macOS Apple Silicon),
// and `android_relink_game` (Android ARM64). All enforce R28/M10 (no bundled
// game data, keys, or host filesystem paths) and C10/C11 receipt/retention rules.
/// Typed Windows `x86_64` build-toolchain preflight.
#[cfg(any(unix, windows))]
pub mod windows_toolchain;
#[cfg(any(unix, windows))]
mod worker;
#[cfg(any(unix, windows))]
pub use android_relink_game::{
    build_android_relink_game, build_android_relink_game_with_progress,
    evict_android_relink_game_generation, lookup_verified_android_relink_game_generation,
    minimal_elf_aarch64_so_bytes, prune_android_relink_game_generations,
    publish_android_relink_game_generation, publish_keyed_android_relink_game_generation,
    read_android_relink_game_key_receipt, validate_android_elf_aarch64_so,
    verify_android_relink_game_generation, verify_keyed_android_relink_game_generation,
    AndroidGameArtifactRecord, AndroidGameBuildReport, AndroidGameBuildSpec, AndroidGameFileRecord,
    AndroidGameGenerationLock, AndroidGameKeyReceipt, AndroidGameKeyedRecord,
    AndroidGameRetentionError, AndroidGameRetentionPolicy, AndroidGameRetentionReport,
    AndroidGameRetentionRequest, ANDROID_DEFAULT_CPU_BASELINE, ANDROID_DEFAULT_KEEP_ROLLBACKS,
    ANDROID_DEFAULT_MAX_GAME_ROOT_BYTES, ANDROID_GAME_SO_NAME, ANDROID_IMAGE_BIN_NAME,
    ANDROID_OPTIONAL_SIDECAR_FILES, ANDROID_RELINK_GAME_ARTIFACT_ID, ANDROID_RELINK_VERSION,
};
#[cfg(target_os = "android")]
pub use android_relink_game::{
    ANDROID_DEFAULT_CPU_BASELINE as DEFAULT_CPU_BASELINE,
    ANDROID_DEFAULT_KEEP_ROLLBACKS as DEFAULT_KEEP_ROLLBACKS,
    ANDROID_DEFAULT_MAX_GAME_ROOT_BYTES as DEFAULT_MAX_GAME_ROOT_BYTES,
    ANDROID_RELINK_VERSION as RELINK_VERSION,
};
#[cfg(any(unix, windows))]
pub use android_toolchain::{
    parse_android_aarch64_api_level, probe_android_toolchain, AndroidCppDependency, AndroidTool,
    AndroidToolFailure, AndroidToolchainError, AndroidToolchainProblem, AndroidToolchainReport,
    AndroidToolchainSpec, ALLOWED_ANDROID_AARCH64_PREFIX, ANDROID_MIN_API_LEVEL,
    ANDROID_REQUIRED_PYTHON_MODULES, DEFAULT_ANDROID_REQUIRED_FREE_BYTES,
};
pub use cache_key::{
    compute_cache_key, compute_production_cache_key, staged_fixture, CacheKey, CacheKeyError,
    CacheKeyField, CacheKeyInputs, CompilerIdentity, CpuBaseline, FixtureFile, ProductionCacheKey,
    ProductionCacheKeyInputs, StagedFixture, TargetTriple, ARTIFACT_RECORD_FORMAT_VERSION,
    CACHE_KEY_SCHEMA_VERSION, COMPILER_OPTIONS, PRODUCTION_CACHE_KEY_SCHEMA_VERSION,
    PROJECT_RELINK_PIN_SHA,
};
#[cfg(any(unix, windows))]
pub use macos_relink_game::{
    build_macos_relink_game, build_macos_relink_game_with_progress,
    evict_macos_relink_game_generation, lookup_verified_macos_relink_game_generation,
    minimal_macho_arm64_bytes, prune_macos_relink_game_generations,
    publish_keyed_macos_relink_game_generation, publish_macos_relink_game_generation,
    read_macos_relink_game_key_receipt, validate_macos_macho_arm64,
    verify_keyed_macos_relink_game_generation, verify_macos_relink_game_generation,
    MacosGameArtifactRecord, MacosGameBuildReport, MacosGameBuildSpec, MacosGameFileRecord,
    MacosGameGenerationLock, MacosGameKeyReceipt, MacosGameKeyedRecord, MacosGameRetentionError,
    MacosGameRetentionPolicy, MacosGameRetentionReport, MacosGameRetentionRequest, MacosMachoRole,
    MACOS_DEFAULT_CPU_BASELINE, MACOS_DEFAULT_KEEP_ROLLBACKS, MACOS_DEFAULT_MAX_GAME_ROOT_BYTES,
    MACOS_GAME_DYLIB_NAME, MACOS_GAME_EXECUTABLE_NAME, MACOS_IMAGE_BIN_NAME,
    MACOS_OPTIONAL_SIDECAR_FILES, MACOS_RELINK_GAME_ARTIFACT_ID, MACOS_RELINK_VERSION,
};
#[cfg(target_os = "macos")]
pub use macos_relink_game::{
    MACOS_DEFAULT_CPU_BASELINE as DEFAULT_CPU_BASELINE,
    MACOS_DEFAULT_KEEP_ROLLBACKS as DEFAULT_KEEP_ROLLBACKS,
    MACOS_DEFAULT_MAX_GAME_ROOT_BYTES as DEFAULT_MAX_GAME_ROOT_BYTES,
    MACOS_RELINK_VERSION as RELINK_VERSION,
};
#[cfg(any(unix, windows))]
pub use macos_toolchain::{
    probe_macos_toolchain, AppleSiliconCheck, MacosCppDependency, MacosTool, MacosToolFailure,
    MacosToolchainError, MacosToolchainProbe, MacosToolchainProblem, MacosToolchainSpec,
    MacosToolchainStatus, ALLOWED_MACOS_ARM64_PREFIXES, DEFAULT_MACOS_REQUIRED_FREE_BYTES,
    MACOS_FFMPEG_LIBS, MACOS_REQUIRED_PYTHON_MODULES,
};
#[cfg(target_os = "linux")]
pub use relink_game::{
    build_relink_game, evict_relink_game_generation, lookup_verified_relink_game_generation,
    prune_relink_game_generations, publish_keyed_relink_game_generation,
    publish_relink_game_generation, read_relink_game_key_receipt,
    verify_keyed_relink_game_generation, verify_relink_game_generation, GameArtifactRecord,
    GameBuildSpec, GameFileRecord, GameGenerationLock, GameKeyReceipt, GameKeyedRecord,
    GameRetentionError, GameRetentionPolicy, GameRetentionReport, GameRetentionRequest,
    GameSandbox, DEFAULT_CPU_BASELINE, DEFAULT_KEEP_ROLLBACKS, DEFAULT_MAX_GAME_ROOT_BYTES,
    RELINK_GAME_ARTIFACT_ID,
};
#[cfg(target_os = "linux")]
pub use relink_renderer::{
    build_relink_renderer, verify_relink_renderer_generation, RendererBuildSpec, RendererRecord,
    RendererSandbox, DEFAULT_ALLOWED_NEEDED, DEFAULT_SDK_PATH, DEFAULT_SDK_REF,
    RELINK_RENDERER_ARTIFACT_ID, RELINK_VERSION,
};
#[cfg(target_os = "linux")]
pub use relink_so::{build_relink_so, verify_relink_so_generation};
#[cfg(any(unix, windows))]
pub use windows_provision::{
    provision_windows_relink_toolchain, WindowsProvisionError, WindowsProvisionOptions,
    WindowsProvisionReport, WindowsRelinkPart, WindowsToolchainLayout,
    WINDOWS_PROVISION_STAMP_NAME, WINDOWS_PROVISION_VERSION, WINDOWS_RELINK_PARTS,
};
#[cfg(any(unix, windows))]
pub use windows_relink_game::{
    build_windows_relink_game, build_windows_relink_game_with_progress,
    build_windows_relink_renderer, default_windows_compile_jobs,
    evict_windows_relink_game_generation, is_allowed_windows_sidecar,
    is_tolerated_windows_runtime_file, lookup_verified_windows_relink_game_generation,
    minimal_pe32_plus_x64_bytes, prune_windows_relink_game_generations,
    publish_keyed_windows_relink_game_generation, publish_windows_relink_game_generation,
    read_windows_relink_game_key_receipt, validate_windows_pe,
    verify_keyed_windows_relink_game_generation, verify_windows_relink_game_generation,
    verify_windows_relink_renderer_generation, WindowsGameArtifactRecord, WindowsGameBuildSpec,
    WindowsGameFileRecord, WindowsGameGenerationLock, WindowsGameKeyReceipt,
    WindowsGameKeyedRecord, WindowsGameRetentionError, WindowsGameRetentionPolicy,
    WindowsGameRetentionReport, WindowsGameRetentionRequest, WindowsPeRole,
    WindowsRendererBuildSpec, WindowsRendererRecord, WINDOWS_DEFAULT_CPU_BASELINE,
    WINDOWS_DEFAULT_KEEP_ROLLBACKS, WINDOWS_DEFAULT_MAX_GAME_ROOT_BYTES, WINDOWS_IMAGE_BIN_NAME,
    WINDOWS_OPTIONAL_SIDECAR_FILES, WINDOWS_RELINK_EXE_NAME, WINDOWS_RELINK_GAME_ARTIFACT_ID,
    WINDOWS_RELINK_RENDERER_ARTIFACT_ID, WINDOWS_RELINK_VERSION, WINDOWS_RELINK_VK_DLL_NAME,
};
#[cfg(all(
    any(unix, windows),
    not(any(target_os = "linux", target_os = "macos", target_os = "android"))
))]
pub use windows_relink_game::{
    WINDOWS_DEFAULT_CPU_BASELINE as DEFAULT_CPU_BASELINE,
    WINDOWS_DEFAULT_KEEP_ROLLBACKS as DEFAULT_KEEP_ROLLBACKS,
    WINDOWS_DEFAULT_MAX_GAME_ROOT_BYTES as DEFAULT_MAX_GAME_ROOT_BYTES,
    WINDOWS_RELINK_VERSION as RELINK_VERSION,
};
#[cfg(any(unix, windows))]
pub use windows_toolchain::{
    probe_windows_toolchain, WindowsCppDependency, WindowsTool, WindowsToolFailure,
    WindowsToolchainFailure, WindowsToolchainProblem, WindowsToolchainReport, WindowsToolchainSpec,
    ALLOWED_WINDOWS_X64_TARGETS, DEFAULT_WINDOWS_MIN_LLVM_MAJOR,
    DEFAULT_WINDOWS_REQUIRED_FREE_BYTES, WINDOWS_FFMPEG_LIBS, WINDOWS_OPTIONAL_PYTHON_MODULES,
    WINDOWS_REQUIRED_PYTHON_MODULES,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
const FIXTURE: &str = include_str!("../fixtures/synthetic.c");
const SNAPSHOT_FIXTURE: &str = include_str!("../fixtures/snapshot.c");
pub const SYNTHETIC_FIXTURE_ID: &str = "oot-build-probe.synthetic-c.v1";
pub const SNAPSHOT_FIXTURE_ID: &str = "oot-build-probe.snapshot-c.v1";
const MANIFEST_NAME: &str = "artifact.manifest";
const KEY_RECEIPT_NAME: &str = "artifact.key";
const MAX_KEY_RECEIPT_BYTES: usize = 256;
const MAX_MANIFEST_BYTES: usize = 256;
const MAX_EXECUTABLE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of published generation directories inspected by lookup.
///
/// The root is caller-owned and immutable while lookup runs.  This bound keeps
/// an accidentally shared or damaged root from turning a cache miss into an
/// unbounded directory walk.
pub const MAX_CACHE_LOOKUP_CANDIDATES: usize = 128;
const MAX_CACHE_LOOKUP_ENTRIES: usize = 1024;
#[cfg(not(windows))]
const EXPECTED_OUTPUT: &str = "synthetic-build-ok\n";
#[cfg(windows)]
const EXPECTED_OUTPUT: &str = "synthetic-build-ok\r\n";
#[cfg(not(windows))]
const SNAPSHOT_EXPECTED_OUTPUT: &str = "synthetic-snapshot-ok\n";
#[cfg(windows)]
const SNAPSHOT_EXPECTED_OUTPUT: &str = "synthetic-snapshot-ok\r\n";

#[derive(Debug)]
pub enum BuildError {
    Cancelled,
    Io(io::Error),
    CompilerLaunch(io::Error),
    CompilerOutput(io::Error),
    InvalidCompilerOutput(io::Error),
    ProbeLaunch(io::Error),
    CompilerFailed { status: Option<i32>, stderr: String },
    ProbeFailed { status: Option<i32>, stderr: String },
    DllWorkerLaunch(io::Error),
    DllWorkerFailed { status: Option<i32>, stderr: String },
    DllVerification(VerifyError),
    SharedLibraryWorkerLaunch(io::Error),
    SharedLibraryWorkerFailed { status: Option<i32>, stderr: String },
    SharedLibraryWorkerTimeout,
    SharedLibraryWorkerDrain(io::Error),
    SharedLibraryDiagnostics(io::Error),
    SharedLibraryVerification(VerifyError),
    GameWorkerFailed { status: Option<i32>, stderr: String },
    GameVerification(VerifyError),
    ExtractedCopyVerification(oot_copy::extract::ExtractError),
    CacheKey(CacheKeyError),
    UnexpectedOutput(String),
    Publication(io::Error),
    CacheLookup(CacheLookupError),
}

impl std::fmt::Display for BuildError {
    // Format a diagnostic describing build cancellation, worker failure, or verification error.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "build cancelled"),
            Self::Io(error) => write!(f, "build I/O failed: {error}"),
            Self::CompilerLaunch(error) => write!(f, "could not launch compiler: {error}"),
            Self::CompilerOutput(error) => write!(
                f,
                "compiler succeeded but the expected executable is unavailable: {error}"
            ),
            Self::InvalidCompilerOutput(error) => {
                write!(
                    f,
                    "compiler output is not a regular executable file: {error}"
                )
            }
            Self::ProbeLaunch(error) => write!(f, "could not launch compiled probe: {error}"),
            Self::CompilerFailed { status, stderr } => {
                write!(f, "compiler failed ({status:?}): {stderr}")
            }
            Self::ProbeFailed { status, stderr } => {
                write!(f, "synthetic executable failed ({status:?}): {stderr}")
            }
            Self::DllWorkerLaunch(error) => {
                write!(f, "could not launch ReLink DLL worker: {error}")
            }
            Self::DllWorkerFailed { status, stderr } => {
                write!(f, "ReLink DLL worker failed ({status:?}): {stderr}")
            }
            Self::DllVerification(error) => write!(f, "ReLink DLL verification failed: {error}"),
            Self::SharedLibraryWorkerLaunch(error) => {
                write!(f, "could not launch ReLink SO worker: {error}")
            }
            Self::SharedLibraryWorkerFailed { status, stderr } => {
                write!(f, "ReLink SO worker failed ({status:?}): {stderr}")
            }
            Self::SharedLibraryWorkerTimeout => {
                write!(f, "ReLink SO worker exceeded its time limit")
            }
            Self::SharedLibraryWorkerDrain(error) => {
                write!(f, "could not drain ReLink SO worker descendants: {error}")
            }
            Self::SharedLibraryDiagnostics(error) => write!(
                f,
                "could not collect bounded ReLink SO worker diagnostics: {error}"
            ),
            Self::SharedLibraryVerification(error) => {
                write!(f, "ReLink SO verification failed: {error}")
            }
            Self::GameWorkerFailed { status, stderr } => {
                write!(f, "ReLink game worker failed ({status:?}): {stderr}")
            }
            Self::GameVerification(error) => {
                write!(f, "ReLink game verification failed: {error}")
            }
            Self::ExtractedCopyVerification(error) => {
                write!(f, "extracted copy verification failed: {error}")
            }
            Self::CacheKey(error) => {
                write!(f, "production cache key failed: {error}")
            }
            Self::UnexpectedOutput(output) => write!(f, "unexpected probe output: {output:?}"),
            Self::Publication(error) => write!(f, "could not publish build generation: {error}"),
            Self::CacheLookup(error) => write!(f, "cache lookup failed: {error}"),
        }
    }
}

impl std::error::Error for BuildError {
    // Expose underlying I/O, lookup, copy, cache-key, or verification errors.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error)
            | Self::CompilerLaunch(error)
            | Self::CompilerOutput(error)
            | Self::InvalidCompilerOutput(error)
            | Self::ProbeLaunch(error)
            | Self::DllWorkerLaunch(error)
            | Self::SharedLibraryWorkerLaunch(error)
            | Self::SharedLibraryWorkerDrain(error)
            | Self::SharedLibraryDiagnostics(error)
            | Self::Publication(error) => Some(error),
            Self::CacheLookup(error) => Some(error),
            Self::ExtractedCopyVerification(error) => Some(error),
            Self::CacheKey(error) => Some(error),
            Self::GameVerification(error) => Some(error),
            _ => None,
        }
    }
}

/// A strictly parsed record for a successfully published synthetic executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactRecord {
    pub format_version: u32,
    pub fixture_id: String,
    pub executable_size: u64,
    pub sha256: String,
}

/// A verified synthetic ProjectReLink DLL; intentionally distinct from the
/// executable `ArtifactRecord` v1 format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DllArtifactRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub dll_size: u64,
    pub sha256: String,
}

/// Verified emitted ProjectReLink synthetic Linux shared library.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedLibraryArtifactRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub library_size: u64,
    pub sha256: String,
}

/// Failure while validating a generation's bounded artifact record and executable.
#[derive(Debug)]
pub enum VerifyError {
    Io(io::Error),
    MetadataTooLarge,
    MalformedMetadata(&'static str),
    FixtureMismatch,
    SizeMismatch {
        expected: u64,
        actual: u64,
    },
    DigestMismatch,
    KeyReceiptMissing,
    KeyMismatch,
    MalformedKeyReceipt(&'static str),
    KeyManifestMismatch,
    UnexpectedEntries,
    InvalidDllManifest(&'static str),
    UnexpectedSharedLibraryEntries,
    InvalidSharedLibraryManifest(&'static str),
    #[cfg(target_os = "linux")]
    InvalidSharedLibrary(&'static str),
    UnexpectedGameEntries,
    InvalidGameManifest(&'static str),
    #[cfg(target_os = "linux")]
    InvalidGameExecutable(&'static str),
    InvalidWindowsPe(&'static str),
    InvalidMacosMachO(&'static str),
    InvalidAndroidElf(String),
}

/// Failure while enumerating the trusted build root for a cache lookup.
#[derive(Debug)]
pub enum CacheLookupError {
    Io(io::Error),
    CandidateLimitExceeded,
    EntryLimitExceeded,
}

impl std::fmt::Display for CacheLookupError {
    // Format a diagnostic for cache-root enumeration or candidate-cap failures.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "cache lookup I/O failed: {error}"),
            Self::CandidateLimitExceeded => {
                write!(f, "cache lookup candidate count exceeds the size limit")
            }
            Self::EntryLimitExceeded => {
                f.write_str("cache lookup directory contains too many entries")
            }
        }
    }
}

impl std::error::Error for CacheLookupError {
    // Expose underlying I/O errors encountered while scanning the build root.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::CandidateLimitExceeded | Self::EntryLimitExceeded => None,
        }
    }
}

impl From<io::Error> for CacheLookupError {
    // Wrap directory-read or canonicalization I/O errors in `CacheLookupError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for VerifyError {
    // Format a diagnostic for manifest, size, digest, key-receipt, or ELF verification failures.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "artifact verification I/O failed: {error}"),
            Self::MetadataTooLarge => write!(f, "artifact metadata exceeds the size limit"),
            Self::MalformedMetadata(reason) => write!(f, "malformed artifact metadata: {reason}"),
            Self::FixtureMismatch => write!(f, "artifact fixture identifier does not match"),
            Self::SizeMismatch { expected, actual } => {
                write!(
                    f,
                    "artifact size mismatch: expected {expected}, got {actual}"
                )
            }
            Self::DigestMismatch => write!(f, "artifact SHA-256 does not match metadata"),
            Self::KeyReceiptMissing => write!(f, "key receipt is missing"),
            Self::KeyMismatch => write!(f, "generation cache key does not match"),
            Self::MalformedKeyReceipt(reason) => write!(f, "malformed key receipt: {reason}"),
            Self::KeyManifestMismatch => {
                write!(f, "key receipt does not bind this artifact manifest")
            }
            Self::UnexpectedEntries => write!(f, "DLL generation contains unexpected files"),
            Self::InvalidDllManifest(reason) => write!(f, "invalid DLL manifest: {reason}"),
            Self::UnexpectedSharedLibraryEntries => {
                write!(f, "shared-library generation contains unexpected files")
            }
            Self::InvalidSharedLibraryManifest(reason) => {
                write!(f, "invalid shared-library manifest: {reason}")
            }
            #[cfg(target_os = "linux")]
            Self::InvalidSharedLibrary(reason) => {
                write!(f, "invalid Linux shared library: {reason}")
            }
            Self::UnexpectedGameEntries => {
                write!(f, "game generation contains unexpected entries")
            }
            Self::InvalidGameManifest(reason) => {
                write!(f, "invalid game manifest: {reason}")
            }
            #[cfg(target_os = "linux")]
            Self::InvalidGameExecutable(reason) => {
                write!(f, "invalid Linux game executable: {reason}")
            }
            Self::InvalidWindowsPe(reason) => {
                write!(f, "invalid Windows PE binary: {reason}")
            }
            Self::InvalidMacosMachO(reason) => {
                write!(f, "invalid macOS Mach-O arm64 binary: {reason}")
            }
            Self::InvalidAndroidElf(reason) => {
                write!(f, "invalid Android ELF64 aarch64 binary: {reason}")
            }
        }
    }
}

/// Verify the selected trusted, immutable generation for exactly `expected_key`.
/// The receipt must match the digest of the bounded manifest verified
/// against the executable.
pub fn verify_keyed_generation(
    generation: &Path,
    expected_key: CacheKey,
) -> Result<ArtifactRecord, VerifyError> {
    let (record, verified_manifest_digest) = verify_generation_inner(generation)?;
    let receipt = open_regular_file(&generation.join(KEY_RECEIPT_NAME)).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            VerifyError::KeyReceiptMissing
        } else {
            VerifyError::Io(error)
        }
    })?;
    let metadata = receipt.metadata()?;
    if metadata.len() > MAX_KEY_RECEIPT_BYTES as u64 {
        return Err(VerifyError::MalformedKeyReceipt(
            "receipt exceeds the size limit",
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    receipt
        .take((MAX_KEY_RECEIPT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let (key, manifest_digest) = parse_key_receipt(&bytes)?;
    if key != expected_key {
        return Err(VerifyError::KeyMismatch);
    }
    if encode_hex(&verified_manifest_digest) != manifest_digest {
        return Err(VerifyError::KeyManifestMismatch);
    }
    Ok(record)
}

/// Find the first verified generation for `expected_key` in a trusted build
/// root.
///
/// The root must be a private, caller-owned directory that is not modified
/// concurrently.  Lookup examines only direct regular directories whose names
/// start with `generation-`; private `staging-*` directories and all other
/// entries are ignored.  Candidate names are sorted lexicographically, making
/// selection deterministic when more than one generation verifies. The returned
/// path is rooted in the canonical build directory, as in staged publication.
/// Invalid
/// or nonmatching generations are treated as misses and never returned.  This
/// function only reads the root: publication and eviction remain the
/// responsibility of their existing callers.
pub fn lookup_verified_generation(
    build_root: &Path,
    expected_key: CacheKey,
) -> Result<Option<PathBuf>, CacheLookupError> {
    let root = match build_root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut candidates = Vec::new();
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        if index == MAX_CACHE_LOOKUP_ENTRIES {
            return Err(CacheLookupError::EntryLimitExceeded);
        }
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(b"generation-") || !entry.file_type()?.is_dir() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;

            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
        }
        if candidates.len() == MAX_CACHE_LOOKUP_CANDIDATES {
            return Err(CacheLookupError::CandidateLimitExceeded);
        }
        candidates.push((name, entry.path()));
    }
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    for (_, candidate) in candidates {
        if verify_keyed_generation(&candidate, expected_key).is_ok() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

// Parse and validate a 3-line synthetic `artifact.key` receipt under `MAX_KEY_RECEIPT_BYTES`.
fn parse_key_receipt(bytes: &[u8]) -> Result<(CacheKey, String), VerifyError> {
    if !bytes.ends_with(b"\n") {
        return Err(VerifyError::MalformedKeyReceipt("missing final newline"));
    }
    if bytes.len() > MAX_KEY_RECEIPT_BYTES {
        return Err(VerifyError::MalformedKeyReceipt(
            "receipt exceeds the size limit",
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| VerifyError::MalformedKeyReceipt("receipt is not UTF-8"))?;
    let mut lines = text.split_terminator('\n');
    if lines.next() != Some("format_version=1") {
        return Err(VerifyError::MalformedKeyReceipt("unsupported version"));
    }
    let key = lines
        .next()
        .and_then(|line| line.strip_prefix("cache_key="))
        .ok_or(VerifyError::MalformedKeyReceipt("missing key"))?;
    let manifest = lines
        .next()
        .and_then(|line| line.strip_prefix("manifest_sha256="))
        .ok_or(VerifyError::MalformedKeyReceipt("missing manifest digest"))?;
    if lines.next().is_some() || !valid_hex(key, 64) || !valid_hex(manifest, 64) {
        return Err(VerifyError::MalformedKeyReceipt("invalid fields"));
    }
    let key_bytes = decode_hex_32(key).ok_or(VerifyError::MalformedKeyReceipt("invalid fields"))?;
    Ok((CacheKey::from_bytes(key_bytes), manifest.to_owned()))
}
/// Decode 64 lowercase hexadecimal characters into a 32-byte digest, or `None` if invalid.
pub(crate) fn decode_hex_32(value: &str) -> Option<[u8; 32]> {
    if !valid_hex(value, 64) {
        return None;
    }
    let mut bytes = [0u8; 32];
    let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
    debug_assert!(remainder.is_empty());
    for (index, pair) in pairs.iter().enumerate() {
        bytes[index] = (hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?;
    }
    Some(bytes)
}
/// Return true if `value` has exact length `len` and contains only lowercase hex digits.
pub(crate) fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
// Decode a single lowercase hexadecimal ASCII byte into `0..16`.
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

impl std::error::Error for VerifyError {
    // Expose underlying I/O errors during artifact verification.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for VerifyError {
    // Wrap I/O errors in `VerifyError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Verify a published generation using its strict, bounded metadata record.
///
/// The verifier accepts format version 1 and both bundled fixture identifiers.
/// It expects regular manifest and executable files in a trusted directory
/// without concurrent changes. The verifier caps metadata at 256 bytes and
/// executable hashing at 64 MiB.
pub fn verify_generation(generation: &Path) -> Result<ArtifactRecord, VerifyError> {
    verify_generation_inner(generation).map(|(record, _)| record)
}

// Read and verify `<generation>/artifact.manifest` and the compiled probe binary,
// returning the parsed `ArtifactRecord` and the raw manifest SHA-256 digest.
fn verify_generation_inner(generation: &Path) -> Result<(ArtifactRecord, [u8; 32]), VerifyError> {
    let manifest = open_regular_file(&generation.join(MANIFEST_NAME))?;
    let metadata = manifest.metadata()?;
    if metadata.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    manifest
        .take((MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::MetadataTooLarge);
    }
    let record = parse_manifest(&bytes)?;
    if record.fixture_id != SYNTHETIC_FIXTURE_ID && record.fixture_id != SNAPSHOT_FIXTURE_ID {
        return Err(VerifyError::FixtureMismatch);
    }

    let file = open_regular_file(&generation.join(binary_name()))?;
    let actual_size = file.metadata()?.len();
    if actual_size > MAX_EXECUTABLE_BYTES {
        return Err(VerifyError::MalformedMetadata(
            "executable exceeds the verification limit",
        ));
    }
    if record.executable_size != actual_size {
        return Err(VerifyError::SizeMismatch {
            expected: record.executable_size,
            actual: actual_size,
        });
    }
    let (read_size, digest) = hash_bounded(file)?;
    if read_size != record.executable_size {
        return Err(VerifyError::SizeMismatch {
            expected: record.executable_size,
            actual: read_size,
        });
    }
    if encode_hex(&digest) != record.sha256 {
        return Err(VerifyError::DigestMismatch);
    }
    Ok((record, Sha256::digest(bytes).into()))
}

impl From<io::Error> for BuildError {
    // Wrap generic filesystem or process I/O errors in `BuildError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Configuration for the bundled, synthetic C build probe.
///
/// Use a trusted compiler and a trusted, private output root. The compiler is
/// invoked directly with fixed arguments in staging. It inherits the caller's
/// environment and can run other tools.
#[derive(Debug, Clone)]
pub struct BuildConfig {
    pub compiler: PathBuf,
    pub output_root: PathBuf,
}

/// Compile and execute the bundled fixture, then atomically publish a new generation.
///
/// On Windows, cancellation terminates and drains a Job Object containing the
/// compiler or synthetic executable and every descendant. Other platforms
/// retain direct-child cancellation behavior.
pub fn build_synthetic<F>(config: &BuildConfig, mut cancelled: F) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    build(config, None, None, &mut cancelled)
}

/// Build a synthetic ProjectReLink DLL through the U04 private staging path.
/// `repository` must be the trusted checkout containing the pinned probe.
/// The worker output is verified as a DLL artifact (separate from the v1
/// executable manifest) before the existing same-volume generation rename.
#[cfg(windows)]
pub fn build_relink_dll<F>(
    config: &BuildConfig,
    repository: &Path,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    check_cancelled(&mut cancelled)?;
    if !config.compiler.is_absolute() || !repository.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "compiler and repository must be absolute paths",
        )
        .into());
    }
    fs::create_dir_all(&config.output_root)?;
    let root = config.output_root.canonicalize()?;
    cleanup_stale_staging_dirs(&root)?;
    let repository = repository.canonicalize()?;
    let worker = repository.join("tools/probes/shared-library/run-windows.ps1");
    let (staging, generation) = create_staging_dir(&root)?;
    let outcome = (|| {
        let stdout_path = staging.path().join("dll-worker-stdout");
        let stderr_path = staging.path().join("dll-worker-stderr");
        let stdout = fs::File::create(&stdout_path)?;
        let stderr = fs::File::create(&stderr_path)?;
        let powershell =
            std::env::var_os("OOT_BUILD_POWERSHELL").unwrap_or_else(|| "pwsh.exe".into());
        let worker_path = powershell_compatible_path(&worker)?;
        let staging_path = powershell_compatible_path(staging.path())?;
        let compiler_path = powershell_compatible_path(&config.compiler)?;
        let mut command = Command::new(powershell);
        command
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(worker_path)
            .arg("-Emitter")
            .arg("relink")
            .arg("-StagingPath")
            .arg(staging_path)
            .arg("-ClangPath")
            .arg(compiler_path)
            .current_dir(&repository)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        let mut child = spawn_contained(command).map_err(BuildError::DllWorkerLaunch)?;
        let status = wait_cancellable(&mut child, &mut cancelled)?;
        let worker_out = fs::read_to_string(&stdout_path)?;
        let worker_err = fs::read_to_string(&stderr_path)?;
        fs::remove_file(stdout_path)?;
        fs::remove_file(stderr_path)?;
        if !status.success() {
            return Err(BuildError::DllWorkerFailed {
                status: status.code(),
                stderr: format!("{worker_out}{worker_err}"),
            });
        }
        verify_relink_dll_generation(staging.path()).map_err(BuildError::DllVerification)?;
        check_cancelled(&mut cancelled)?;
        fs::rename(staging.path(), &generation).map_err(BuildError::Publication)?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome.map(|()| generation)
}

// Convert Windows `\\?\` extended-length paths into regular drive/UNC paths for
// PowerShell (`pwsh.exe`), rejecting raw volume-GUID paths.
#[cfg(windows)]
fn powershell_compatible_path(path: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let wide = path.as_os_str().encode_wide().collect::<Vec<_>>();
    let extended_prefix = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    if wide.starts_with(&extended_prefix) {
        let unc_prefix = [
            b'\\' as u16,
            b'\\' as u16,
            b'?' as u16,
            b'\\' as u16,
            b'U' as u16,
            b'N' as u16,
            b'C' as u16,
            b'\\' as u16,
        ];
        if wide.starts_with(&unc_prefix) {
            let mut normal_unc = vec![b'\\' as u16, b'\\' as u16];
            normal_unc.extend_from_slice(&wide[unc_prefix.len()..]);
            return Ok(PathBuf::from(std::ffi::OsString::from_wide(&normal_unc)));
        }
        let drive_path = wide.get(4..7).is_some_and(|tail| {
            ((b'A' as u16..=b'Z' as u16).contains(&tail[0])
                || (b'a' as u16..=b'z' as u16).contains(&tail[0]))
                && tail[1] == b':' as u16
                && tail[2] == b'\\' as u16
        });
        if drive_path {
            return Ok(PathBuf::from(std::ffi::OsString::from_wide(
                &wide[extended_prefix.len()..],
            )));
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PowerShell DLL worker supports local drive and UNC paths only",
        ));
    }
    Ok(path.to_path_buf())
}

#[cfg(all(test, windows))]
mod powershell_path_tests {
    use super::powershell_compatible_path;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    #[test]
    fn extended_unc_and_non_unicode_paths_keep_windows_semantics() {
        let unc = PathBuf::from(r"\\?\UNC\server\share\repo");
        assert_eq!(
            powershell_compatible_path(&unc).unwrap(),
            PathBuf::from(r"\\server\share\repo")
        );

        let mut wide = r"\\?\C:\repo\".encode_utf16().collect::<Vec<_>>();
        wide.push(0xd800);
        let path = PathBuf::from(OsString::from_wide(&wide));
        let converted = powershell_compatible_path(&path).unwrap();
        let expected = PathBuf::from(OsString::from_wide(&wide[4..]));
        assert_eq!(converted, expected);
        let volume = PathBuf::from(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\repo");
        assert_eq!(
            powershell_compatible_path(&volume).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
}

/// Verify a ProjectReLink synthetic DLL generation and its distinct bounded
/// manifest. The directory must be trusted and immutable during verification.
pub fn verify_relink_dll_generation(generation: &Path) -> Result<DllArtifactRecord, VerifyError> {
    let mut names = fs::read_dir(generation)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    if names
        != [
            std::ffi::OsString::from("artifact.manifest"),
            std::ffi::OsString::from("oot-bridge.dll"),
        ]
    {
        return Err(VerifyError::UnexpectedEntries);
    }
    let metadata_file = open_regular_file(&generation.join("artifact.manifest"))?;
    let metadata = metadata_file.metadata()?;
    if metadata.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    metadata_file
        .take((MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::MetadataTooLarge);
    }
    if !bytes.ends_with(b"\n") {
        return Err(VerifyError::InvalidDllManifest("missing final newline"));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| VerifyError::InvalidDllManifest("manifest is not UTF-8"))?;
    let lines = text.split_terminator('\n').collect::<Vec<_>>();
    if lines.len() != 4
        || lines[0] != "format_version=1"
        || lines[1] != "artifact_id=oot-build-probe.relink-dll.v1"
    {
        return Err(VerifyError::InvalidDllManifest(
            "manifest fields are invalid",
        ));
    }
    let size = lines[2]
        .strip_prefix("dll_size=")
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or(VerifyError::InvalidDllManifest("manifest size is invalid"))?;
    let expected = lines[3]
        .strip_prefix("sha256=")
        .ok_or(VerifyError::InvalidDllManifest(
            "manifest digest is missing",
        ))?;
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(VerifyError::InvalidDllManifest(
            "manifest digest is invalid",
        ));
    }
    let dll = open_regular_file(&generation.join("oot-bridge.dll"))?;
    let (actual_size, digest) = hash_bounded(dll)?;
    if actual_size != size {
        return Err(VerifyError::SizeMismatch {
            expected: size,
            actual: actual_size,
        });
    }
    if encode_hex(&digest) != expected {
        return Err(VerifyError::DigestMismatch);
    }
    Ok(DllArtifactRecord {
        format_version: 1,
        artifact_id: "oot-build-probe.relink-dll.v1".to_owned(),
        dll_size: actual_size,
        sha256: expected.to_owned(),
    })
}

/// Verify an immutable Linux synthetic shared-library generation (`oot-bridge.so`
/// + `artifact.manifest`), checking ELF64 x86-64 shared-object headers, size, and SHA-256.
#[cfg(target_os = "linux")]
pub(crate) fn verify_relink_so_generation_inner(
    generation: &Path,
) -> Result<SharedLibraryArtifactRecord, VerifyError> {
    let mut names = Vec::with_capacity(2);
    for entry in fs::read_dir(generation)? {
        if names.len() == 2 {
            return Err(VerifyError::UnexpectedSharedLibraryEntries);
        }
        names.push(entry?.file_name());
    }
    names.sort();
    if names
        != [
            std::ffi::OsString::from("artifact.manifest"),
            std::ffi::OsString::from("oot-bridge.so"),
        ]
    {
        return Err(VerifyError::UnexpectedSharedLibraryEntries);
    }
    let metadata_file = open_regular_file(&generation.join("artifact.manifest"))?;
    let metadata = metadata_file.metadata()?;
    if metadata.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    metadata_file
        .take((MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::MetadataTooLarge);
    }
    if !bytes.ends_with(b"\n") {
        return Err(VerifyError::InvalidSharedLibraryManifest(
            "missing final newline",
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| VerifyError::InvalidSharedLibraryManifest("manifest is not UTF-8"))?;
    let lines = text.split_terminator('\n').collect::<Vec<_>>();
    if lines.len() != 4
        || lines[0] != "format_version=1"
        || lines[1] != "artifact_id=oot-build-probe.relink-so.v1"
    {
        return Err(VerifyError::InvalidSharedLibraryManifest(
            "manifest fields are invalid",
        ));
    }
    let size = lines[2]
        .strip_prefix("library_size=")
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or(VerifyError::InvalidSharedLibraryManifest(
            "manifest size is invalid",
        ))?;
    let expected =
        lines[3]
            .strip_prefix("sha256=")
            .ok_or(VerifyError::InvalidSharedLibraryManifest(
                "manifest digest is missing",
            ))?;
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(VerifyError::InvalidSharedLibraryManifest(
            "manifest digest is invalid",
        ));
    }
    validate_linux_shared_object(&generation.join("oot-bridge.so"))?;
    let library = open_regular_file(&generation.join("oot-bridge.so"))?;
    let (actual_size, digest) = hash_bounded(library)?;
    if actual_size != size {
        return Err(VerifyError::SizeMismatch {
            expected: size,
            actual: actual_size,
        });
    }
    if encode_hex(&digest) != expected {
        return Err(VerifyError::DigestMismatch);
    }
    Ok(SharedLibraryArtifactRecord {
        format_version: 1,
        artifact_id: "oot-build-probe.relink-so.v1".to_owned(),
        library_size: actual_size,
        sha256: expected.to_owned(),
    })
}

// Validate that `path` is a Linux ELF64 x86-64 shared object without an interpreter.
#[cfg(target_os = "linux")]
fn validate_linux_shared_object(path: &Path) -> Result<(), VerifyError> {
    validate_linux_elf(path, ElfRole::SharedObject)
}

/// What a verified ELF file is for. A shared object names no interpreter; a
/// PIE executable must name one.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElfRole {
    SharedObject,
    PieExecutable,
}

#[cfg(target_os = "linux")]
impl ElfRole {
    // Map an ELF validation failure message to the role-specific `VerifyError` variant.
    fn invalid(self, reason: &'static str) -> VerifyError {
        match self {
            Self::SharedObject => VerifyError::InvalidSharedLibrary(reason),
            Self::PieExecutable => VerifyError::InvalidGameExecutable(reason),
        }
    }
}

/// Validate ELF64 little-endian x86-64 `ET_DYN` headers and bounded program headers
/// for `role` (`PT_LOAD`, `PT_DYNAMIC`, and `PT_INTERP` absent for SO / required for PIE).
#[cfg(target_os = "linux")]
pub(crate) fn validate_linux_elf(path: &Path, role: ElfRole) -> Result<(), VerifyError> {
    use std::io::Seek;

    const ELF_HEADER_SIZE: usize = 64;
    const ELF_PROGRAM_HEADER_SIZE: u16 = 56;
    const MAX_PROGRAM_HEADERS: u16 = 128;
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    const PT_INTERP: u32 = 3;

    let mut file = open_regular_file(path)?;
    let file_size = file.metadata()?.len();
    let mut header = [0_u8; ELF_HEADER_SIZE];
    file.read_exact(&mut header)?;
    if &header[..4] != b"\x7fELF" {
        return Err(role.invalid("ELF magic is missing"));
    }
    if header[4] != 2 || header[5] != 1 || header[6] != 1 {
        return Err(role.invalid("expected 64-bit little-endian ELF"));
    }
    if u16::from_le_bytes([header[16], header[17]]) != 3
        || u16::from_le_bytes([header[18], header[19]]) != 62
        || u32::from_le_bytes([header[20], header[21], header[22], header[23]]) != 1
    {
        return Err(role.invalid("expected x86-64 shared-object identity"));
    }
    if u16::from_le_bytes([header[52], header[53]]) as usize != ELF_HEADER_SIZE {
        return Err(role.invalid("ELF header size is incomplete"));
    }
    let program_header_size = u16::from_le_bytes([header[54], header[55]]);
    let program_header_count = u16::from_le_bytes([header[56], header[57]]);
    let program_header_offset = u64::from_le_bytes([
        header[32], header[33], header[34], header[35], header[36], header[37], header[38],
        header[39],
    ]);
    if program_header_size != ELF_PROGRAM_HEADER_SIZE
        || program_header_count == 0
        || program_header_count > MAX_PROGRAM_HEADERS
        || program_header_offset < ELF_HEADER_SIZE as u64
    {
        return Err(role.invalid("program-header table shape is invalid"));
    }
    let table_bytes = u64::from(program_header_size)
        .checked_mul(u64::from(program_header_count))
        .ok_or(role.invalid("program-header table size overflow"))?;
    let table_end = program_header_offset
        .checked_add(table_bytes)
        .ok_or(role.invalid("program-header table extent overflow"))?;
    if table_end > file_size {
        return Err(role.invalid("program-header table is truncated"));
    }
    file.seek(std::io::SeekFrom::Start(program_header_offset))?;
    let mut table = vec![0_u8; table_bytes as usize];
    file.read_exact(&mut table)?;
    let mut has_load = false;
    let mut has_dynamic = false;
    let mut has_interp = false;
    for program_header in table.as_chunks::<56>().0 {
        let kind = u32::from_le_bytes([
            program_header[0],
            program_header[1],
            program_header[2],
            program_header[3],
        ]);
        let file_offset = u64::from_le_bytes(
            program_header[8..16]
                .try_into()
                .map_err(|_| role.invalid("program-header file offset is truncated"))?,
        );
        let segment_file_size = u64::from_le_bytes(
            program_header[32..40]
                .try_into()
                .map_err(|_| role.invalid("program-header file size is truncated"))?,
        );
        let segment_memory_size = u64::from_le_bytes(
            program_header[40..48]
                .try_into()
                .map_err(|_| role.invalid("program-header memory size is truncated"))?,
        );
        let segment_end = file_offset
            .checked_add(segment_file_size)
            .ok_or(role.invalid("program segment extent overflow"))?;
        if kind != 0 && segment_end > file_size {
            return Err(role.invalid("program segment extent is truncated"));
        }
        match kind {
            PT_LOAD => {
                if segment_memory_size < segment_file_size {
                    return Err(
                        role.invalid("load segment memory extent is smaller than file extent")
                    );
                }
                has_load = true;
            }
            PT_DYNAMIC => has_dynamic = true,
            PT_INTERP => {
                if role == ElfRole::SharedObject {
                    return Err(
                        role.invalid("executable interpreter segment is not a shared library")
                    );
                }
                has_interp = true;
            }
            _ => {}
        }
    }
    if !has_load || !has_dynamic {
        return Err(role.invalid("shared-object load or dynamic segment is missing"));
    }
    if role == ElfRole::PieExecutable && !has_interp {
        return Err(role.invalid("executable interpreter segment is missing"));
    }
    Ok(())
}

/// Reuse an existing verified keyed generation if present, or build and publish
/// a new keyed plain synthetic generation. `compiler` and `target` are caller
/// assertions about the trusted compiler/configuration; this function neither
/// attests them nor constrains inherited environment.
///
/// Stale `staging-*` directories in `output_root` are cleaned before lookup,
/// corrupt or nonmatching generations are skipped so a fresh build recovers
/// cleanly, and build failures or cancellations preserve existing generations.
pub fn build_synthetic_keyed<F>(
    config: &BuildConfig,
    target: &TargetTriple,
    compiler: &CompilerIdentity,
    abi_version: u32,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    let key = key_for_fixture(None, target, compiler, abi_version)?;
    build(config, None, Some(key), &mut cancelled)
}

/// Compile and execute the native fixture against an owned, validated synthetic
/// acceptance snapshot, then publish a new generation.
///
/// The snapshot's manifest and payload bytes are staged under fixed fixture
/// paths. The compiled fixture reads and checks every byte and requires EOF
/// before it prints success. This remains synthetic validation only.
pub fn build_synthetic_snapshot<F>(
    config: &BuildConfig,
    snapshot: &oot_copy::synthetic::OwnedSyntheticAcceptance,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    build(config, Some(snapshot), None, &mut cancelled)
}

/// Snapshot counterpart to `build_synthetic_keyed`: reuses an existing verified
/// keyed generation or builds and publishes a new one, cleaning stale staging
/// directories and recovering from corrupt candidates. Caller-supplied compiler
/// facts remain assertions and are not programmatically attested.
pub fn build_synthetic_snapshot_keyed<F>(
    config: &BuildConfig,
    snapshot: &oot_copy::synthetic::OwnedSyntheticAcceptance,
    target: &TargetTriple,
    compiler: &CompilerIdentity,
    abi_version: u32,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    let key = key_for_fixture(Some(snapshot), target, compiler, abi_version)?;
    build(config, Some(snapshot), Some(key), &mut cancelled)
}

// Compute the base-neutral `CacheKey` covering staged fixture files, target, compiler, and ABI.
fn key_for_fixture(
    snapshot: Option<&oot_copy::synthetic::OwnedSyntheticAcceptance>,
    target: &TargetTriple,
    compiler: &CompilerIdentity,
    abi_version: u32,
) -> Result<CacheKey, BuildError> {
    let staged = staged_fixture(snapshot);
    compute_cache_key(&CacheKeyInputs {
        fixture_id: staged.fixture_id,
        files: &staged.files,
        target,
        compiler,
        options: COMPILER_OPTIONS,
        abi_version,
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error).into())
}

// Shared synthetic build orchestrator: cleans stale staging dirs, optionally hits
// verified cache for `key`, builds in private staging, and atomically publishes.
fn build<F>(
    config: &BuildConfig,
    snapshot: Option<&oot_copy::synthetic::OwnedSyntheticAcceptance>,
    key: Option<CacheKey>,
    cancelled: &mut F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    check_cancelled(cancelled)?;
    if !config.compiler.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "compiler must be an explicit absolute path",
        )
        .into());
    }
    fs::create_dir_all(&config.output_root)?;
    let root = config.output_root.canonicalize()?;
    cleanup_stale_staging_dirs(&root)?;
    if let Some(key) = key {
        if let Some(existing) =
            lookup_verified_generation(&root, key).map_err(BuildError::CacheLookup)?
        {
            check_cancelled(cancelled)?;
            return Ok(existing);
        }
    }
    check_cancelled(cancelled)?;
    let (staging, generation) = create_staging_dir(&root)?;
    let outcome = build_in_staging(config, staging.path(), snapshot, key, cancelled)
        .and_then(|()| check_cancelled(cancelled))
        .and_then(|()| fs::rename(staging.path(), &generation).map_err(BuildError::Publication));
    if outcome.is_err() {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome.map(|()| generation)
}

// Stage fixture sources, compile with fixed options, execute the probe to verify
// exact stdout, and write `artifact.manifest` (plus `artifact.key` when keyed).
fn build_in_staging<F>(
    config: &BuildConfig,
    staging: &Path,
    snapshot: Option<&oot_copy::synthetic::OwnedSyntheticAcceptance>,
    key: Option<CacheKey>,
    cancelled: &mut F,
) -> Result<(), BuildError>
where
    F: FnMut() -> bool,
{
    // The cache key covers this exact file set; see `staged_fixture`.
    let staged = staged_fixture(snapshot);
    let (source, fixture_id) = (staged.source_name, staged.fixture_id);
    let expected_output = match snapshot {
        Some(_) => SNAPSHOT_EXPECTED_OUTPUT,
        None => EXPECTED_OUTPUT,
    };
    let executable = staging.join(binary_name());
    for file in &staged.files {
        let mut path = staging.to_path_buf();
        let mut segments = file.name.split('/').peekable();
        while let Some(segment) = segments.next() {
            path.push(segment);
            if segments.peek().is_some() && !path.is_dir() {
                fs::create_dir(&path)?;
            }
        }
        fs::write(&path, file.bytes)?;
    }
    check_cancelled(cancelled)?;

    let stderr_path = staging.join(format!("compiler-stderr-{}", next_id()));
    let stderr = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stderr_path)?;
    let mut command = Command::new(&config.compiler);
    command
        .current_dir(staging)
        .args(COMPILER_OPTIONS)
        .arg(source)
        .arg("-o")
        .arg(binary_name())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr));
    let mut child = spawn_contained(command).map_err(BuildError::CompilerLaunch)?;
    let status = wait_cancellable(&mut child, cancelled)?;
    if !status.success() {
        return Err(BuildError::CompilerFailed {
            status: status.code(),
            stderr: String::from_utf8_lossy(&fs::read(&stderr_path)?).into_owned(),
        });
    }
    fs::remove_file(stderr_path)?;

    check_cancelled(cancelled)?;
    let executable_metadata = match fs::symlink_metadata(&executable) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(BuildError::CompilerOutput(error))
        }
        Err(error) => return Err(BuildError::Io(error)),
    };
    require_regular_file(&executable_metadata).map_err(BuildError::InvalidCompilerOutput)?;
    let run = run_probe(&executable, staging, cancelled)?;
    if !run.status.success() {
        return Err(BuildError::ProbeFailed {
            status: run.status.code(),
            stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
        });
    }
    let output = String::from_utf8_lossy(&run.stdout).into_owned();
    if output != expected_output {
        return Err(BuildError::UnexpectedOutput(output));
    }
    let manifest_digest = write_manifest(staging, &executable, fixture_id)?;
    if let Some(key) = key {
        write_key_receipt(staging, key, &manifest_digest)?;
    }
    Ok(())
}

// Exclusively write `artifact.key` binding `key` to the verified manifest SHA-256.
fn write_key_receipt(
    staging: &Path,
    key: CacheKey,
    manifest_digest: &[u8; 32],
) -> Result<(), BuildError> {
    use std::io::Write;
    let receipt = format!(
        "format_version=1\ncache_key={key}\nmanifest_sha256={}\n",
        encode_hex(manifest_digest)
    );
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staging.join(KEY_RECEIPT_NAME))
        .and_then(|mut file| file.write_all(receipt.as_bytes()))
        .map_err(BuildError::Publication)
}

// Hash the regular probe executable under `MAX_EXECUTABLE_BYTES`, write
// `artifact.manifest`, and return the manifest's SHA-256 digest.
fn write_manifest(
    staging: &Path,
    executable: &Path,
    fixture_id: &str,
) -> Result<[u8; 32], BuildError> {
    use std::io::Write;

    let file = open_regular_file(executable).map_err(BuildError::Publication)?;
    let (size, digest) = hash_bounded(file).map_err(BuildError::Publication)?;
    let manifest = format!(
        "format_version=1\nfixture_id={fixture_id}\nexecutable_size={size}\nsha256={}\n",
        encode_hex(&digest),
    );
    fs::File::create_new(staging.join(MANIFEST_NAME))
        .and_then(|mut file| file.write_all(manifest.as_bytes()))
        .map_err(BuildError::Publication)?;
    Ok(Sha256::digest(manifest.as_bytes()).into())
}

/// Return true when `meta` describes a symbolic link or a Windows reparse point
/// (such as an NTFS directory junction or `AppExecLink` stub).
pub(crate) fn metadata_is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

// Open `path` only if both `symlink_metadata` and `fstat` confirm a regular non-reparse file.
pub(crate) fn open_regular_file(path: &Path) -> io::Result<fs::File> {
    require_regular_file(&fs::symlink_metadata(path)?)?;
    let file = fs::File::open(path)?;
    require_regular_file(&file.metadata()?)?;
    Ok(file)
}

// Reject non-regular files (symlinks, Win32 reparse points, directories, FIFOs, sockets, device nodes).
fn require_regular_file(metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.is_file() && !metadata_is_symlink_or_reparse(metadata) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "artifact entry is not a regular file",
    ))
}

// Stream up to `MAX_EXECUTABLE_BYTES` from `file` and return `(size, sha256)`.
fn hash_bounded(file: fs::File) -> io::Result<(u64, [u8; 32])> {
    let mut file = file.take(MAX_EXECUTABLE_BYTES + 1);
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > MAX_EXECUTABLE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "executable exceeds the verification size limit",
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok((size, hasher.finalize().into()))
}

/// Stream up to `limit` bytes from `file` and return `(size, lowercase_sha256)`.
pub(crate) fn hash_limited(file: fs::File, limit: u64) -> io::Result<(u64, String)> {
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

/// Strips Windows extended-length verbatim prefixes (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share\...` -> `\\server\share\...`) so canonicalized paths remain
/// compatible with Python, `llvm-mingw`, and standard Win32 CLI tools.
pub(crate) fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        let ext = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
        let unc = [
            b'\\' as u16,
            b'\\' as u16,
            b'?' as u16,
            b'\\' as u16,
            b'U' as u16,
            b'N' as u16,
            b'C' as u16,
            b'\\' as u16,
        ];
        if wide.starts_with(&unc) {
            let mut out = vec![b'\\' as u16, b'\\' as u16];
            out.extend_from_slice(&wide[unc.len()..]);
            return PathBuf::from(OsString::from_wide(&out));
        }
        if wide.starts_with(&ext) {
            let is_drive = wide.get(4..7).is_some_and(|tail| {
                ((b'A' as u16..=b'Z' as u16).contains(&tail[0])
                    || (b'a' as u16..=b'z' as u16).contains(&tail[0]))
                    && tail[1] == b':' as u16
                    && tail[2] == b'\\' as u16
            });
            if is_drive {
                return PathBuf::from(OsString::from_wide(&wide[ext.len()..]));
            }
        }
    }
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
            {
                return PathBuf::from(rest);
            }
        }
    }
    path.to_path_buf()
}

/// Normalize an absolute path without `..`, NUL/CR/LF bytes, or Windows verbatim prefixes.
pub(crate) fn normalize_absolute_no_parent(
    path: &Path,
    what: &'static str,
) -> Result<PathBuf, BuildError> {
    let bad = || BuildError::from(io::Error::new(io::ErrorKind::InvalidInput, what));
    let has_control = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'));
    if path.as_os_str().is_empty() || !path.is_absolute() || has_control {
        return Err(bad());
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let mut normalized = PathBuf::new();
    for component in stripped.components() {
        match component {
            Component::ParentDir => return Err(bad()),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(bad());
    }
    Ok(normalized)
}

/// Walk existing components of `normalized` via `symlink_metadata`, rejecting any symlink,
/// Win32 reparse point, or non-directory ancestor.
pub(crate) fn check_existing_ancestors_not_symlink(
    normalized: &Path,
    what: &'static str,
) -> Result<(), BuildError> {
    let bad = || BuildError::from(io::Error::new(io::ErrorKind::InvalidInput, what));
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if metadata_is_symlink_or_reparse(&meta) {
                    return Err(bad());
                }
                if cursor != normalized && !meta.file_type().is_dir() {
                    return Err(bad());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Encode `bytes` as lowercase hexadecimal characters.
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

// Strictly parse the 4-line synthetic `artifact.manifest` under `MAX_MANIFEST_BYTES`.
fn parse_manifest(bytes: &[u8]) -> Result<ArtifactRecord, VerifyError> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::MetadataTooLarge);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| VerifyError::MalformedMetadata("metadata is not UTF-8"))?;
    let mut lines = text.split_terminator('\n');
    let version_line = lines
        .next()
        .ok_or(VerifyError::MalformedMetadata("missing version"))?;
    let fixture_line = lines
        .next()
        .ok_or(VerifyError::MalformedMetadata("missing fixture identifier"))?;
    let size_line = lines
        .next()
        .ok_or(VerifyError::MalformedMetadata("missing executable size"))?;
    let digest_line = lines
        .next()
        .ok_or(VerifyError::MalformedMetadata("missing SHA-256"))?;
    if lines.next().is_some() || !text.ends_with('\n') {
        return Err(VerifyError::MalformedMetadata(
            "unexpected lines or missing final newline",
        ));
    }
    if version_line != "format_version=1" {
        return Err(VerifyError::MalformedMetadata("unsupported version"));
    }
    let fixture_id =
        fixture_line
            .strip_prefix("fixture_id=")
            .ok_or(VerifyError::MalformedMetadata(
                "invalid fixture identifier field",
            ))?;
    if fixture_id.is_empty() || fixture_id.contains('\r') || fixture_id.contains('\0') {
        return Err(VerifyError::MalformedMetadata("invalid fixture identifier"));
    }
    let size_text =
        size_line
            .strip_prefix("executable_size=")
            .ok_or(VerifyError::MalformedMetadata(
                "invalid executable size field",
            ))?;
    if size_text.is_empty()
        || (size_text.len() > 1 && size_text.starts_with('0'))
        || !size_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(VerifyError::MalformedMetadata("invalid executable size"));
    }
    let executable_size = size_text
        .parse::<u64>()
        .map_err(|_| VerifyError::MalformedMetadata("executable size overflow"))?;
    if executable_size > MAX_EXECUTABLE_BYTES {
        return Err(VerifyError::MalformedMetadata(
            "executable exceeds the verification limit",
        ));
    }
    let sha256 = digest_line
        .strip_prefix("sha256=")
        .ok_or(VerifyError::MalformedMetadata("invalid SHA-256 field"))?;
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(VerifyError::MalformedMetadata("invalid SHA-256"));
    }
    Ok(ArtifactRecord {
        format_version: 1,
        fixture_id: fixture_id.to_owned(),
        executable_size,
        sha256: sha256.to_owned(),
    })
}

// Run the compiled probe inside `staging`, capturing stdout/stderr to private files
// while polling for cancellation, then remove the temporary capture files.
fn run_probe<F>(
    executable: &Path,
    staging: &Path,
    cancelled: &mut F,
) -> Result<std::process::Output, BuildError>
where
    F: FnMut() -> bool,
{
    let capture_id = next_id();
    let stdout_path = staging.join(format!("stdout-{capture_id}"));
    let stderr_path = staging.join(format!("stderr-{capture_id}"));
    let stdout = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stdout_path)?;
    let stderr = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stderr_path)?;
    let mut command = Command::new(executable);
    command
        .current_dir(staging)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let mut child = spawn_contained(command).map_err(BuildError::ProbeLaunch)?;
    let status = wait_cancellable(&mut child, cancelled)?;
    let output = std::process::Output {
        status,
        stdout: fs::read(&stdout_path)?,
        stderr: fs::read(&stderr_path)?,
    };
    fs::remove_file(stdout_path)?;
    fs::remove_file(stderr_path)?;
    Ok(output)
}

pub(crate) struct RunningChild {
    child: Child,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    #[cfg(windows)]
    worker_drain: bool,
    #[cfg(target_os = "linux")]
    process_group: Option<i32>,
}

// Spawn `command` contained inside a Windows Job Object so descendants are tracked.
#[cfg(windows)]
fn spawn_contained(command: Command) -> io::Result<RunningChild> {
    win32::spawn(command)
}

/// Spawn `command` inside an isolated OS worker container (`spawn_linux_worker_contained`
/// on Linux, `win32::spawn` Job Object on Windows, or `spawn_contained` fallback).
pub(crate) fn spawn_worker_contained(command: Command) -> io::Result<RunningChild> {
    #[cfg(target_os = "linux")]
    {
        spawn_linux_worker_contained(command)
    }
    #[cfg(windows)]
    {
        let mut child = win32::spawn(command)?;
        child.worker_drain = true;
        Ok(child)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        spawn_contained(command)
    }
}

/// Spawns `command`, retrying briefly on Linux `ETXTBSY` (`errno == 26`) when a
/// concurrent thread's `fork()` transiently inherited a recently closed write descriptor.
#[cfg(not(windows))]
pub(crate) fn spawn_retrying(command: &mut Command) -> io::Result<Child> {
    const ETXTBSY: i32 = 26;
    const MAX_RETRIES: usize = 20;
    const RETRY_DELAY: Duration = Duration::from_millis(5);
    let mut retries = 0;
    loop {
        match command.spawn() {
            Err(err) if err.raw_os_error() == Some(ETXTBSY) && retries < MAX_RETRIES => {
                retries += 1;
                std::thread::sleep(RETRY_DELAY);
            }
            other => return other,
        }
    }
}

/// Spawns `command` as a direct child process on non-Windows targets.
#[cfg(not(windows))]
fn spawn_contained(mut command: Command) -> io::Result<RunningChild> {
    let child = spawn_retrying(&mut command)?;
    Ok(RunningChild {
        #[cfg(target_os = "linux")]
        process_group: None,
        child,
    })
}

/// Spawn `command` in its own Linux process group (`pgid == pid`) so cancellation
/// or timeout can kill and drain the worker together with all descendants.
#[cfg(target_os = "linux")]
pub(crate) fn spawn_linux_worker_contained(mut command: Command) -> io::Result<RunningChild> {
    use std::os::unix::process::CommandExt;
    // Only the SO worker opts into a private process group; other Linux probe
    // cancellation retains its existing direct-child behavior.
    command.process_group(0);
    let child = spawn_retrying(&mut command)?;
    Ok(RunningChild {
        process_group: Some(child.id() as i32),
        child,
    })
}

#[cfg(target_os = "linux")]
pub(crate) mod linux_process {
    use std::io;
    unsafe extern "C" {
        // POSIX `kill(2)`; negative `pid` targets an entire process group.
        fn kill(pid: i32, signal: i32) -> i32;
    }
    // Send `SIGKILL` to every member of process group `pgid`, treating `ESRCH` as drained.
    pub fn kill_group(pgid: i32) -> io::Result<()> {
        const SIGKILL: i32 = 9;
        if unsafe { kill(-pgid, SIGKILL) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(3) {
            Ok(())
        } else {
            Err(error)
        }
    }
    // Poll `/proc` up to 5 seconds until no non-zombie/non-dead member of `pgid` remains.
    pub fn drain_group(pgid: i32) -> io::Result<()> {
        const DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);
        let deadline = std::time::Instant::now() + DEADLINE;
        loop {
            if !has_live_members(pgid)? {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Linux worker process group did not drain",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Scans `/proc/<pid>/stat` (capped at `MAX_PROC_ENTRIES`) for any live process in `pgid`,
    /// treating `ESRCH` (`errno == 3`, process exited between `open` and `read`) like `NotFound`.
    fn has_live_members(pgid: i32) -> io::Result<bool> {
        const ESRCH: i32 = 3;
        const MAX_PROC_ENTRIES: usize = 131_072;
        for (index, entry) in std::fs::read_dir("/proc")?.enumerate() {
            if index == MAX_PROC_ENTRIES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "proc entry count exceeds worker-drain bound",
                ));
            }
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(stat) => stat,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) || error.raw_os_error() == Some(ESRCH) =>
                {
                    continue
                }
                Err(error) => return Err(error),
            };
            let Some((_, fields)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = fields.split_whitespace();
            let state = fields.next().unwrap_or_default();
            let _parent = fields.next();
            let group = fields.next().and_then(|value| value.parse::<i32>().ok());
            if group == Some(pgid) && state != "Z" && state != "X" {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl RunningChild {
    /// Borrow the underlying [`Child`] mutably to take piped stdio handles.
    #[cfg(any(unix, windows))]
    pub(crate) fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Poll child exit status without blocking.
    #[cfg(any(unix, windows))]
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    /// Drain leftover descendants after the direct child has exited.
    #[cfg(any(unix, windows))]
    pub(crate) fn drain_after_exit(&mut self) -> io::Result<()> {
        #[cfg(windows)]
        {
            self.drain_job()?;
        }
        #[cfg(target_os = "linux")]
        if let Some(group) = self.process_group.take() {
            linux_process::kill_group(group)?;
            linux_process::drain_group(group)?;
        }
        Ok(())
    }

    // Terminate and drain the associated Windows Job Object once, if present.
    #[cfg(windows)]
    fn drain_job(&mut self) -> io::Result<()> {
        if let Some(job) = self.job.take() {
            win32::terminate_job(job)?;
        }
        Ok(())
    }

    // Kill the child (and its process group or Windows job) and wait for complete drain.
    pub(crate) fn terminate(&mut self) -> io::Result<()> {
        #[cfg(windows)]
        {
            self.drain_job()?;
            self.child.wait()?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            #[cfg(target_os = "linux")]
            if let Some(group) = self.process_group {
                linux_process::kill_group(group)?;
            } else if let Err(error) = self.child.kill() {
                return match self.child.try_wait()? {
                    Some(_) => Ok(()),
                    None => Err(error),
                };
            }
            #[cfg(not(target_os = "linux"))]
            if let Err(error) = self.child.kill() {
                return match self.child.try_wait()? {
                    Some(_) => Ok(()),
                    None => Err(error),
                };
            }
            self.child.wait()?;
            #[cfg(target_os = "linux")]
            if let Some(group) = self.process_group {
                linux_process::drain_group(group)?;
            }
            Ok(())
        }
    }
}

impl Drop for RunningChild {
    // Ensure a dropped child/job is terminated so background descendants do not leak.
    fn drop(&mut self) {
        #[cfg(windows)]
        let _ = self.drain_job();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.terminate();
        }
    }
}

// Poll `child` until exit or cancellation without a wall-clock timeout.
fn wait_cancellable<F: FnMut() -> bool>(
    child: &mut RunningChild,
    cancelled: &mut F,
) -> Result<std::process::ExitStatus, BuildError> {
    wait_cancellable_inner(child, cancelled, None)
}

/// Poll `child` until exit, cancellation, or `timeout`, draining any Linux
/// process-group or Windows Job Object descendants before returning.
#[cfg(any(unix, windows))]
pub(crate) fn wait_cancellable_with_timeout<F: FnMut() -> bool>(
    child: &mut RunningChild,
    cancelled: &mut F,
    timeout: Duration,
) -> Result<std::process::ExitStatus, BuildError> {
    wait_cancellable_inner(child, cancelled, Some(timeout))
}

// Poll `child.try_wait()` with 10 ms backoff, draining descendants on exit,
// cancellation, or deadline expiration.
fn wait_cancellable_inner<F: FnMut() -> bool>(
    child: &mut RunningChild,
    cancelled: &mut F,
    timeout: Option<Duration>,
) -> Result<std::process::ExitStatus, BuildError> {
    let deadline = timeout.map(|duration| std::time::Instant::now() + duration);
    loop {
        let status = match child.child.try_wait() {
            Ok(status) => status,
            Err(error) => {
                #[cfg(target_os = "linux")]
                if child.process_group.is_some() {
                    child
                        .terminate()
                        .map_err(BuildError::SharedLibraryWorkerDrain)?;
                }
                #[cfg(windows)]
                if child.worker_drain {
                    child
                        .terminate()
                        .map_err(BuildError::SharedLibraryWorkerDrain)?;
                }
                return Err(BuildError::Io(error));
            }
        };
        if let Some(status) = status {
            // The direct process may have exited while descendants still own
            // staged files or inherited diagnostic handles.
            #[cfg(windows)]
            if child.worker_drain {
                child
                    .drain_job()
                    .map_err(BuildError::SharedLibraryWorkerDrain)?;
            } else {
                child.drain_job()?;
            }
            #[cfg(target_os = "linux")]
            if let Some(group) = child.process_group {
                linux_process::kill_group(group).map_err(BuildError::SharedLibraryWorkerDrain)?;
                linux_process::drain_group(group).map_err(BuildError::SharedLibraryWorkerDrain)?;
            }
            check_cancelled(cancelled)?;
            return Ok(status);
        }
        if cancelled() {
            child
                .terminate()
                .map_err(|error| termination_error(child, error))?;
            return Err(BuildError::Cancelled);
        }
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            child
                .terminate()
                .map_err(BuildError::SharedLibraryWorkerDrain)?;
            return Err(BuildError::SharedLibraryWorkerTimeout);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Map a termination/drain failure into `SharedLibraryWorkerDrain` for process-group workers.
#[cfg(target_os = "linux")]
fn termination_error(child: &RunningChild, error: io::Error) -> BuildError {
    if child.process_group.is_some() {
        BuildError::SharedLibraryWorkerDrain(error)
    } else {
        BuildError::Io(error)
    }
}

// Map a termination/drain failure into `SharedLibraryWorkerDrain` for Windows Job Object workers.
#[cfg(windows)]
fn termination_error(child: &RunningChild, error: io::Error) -> BuildError {
    if child.worker_drain {
        BuildError::SharedLibraryWorkerDrain(error)
    } else {
        BuildError::Io(error)
    }
}

// Map a termination failure to `BuildError::Io` on non-Linux, non-Windows targets.
#[cfg(not(any(target_os = "linux", windows)))]
fn termination_error(_child: &RunningChild, error: io::Error) -> BuildError {
    BuildError::Io(error)
}

// Poll `cancelled`, returning `Err(BuildError::Cancelled)` if requested.
fn check_cancelled<F: FnMut() -> bool>(cancelled: &mut F) -> Result<(), BuildError> {
    if cancelled() {
        Err(BuildError::Cancelled)
    } else {
        Ok(())
    }
}

static ACTIVE_STAGING: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

struct StagingGuard {
    path: PathBuf,
}

impl StagingGuard {
    // Borrow the reserved private staging directory path.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingGuard {
    // Unregister this staging path from `ACTIVE_STAGING` once its scope exits.
    fn drop(&mut self) {
        let mut active = ACTIVE_STAGING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        active.remove(&self.path);
    }
}

/// Return true if `path` is currently registered as an active in-process staging directory.
pub(crate) fn is_active_staging(path: &Path) -> bool {
    ACTIVE_STAGING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(path)
}

// Best-effort removal of inactive leftover `staging-*` directories in `root`, skipping reparse points.
fn cleanup_stale_staging_dirs(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"staging-")
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;

            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
        }
        let path = entry.path();
        if !is_active_staging(&path) {
            let _ = fs::remove_dir_all(path);
        }
    }
    Ok(())
}

// Reserve a unique `staging-<id>` directory registered in `ACTIVE_STAGING` alongside
// its collision-free target `generation-<id>` path.
fn create_staging_dir(root: &Path) -> Result<(StagingGuard, PathBuf), BuildError> {
    for _ in 0..100 {
        let id = next_id();
        let staging = root.join(format!("staging-{id}"));
        let generation = root.join(format!("generation-{id}"));
        {
            let mut active = ACTIVE_STAGING
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !active.insert(staging.clone()) {
                continue;
            }
        }
        let guard = StagingGuard { path: staging };
        match create_private_dir(guard.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }

        // Holding the staging name reserves this ID among probe instances.
        // A previous process may already have promoted the same ID.
        match fs::symlink_metadata(&generation) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((guard, generation));
            }
            Ok(_) => fs::remove_dir(guard.path())?,
            Err(error) => {
                let _ = fs::remove_dir(guard.path());
                return Err(BuildError::Publication(error));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not reserve a unique build generation",
    )
    .into())
}

// Create a staging directory with restrictive `0o700` permissions on Unix.
#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700).create(path)
}

// Create a staging directory on non-Unix targets.
#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

// Generate a process- and time-scoped unique identifier for staging and scratch files.
fn next_id() -> String {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{}-{nonce}-{id}", std::process::id())
}

// Return the platform filename for the compiled synthetic probe executable.
fn binary_name() -> &'static std::ffi::OsStr {
    #[cfg(windows)]
    {
        std::ffi::OsStr::new("probe.exe")
    }
    #[cfg(not(windows))]
    {
        std::ffi::OsStr::new("probe")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("oot-build-test-{}", next_id()));
            create_private_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn prior_generation(root: &Path) -> PathBuf {
        let previous = root.join("generation-existing");
        fs::create_dir(&previous).unwrap();
        fs::write(previous.join("keep.txt"), "previous-good-output").unwrap();
        previous
    }

    #[test]
    fn existing_v1_records_still_parse_unchanged() {
        let record = b"format_version=1\nfixture_id=oot-build-probe.snapshot-c.v1\nexecutable_size=4096\nsha256=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
        assert_eq!(
            parse_manifest(record).unwrap(),
            ArtifactRecord {
                format_version: 1,
                fixture_id: SNAPSHOT_FIXTURE_ID.to_owned(),
                executable_size: 4096,
                sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                    .to_owned(),
            }
        );
        assert_eq!(
            parse_manifest(record).unwrap().format_version,
            ARTIFACT_RECORD_FORMAT_VERSION
        );
    }

    #[test]
    fn manifest_parser_rejects_truncated_or_extra_metadata() {
        let valid = b"format_version=1\nfixture_id=oot-build-probe.synthetic-c.v1\nexecutable_size=1\nsha256=0000000000000000000000000000000000000000000000000000000000000000\n";
        assert!(matches!(
            parse_manifest(&valid[..valid.len() - 1]),
            Err(VerifyError::MalformedMetadata(_))
        ));
        let extra = [valid.as_slice(), b"extra\n".as_slice()].concat();
        assert!(matches!(
            parse_manifest(&extra),
            Err(VerifyError::MalformedMetadata(_))
        ));
        assert!(matches!(
            parse_manifest(&vec![b'x'; MAX_MANIFEST_BYTES + 1]),
            Err(VerifyError::MetadataTooLarge)
        ));
    }

    #[test]
    fn verifier_rejects_non_regular_manifest() {
        let temporary = TempDir::new();
        fs::create_dir(temporary.0.join(MANIFEST_NAME)).unwrap();
        assert!(matches!(
            verify_generation(&temporary.0),
            Err(VerifyError::Io(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
    }

    #[test]
    fn keyed_verifier_requires_receipt_and_exact_manifest_binding() {
        let temporary = TempDir::new();
        let executable = temporary.0.join(binary_name());
        fs::write(&executable, b"fixture executable").unwrap();
        let manifest_digest =
            write_manifest(&temporary.0, &executable, SYNTHETIC_FIXTURE_ID).unwrap();
        let key = CacheKey::from_bytes([0x41; 32]);
        assert!(matches!(
            verify_keyed_generation(&temporary.0, key),
            Err(VerifyError::KeyReceiptMissing)
        ));
        write_key_receipt(&temporary.0, key, &manifest_digest).unwrap();
        assert!(verify_keyed_generation(&temporary.0, key).is_ok());
        assert!(matches!(
            verify_keyed_generation(&temporary.0, CacheKey::from_bytes([0x42; 32])),
            Err(VerifyError::KeyMismatch)
        ));
        // Swap in a valid receipt from a different manifest while preserving
        // the key: the key must not turn a mixed generation into a hit.
        let receipt = fs::read(temporary.0.join(KEY_RECEIPT_NAME)).unwrap();
        fs::write(&executable, b"different valid artifact").unwrap();
        fs::remove_file(temporary.0.join(MANIFEST_NAME)).unwrap();
        write_manifest(&temporary.0, &executable, SYNTHETIC_FIXTURE_ID).unwrap();
        fs::write(temporary.0.join(KEY_RECEIPT_NAME), receipt).unwrap();
        assert!(matches!(
            verify_keyed_generation(&temporary.0, key),
            Err(VerifyError::KeyManifestMismatch)
        ));
        fs::write(
            temporary.0.join(KEY_RECEIPT_NAME),
            b"format_version=1\ncache_key=bad\n",
        )
        .unwrap();
        assert!(matches!(
            verify_keyed_generation(&temporary.0, key),
            Err(VerifyError::MalformedKeyReceipt(_))
        ));
    }

    #[test]
    fn keyed_verifier_rejects_tampered_executable() {
        let temporary = TempDir::new();
        let executable = temporary.0.join(binary_name());
        fs::write(&executable, b"verified executable").unwrap();
        let manifest_digest =
            write_manifest(&temporary.0, &executable, SYNTHETIC_FIXTURE_ID).unwrap();
        let key = CacheKey::from_bytes([0x55; 32]);
        write_key_receipt(&temporary.0, key, &manifest_digest).unwrap();
        assert!(verify_keyed_generation(&temporary.0, key).is_ok());
        fs::write(&executable, b"tampered executable").unwrap();
        assert!(matches!(
            verify_keyed_generation(&temporary.0, key),
            Err(VerifyError::DigestMismatch)
        ));
    }

    fn keyed_fixture(root: &Path, name: &str, key: CacheKey, bytes: &[u8]) -> PathBuf {
        let generation = root.join(name);
        fs::create_dir(&generation).unwrap();
        let executable = generation.join(binary_name());
        fs::write(&executable, bytes).unwrap();
        let digest = write_manifest(&generation, &executable, SYNTHETIC_FIXTURE_ID).unwrap();
        write_key_receipt(&generation, key, &digest).unwrap();
        generation
    }

    #[test]
    fn lookup_returns_deterministic_verified_hit_and_ignores_staging() {
        let temporary = TempDir::new();
        let key = CacheKey::from_bytes([0x63; 32]);
        let first = keyed_fixture(&temporary.0, "generation-b", key, b"first");
        let second = keyed_fixture(&temporary.0, "generation-a", key, b"second");
        let staging = keyed_fixture(&temporary.0, "staging-private", key, b"staged");
        assert!(verify_keyed_generation(&staging, key).is_ok());
        keyed_fixture(
            &temporary.0,
            "generation-invalid",
            CacheKey::from_bytes([0x64; 32]),
            b"bad",
        );
        assert_eq!(
            lookup_verified_generation(&temporary.0, key).unwrap(),
            Some(second.canonicalize().unwrap())
        );
        fs::remove_dir_all(&first).unwrap();
        fs::remove_dir_all(temporary.0.join("generation-a")).unwrap();
        assert_eq!(lookup_verified_generation(&temporary.0, key).unwrap(), None);
        assert!(staging.is_dir());
    }

    #[test]
    fn lookup_skips_corrupt_and_nonmatching_generations() {
        let temporary = TempDir::new();
        let key = CacheKey::from_bytes([0x65; 32]);
        let corrupt = keyed_fixture(&temporary.0, "generation-corrupt", key, b"good");
        fs::write(corrupt.join(binary_name()), b"tampered").unwrap();
        keyed_fixture(
            &temporary.0,
            "generation-other-key",
            CacheKey::from_bytes([0x66; 32]),
            b"other",
        );
        assert_eq!(lookup_verified_generation(&temporary.0, key).unwrap(), None);
        assert_eq!(
            lookup_verified_generation(&temporary.0.join("missing"), key).unwrap(),
            None
        );
    }

    #[test]
    fn lookup_rejects_an_unbounded_candidate_set() {
        let temporary = TempDir::new();
        for index in 0..=MAX_CACHE_LOOKUP_CANDIDATES {
            fs::create_dir(temporary.0.join(format!("generation-{index:03}"))).unwrap();
        }
        assert!(matches!(
            lookup_verified_generation(&temporary.0, CacheKey::from_bytes([0x67; 32])),
            Err(CacheLookupError::CandidateLimitExceeded)
        ));
    }

    #[test]
    fn lookup_caps_the_full_directory_scan_even_without_candidates() {
        let temporary = TempDir::new();
        for index in 0..=MAX_CACHE_LOOKUP_ENTRIES {
            fs::write(temporary.0.join(format!("unrelated-{index:04}")), []).unwrap();
        }
        assert!(matches!(
            lookup_verified_generation(&temporary.0, CacheKey::from_bytes([0x68; 32])),
            Err(CacheLookupError::EntryLimitExceeded)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn lookup_skips_junction_to_outside_generation() {
        let temporary = TempDir::new();
        let outside = TempDir::new();
        let key = CacheKey::from_bytes([0x69; 32]);
        let valid = keyed_fixture(&outside.0, "outside", key, b"authored");
        let junction = temporary.0.join("generation-junction");
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&valid)
            .output()
            .unwrap();
        assert!(output.status.success(), "mklink /J failed: {output:?}");
        let result = lookup_verified_generation(&temporary.0, key);
        fs::remove_dir(&junction).unwrap();
        assert_eq!(result.unwrap(), None);
        assert!(verify_keyed_generation(&valid, key).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn verifier_rejects_symlinked_executable_even_when_bytes_match() {
        let temporary = TempDir::new();
        let source = temporary.0.join("source");
        let executable = temporary.0.join(binary_name());
        fs::write(&source, b"synthetic executable bytes").unwrap();
        std::os::unix::fs::symlink(&source, executable).unwrap();
        write_manifest(&temporary.0, &source, SYNTHETIC_FIXTURE_ID).unwrap();
        assert!(matches!(
            verify_generation(&temporary.0),
            Err(VerifyError::Io(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
    }

    fn generation_count(root: &Path) -> usize {
        fs::read_dir(root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("generation-")
            })
            .count()
    }

    #[test]
    fn cancellation_keeps_existing_generation_and_cleans_staging() {
        let temp = TempDir::new();
        let previous = prior_generation(&temp.0);
        let config = BuildConfig {
            compiler: temp.0.join("unused-compiler"),
            output_root: temp.0.clone(),
        };
        let mut checks = 0;
        let result = build_synthetic(&config, || {
            checks += 1;
            checks == 2
        });
        assert!(matches!(result, Err(BuildError::Cancelled)));
        assert_eq!(
            fs::read_to_string(previous.join("keep.txt")).unwrap(),
            "previous-good-output"
        );
        assert_eq!(generation_count(&temp.0), 1);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn compiler_failure_keeps_existing_generation_and_cleans_staging() {
        let temp = TempDir::new();
        let previous = prior_generation(&temp.0);
        let config = BuildConfig {
            compiler: temp.0.join("missing-compiler"),
            output_root: temp.0.clone(),
        };
        let error = build_synthetic(&config, || false).unwrap_err();
        assert!(matches!(
            &error,
            BuildError::CompilerLaunch(source) if source.kind() == io::ErrorKind::NotFound
        ));
        assert!(std::error::Error::source(&error).is_some());
        assert_eq!(
            fs::read_to_string(previous.join("keep.txt")).unwrap(),
            "previous-good-output"
        );
        assert_eq!(generation_count(&temp.0), 1);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    fn test_target_and_compiler() -> (TargetTriple, CompilerIdentity) {
        (
            TargetTriple::new("x86_64-unknown-linux-gnu").unwrap(),
            CompilerIdentity::new("test-cc 1.0.0").unwrap(),
        )
    }

    #[test]
    fn keyed_build_reuses_verified_generation_without_invoking_compiler() {
        let temp = TempDir::new();
        let (target, compiler) = test_target_and_compiler();
        let key = key_for_fixture(None, &target, &compiler, 1).unwrap();
        let existing = keyed_fixture(&temp.0, "generation-existing", key, b"cached-probe");
        let config = BuildConfig {
            compiler: temp.0.join("must-not-invoke-compiler"),
            output_root: temp.0.clone(),
        };
        let reused = build_synthetic_keyed(&config, &target, &compiler, 1, || false).unwrap();
        assert_eq!(reused, existing.canonicalize().unwrap());
        assert_eq!(generation_count(&temp.0), 1);
    }

    #[test]
    fn keyed_build_skips_corrupt_candidate_and_reuses_valid_one() {
        let temp = TempDir::new();
        let (target, compiler) = test_target_and_compiler();
        let key = key_for_fixture(None, &target, &compiler, 1).unwrap();
        let corrupt = keyed_fixture(&temp.0, "generation-a-corrupt", key, b"good");
        fs::write(corrupt.join(binary_name()), b"tampered").unwrap();
        let valid = keyed_fixture(&temp.0, "generation-b-valid", key, b"valid-probe");
        let config = BuildConfig {
            compiler: temp.0.join("must-not-invoke-compiler"),
            output_root: temp.0.clone(),
        };
        let reused = build_synthetic_keyed(&config, &target, &compiler, 1, || false).unwrap();
        assert_eq!(reused, valid.canonicalize().unwrap());
    }

    #[test]
    fn keyed_build_cleans_stale_staging_dirs_and_preserves_generations() {
        let temp = TempDir::new();
        let (target, compiler) = test_target_and_compiler();
        let key = key_for_fixture(None, &target, &compiler, 1).unwrap();
        let valid = keyed_fixture(&temp.0, "generation-valid", key, b"valid-probe");
        let other_key = key_for_fixture(None, &target, &compiler, 2).unwrap();
        let other = keyed_fixture(&temp.0, "generation-other", other_key, b"other-probe");
        let stale = temp.0.join("staging-stale-crash");
        fs::create_dir(&stale).unwrap();
        fs::write(stale.join("leftover.txt"), b"partial").unwrap();

        let config = BuildConfig {
            compiler: temp.0.join("must-not-invoke-compiler"),
            output_root: temp.0.clone(),
        };
        let reused = build_synthetic_keyed(&config, &target, &compiler, 1, || false).unwrap();
        assert_eq!(reused, valid.canonicalize().unwrap());
        assert!(!stale.exists(), "stale staging directory should be removed");
        assert!(valid.is_dir());
        assert!(other.is_dir());
        assert_eq!(generation_count(&temp.0), 2);
    }

    #[test]
    fn keyed_build_cancellation_preserves_last_good_generation() {
        let temp = TempDir::new();
        let (target, compiler) = test_target_and_compiler();
        let key1 = key_for_fixture(None, &target, &compiler, 1).unwrap();
        let valid = keyed_fixture(&temp.0, "generation-valid", key1, b"valid-probe");
        let config = BuildConfig {
            compiler: temp.0.join("unused-compiler"),
            output_root: temp.0.clone(),
        };
        // Cancel on cache miss (abi_version 2) during staging.
        let mut checks = 0;
        let result = build_synthetic_keyed(&config, &target, &compiler, 2, || {
            checks += 1;
            checks == 2
        });
        assert!(matches!(result, Err(BuildError::Cancelled)));
        assert!(verify_keyed_generation(&valid, key1).is_ok());
        assert_eq!(generation_count(&temp.0), 1);
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    fn write_mock_compiler(dir: &Path, count_file: &Path, succeed: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let script_path = dir.join("mock-cc.sh");
        let body = if succeed {
            format!(
                "#!/bin/sh\nset -eu\nprintf x >> '{}'\ncat > probe <<'EOF'\n#!/bin/sh\nprintf 'synthetic-build-ok\\n'\nEOF\nchmod 0755 probe\n",
                count_file.display()
            )
        } else {
            format!(
                "#!/bin/sh\nprintf x >> '{}'\necho 'mock compiler error' >&2\nexit 1\n",
                count_file.display()
            )
        };
        fs::write(&script_path, body).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        script_path
    }

    #[cfg(unix)]
    #[test]
    fn keyed_build_recovers_from_corrupt_cache_by_rebuilding() {
        let temp = TempDir::new();
        let out_root = temp.0.join("out");
        let count_file = temp.0.join("invocations");
        let compiler_path = write_mock_compiler(&temp.0, &count_file, true);
        let (target, compiler) = test_target_and_compiler();
        let key = key_for_fixture(None, &target, &compiler, 1).unwrap();
        let config = BuildConfig {
            compiler: compiler_path,
            output_root: out_root.clone(),
        };

        let gen1 = build_synthetic_keyed(&config, &target, &compiler, 1, || false).unwrap();
        assert_eq!(fs::read(&count_file).unwrap().len(), 1);
        assert!(verify_keyed_generation(&gen1, key).is_ok());

        // Cache hit does not invoke the compiler.
        let hit1 = build_synthetic_keyed(&config, &target, &compiler, 1, || false).unwrap();
        assert_eq!(hit1, gen1);
        assert_eq!(fs::read(&count_file).unwrap().len(), 1);

        // Tamper with the cached executable and leave a stale staging directory.
        fs::write(gen1.join(binary_name()), b"corrupted").unwrap();
        assert!(verify_keyed_generation(&gen1, key).is_err());
        let stale = out_root.join("staging-leftover");
        fs::create_dir(&stale).unwrap();

        // Corrupt candidate is skipped, stale staging is cleaned, and build recovers cleanly.
        let gen2 = build_synthetic_keyed(&config, &target, &compiler, 1, || false).unwrap();
        assert_ne!(gen2, gen1);
        assert_eq!(fs::read(&count_file).unwrap().len(), 2);
        assert!(verify_keyed_generation(&gen2, key).is_ok());
        assert!(!stale.exists());

        // Subsequent build reuses the recovered generation without invoking the compiler.
        let hit2 = build_synthetic_keyed(&config, &target, &compiler, 1, || false).unwrap();
        assert_eq!(hit2, gen2);
        assert_eq!(fs::read(&count_file).unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn keyed_build_preserves_last_good_generation_when_recovery_build_fails() {
        let temp = TempDir::new();
        let out_root = temp.0.join("out");
        let count_file = temp.0.join("invocations");
        let good_compiler = write_mock_compiler(&temp.0, &count_file, true);
        let (target, compiler) = test_target_and_compiler();
        let key1 = key_for_fixture(None, &target, &compiler, 1).unwrap();
        let good_config = BuildConfig {
            compiler: good_compiler,
            output_root: out_root.clone(),
        };
        let last_good =
            build_synthetic_keyed(&good_config, &target, &compiler, 1, || false).unwrap();

        let bad_dir = temp.0.join("bad-cc");
        fs::create_dir(&bad_dir).unwrap();
        let bad_compiler = write_mock_compiler(&bad_dir, &count_file, false);
        let bad_config = BuildConfig {
            compiler: bad_compiler,
            output_root: out_root.clone(),
        };
        let err = build_synthetic_keyed(&bad_config, &target, &compiler, 2, || false).unwrap_err();
        assert!(matches!(err, BuildError::CompilerFailed { .. }));
        assert!(verify_keyed_generation(&last_good, key1).is_ok());
        assert_eq!(generation_count(&out_root), 1);
        assert_eq!(fs::read_dir(&out_root).unwrap().count(), 1);
    }
}
