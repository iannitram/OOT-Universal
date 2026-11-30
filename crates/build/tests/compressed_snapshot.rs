use oot_build_probe::{
    build_synthetic_snapshot, verify_generation, BuildConfig, SNAPSHOT_FIXTURE_ID,
};
use oot_copy::synthetic::{read_compressed_synthetic_fixture, CompressedNamedAsset};
use std::{fs, path::PathBuf, process::Command, time::SystemTime};

#[test]
#[ignore = "requires an absolute native compiler path in OOT_BUILD_TEST_COMPILER"]
fn compressed_acceptance_builds_a_runnable_snapshot() {
    const MANIFEST: &[u8] = b"oot-synthetic-fixture-v1\n";
    const PAYLOAD: &[u8] = &[0x4f, 0x4f, 0x54, 0, 1, 0x7f, 0x80, 0xff];

    // The one-block frames use a Zstandard single-segment header and a final
    // raw block, as is usual for short inputs that do not benefit from compression.
    fn frame(bytes: &[u8]) -> Vec<u8> {
        let size = u8::try_from(bytes.len()).unwrap();
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, size, (size << 3) | 1, 0, 0];
        frame.extend_from_slice(bytes);
        frame
    }

    let identity = oot_contracts::CopyIdentity::new("0400486024DEC000", "v131072", "e0f3ccfa")
        .expect("supported identity syntax");
    let snapshot = {
        let manifest = frame(MANIFEST);
        let payload = frame(PAYLOAD);
        read_compressed_synthetic_fixture(
            &identity,
            &[
                CompressedNamedAsset::new("fixture/payload.bin", &payload),
                CompressedNamedAsset::new("fixture/manifest.bin", &manifest),
            ],
        )
        .expect("accept authored frames")
    };

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let compiler =
        PathBuf::from(std::env::var_os("OOT_BUILD_TEST_COMPILER").expect("native compiler"));
    assert!(compiler.is_absolute() && compiler.is_file());
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "oot compressed snapshot {} {nonce}",
        std::process::id()
    ));
    fs::create_dir(&root).expect("create temporary test directory");
    let temp = TempDir(root);
    let output_root = temp.0.join("output");
    let config = BuildConfig {
        compiler,
        output_root: output_root.clone(),
    };
    let generation =
        build_synthetic_snapshot(&config, &snapshot, || false).expect("publish snapshot");
    assert_eq!(fs::read_dir(&output_root).unwrap().count(), 1);
    assert_eq!(
        verify_generation(&generation).unwrap().fixture_id,
        SNAPSHOT_FIXTURE_ID
    );
    assert_eq!(
        fs::read(generation.join("fixture/manifest.bin")).unwrap(),
        MANIFEST
    );
    assert_eq!(
        fs::read(generation.join("fixture/payload.bin")).unwrap(),
        PAYLOAD
    );
    let probe = generation.join(if cfg!(windows) { "probe.exe" } else { "probe" });
    let result = Command::new(probe)
        .current_dir(&generation)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8_lossy(&result.stdout).trim_end(),
        "synthetic-snapshot-ok"
    );
}
