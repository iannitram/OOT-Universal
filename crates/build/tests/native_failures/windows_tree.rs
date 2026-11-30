use super::{
    assert_prior_generation, compile_native_fixture, compile_probe_wrapper, native_compiler,
};
use super::{BuildConfig, BuildError, Path, PathBuf, TempDir};
use oot_build_probe::build_synthetic;
use std::fs;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::time::{Duration, Instant};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> RawHandle;
    fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
}

fn descendant_pid(root: &Path) -> Option<u32> {
    fs::read_dir(root).unwrap().find_map(|entry| {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().starts_with("staging-") {
            return None;
        }
        let marker = entry.path().join("tree-child.pid");
        fs::read_to_string(marker)
            .ok()
            .map(|pid| pid.parse().unwrap())
    })
}

fn wait_status(process: &OwnedHandle) -> u32 {
    const WAIT_FAILED: u32 = u32::MAX;
    let result = unsafe { WaitForSingleObject(process.as_raw_handle(), 0) };
    assert_ne!(
        result,
        WAIT_FAILED,
        "wait failed: {}",
        io::Error::last_os_error()
    );
    result
}

fn compile_tree_fixture(compiler: &Path, temp: &Path, name: &str) -> PathBuf {
    let source = temp.join("windows-tree.c");
    fs::write(&source, include_str!("windows_tree.c")).unwrap();
    let executable = temp.join(name);
    compile_native_fixture(compiler, &source, &executable);
    executable
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_cancellation_reaps_windows_compiler_and_probe_descendants() {
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;
    let compiler = native_compiler();
    let temp = TempDir::new();
    let output_root = temp.0.join("output");
    let config = BuildConfig {
        compiler: compiler.clone(),
        output_root: output_root.clone(),
    };
    let previous = build_synthetic(&config, || false).expect("establish prior generation");
    let tree = compile_tree_fixture(&compiler, &temp.0, "tree.exe");
    fs::copy(&tree, temp.0.join("probe-fixture")).unwrap();
    let wrapper = compile_probe_wrapper(&compiler, &temp.0);

    for (phase, compiler) in [("compiler", tree), ("probe", wrapper)] {
        let mut descendant = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        let result = build_synthetic(
            &BuildConfig {
                compiler,
                output_root: output_root.clone(),
            },
            || {
                if let Some(pid) = descendant_pid(&output_root) {
                    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
                    assert!(
                        !handle.is_null(),
                        "{phase} descendant: {}",
                        io::Error::last_os_error()
                    );
                    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
                    assert_eq!(
                        wait_status(&process),
                        WAIT_TIMEOUT,
                        "{phase} descendant must be alive before cancellation"
                    );
                    descendant = Some(process);
                    true
                } else {
                    Instant::now() >= deadline
                }
            },
        );
        let descendant =
            descendant.unwrap_or_else(|| panic!("{phase} descendant did not start: {result:?}"));
        assert!(
            matches!(result, Err(BuildError::Cancelled)),
            "{phase}: {result:?}"
        );
        assert_eq!(
            wait_status(&descendant),
            WAIT_OBJECT_0,
            "{phase} descendant survived cancellation"
        );
        assert_prior_generation(&output_root, &previous);
    }
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_compiler_exit_drains_windows_descendants_before_running_probe() {
    let compiler = native_compiler();
    let temp = TempDir::new();
    let output_root = temp.0.join("output");
    let tree = compile_tree_fixture(&compiler, &temp.0, "tree.exe");
    fs::write(temp.0.join("normal-compiler-exit"), b"").unwrap();

    let generation = build_synthetic(
        &BuildConfig {
            compiler: tree,
            output_root,
        },
        || false,
    )
    .expect("probe should open the file formerly locked by the compiler descendant");
    super::verify_generation(&generation).unwrap();
}
