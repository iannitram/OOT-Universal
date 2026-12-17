//! Tests for `save-relay` binary provisioning, SHA-256 verification (`D12`/`D13`),
//! symlink rejection, `M10` path-free errors, and `SelectedRelayBackend` selection.

use oot_saves::relay::manifest::provisional;
#[cfg(unix)]
use oot_saves::sha256_hex_file;
use oot_saves::{
    sha256_hex_bytes, verify_save_relay_binary, BackupLimits, ProvisionError, RelayBackend,
    RelayBackendConfig, SaveRelayBinarySpec, SelectedRelayBackend, TransferMode,
};
#[cfg(unix)]
use serde_json::{json, Value};
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-relay-prov-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn verify_save_relay_binary_passes_case_insensitive_sha256() {
    let dir = TempDir::new("pass");
    let bin = dir.0.join("save-relay");
    let payload = b"#!/bin/sh\necho ok\n";
    fs::write(&bin, payload).unwrap();

    let expected_lower = sha256_hex_bytes(payload);
    let expected_upper = expected_lower.to_ascii_uppercase();

    let verified = verify_save_relay_binary(&SaveRelayBinarySpec::new(&bin, expected_upper))
        .expect("matching uppercase SHA-256 must verify");
    assert_eq!(verified.path(), bin.as_path());
    assert_eq!(verified.sha256_hex(), expected_lower);
    assert_eq!(verified.byte_len(), payload.len() as u64);
}

#[test]
fn verify_save_relay_binary_rejects_mismatch_and_redacts_host_path() {
    let dir = TempDir::new("mismatch");
    let bin = dir.0.join("secret-user-dir-bin");
    fs::write(&bin, b"real-bytes").unwrap();

    let wrong_sha = "0".repeat(64);
    let err = verify_save_relay_binary(&SaveRelayBinarySpec::new(&bin, &wrong_sha)).unwrap_err();
    assert!(matches!(err, ProvisionError::DigestMismatch { .. }));
    let msg = err.to_string();
    assert!(
        !msg.contains(dir.0.to_str().unwrap()),
        "M10 violation: raw host path leaked in error: {msg}"
    );
    assert!(
        !msg.contains("secret-user-dir-bin"),
        "M10 violation: filename leaked in error: {msg}"
    );
}

#[test]
fn verify_save_relay_binary_rejects_relative_path_bad_digest_dir_and_oversize() {
    let dir = TempDir::new("invalid");
    let bin = dir.0.join("bin");
    fs::write(&bin, vec![0xABu8; 256]).unwrap();
    let sha = sha256_hex_bytes(&vec![0xABu8; 256]);

    // Relative path
    let rel_err = verify_save_relay_binary(&SaveRelayBinarySpec::new("relative/save-relay", &sha))
        .unwrap_err();
    assert!(matches!(rel_err, ProvisionError::RelativePath));

    // Parent traversal
    let trav_err = verify_save_relay_binary(&SaveRelayBinarySpec::new(
        dir.0.join("..").join("bin"),
        &sha,
    ))
    .unwrap_err();
    assert!(matches!(trav_err, ProvisionError::RelativePath));

    // Invalid hex digest
    let bad_hex =
        verify_save_relay_binary(&SaveRelayBinarySpec::new(&bin, "not-a-sha256")).unwrap_err();
    assert!(matches!(bad_hex, ProvisionError::InvalidExpectedDigest));

    // Directory instead of regular file
    let dir_err = verify_save_relay_binary(&SaveRelayBinarySpec::new(&dir.0, &sha)).unwrap_err();
    assert!(matches!(dir_err, ProvisionError::NotRegularFile));

    // Oversize file
    let size_err =
        verify_save_relay_binary(&SaveRelayBinarySpec::new(&bin, &sha).with_max_bytes(64))
            .unwrap_err();
    assert!(matches!(
        size_err,
        ProvisionError::TooLarge {
            actual: 256,
            max: 64
        }
    ));
}

#[cfg(unix)]
#[test]
fn verify_save_relay_binary_rejects_symlinks() {
    let dir = TempDir::new("symlink");
    let target = dir.0.join("real-bin");
    let link = dir.0.join("link-bin");
    fs::write(&target, b"binary-bytes").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let sha = sha256_hex_bytes(b"binary-bytes");
    let err = verify_save_relay_binary(&SaveRelayBinarySpec::new(&link, sha)).unwrap_err();
    assert!(matches!(err, ProvisionError::SymlinkOrReparsePoint));
    let msg = err.to_string();
    assert!(!msg.contains(dir.0.to_str().unwrap()));
}

#[test]
fn selected_relay_backend_defaults_to_local_only_when_unconfigured() {
    let dir = TempDir::new("local-fallback");
    let saves = dir.0.join("saves");
    fs::create_dir_all(&saves).unwrap();

    let mut backend =
        SelectedRelayBackend::from_config(None, &saves, BackupLimits::default()).unwrap();
    assert!(backend.is_local_only());
    assert!(!backend.is_cli());

    let remote = backend.observe_remote().unwrap();
    assert!(!remote.online);
    assert!(remote.revision.is_none());
}

#[test]
fn selected_relay_backend_fails_closed_on_tampered_binary() {
    let dir = TempDir::new("tampered");
    let saves = dir.0.join("saves");
    let bin = dir.0.join("save-relay");
    fs::create_dir_all(&saves).unwrap();
    fs::write(&bin, b"tampered-binary").unwrap();

    let cfg = RelayBackendConfig::new(&bin, "f".repeat(64));
    let err = match SelectedRelayBackend::from_config(Some(&cfg), &saves, BackupLimits::default()) {
        Ok(_) => panic!("tampered binary must fail closed"),
        Err(err) => err,
    };
    assert!(matches!(err, ProvisionError::DigestMismatch { .. }));
}

#[cfg(unix)]
#[test]
fn selected_relay_backend_runs_verified_fake_cli() {
    let dir = TempDir::new("live-fake");
    let state = dir.0.join("state");
    let saves = dir.0.join("saves");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&saves).unwrap();

    let exe_src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-save-relay/save-relay");
    let exe = dir.0.join("save-relay");
    fs::copy(&exe_src, &exe).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (exe_sha, _) = sha256_hex_file(&exe, oot_saves::DEFAULT_MAX_BINARY_BYTES).unwrap();

    let side =
        |rev: Value| json!({"device": "deck-a", "time": "2026-12-17T10:00:00Z", "revision": rev});
    let status_out = json!({
        "ok": true,
        "command": "status",
        "data": {
            "game": "oot-universal",
            "service": "nextcloud",
            "reachable": true,
            "would": "push",
            "server": side(json!(4)),
            "local": side(json!(4)),
            "last_synced_revision": 4,
            "local_changed": true,
            "message": "local changes ready"
        }
    })
    .to_string();
    fs::write(state.join("status.out"), status_out).unwrap();
    fs::write(state.join("status.code"), "0").unwrap();

    let push_out = json!({
        "ok": true,
        "command": "push",
        "data": {
            "game": "oot-universal",
            "action": "pushed",
            "revision": 5,
            "server": side(json!(5)),
            "local": side(json!(5)),
            "backup": null,
            "counts": {"uploaded": 1, "downloaded": 0, "deleted": 0},
            "message": "pushed",
            "held": null,
            "server_card": null,
            "local_card": null
        }
    })
    .to_string();
    fs::write(state.join("push.out"), push_out).unwrap();
    fs::write(state.join("push.code"), "0").unwrap();

    // Test with explicit manifest path
    let manifest_path = dir.0.join("manifest.json");
    provisional().write_atomic(&manifest_path).unwrap();

    let cfg = RelayBackendConfig::new(&exe, &exe_sha)
        .with_manifest_path(&manifest_path)
        .with_env("FAKE_RELAY_DIR", state.to_str().unwrap());

    let mut backend =
        SelectedRelayBackend::from_config(Some(&cfg), &saves, BackupLimits::default()).unwrap();
    assert!(backend.is_cli());

    let local = backend.observe_local(&saves).unwrap();
    let remote = backend.observe_remote().unwrap();
    assert_eq!(local.as_deref(), Some("local-changed-4"));
    assert!(remote.online);
    assert_eq!(remote.revision.as_deref(), Some("4"));

    let pushed = backend.push(&saves, TransferMode::Auto).unwrap();
    assert_eq!(pushed.revision, "5");

    // Also verify auto-manifest generation when manifest_path is None
    let cfg_auto =
        RelayBackendConfig::new(&exe, &exe_sha).with_env("FAKE_RELAY_DIR", state.to_str().unwrap());
    let backend_auto =
        SelectedRelayBackend::from_config(Some(&cfg_auto), &saves, BackupLimits::default())
            .unwrap();
    assert!(backend_auto.is_cli());
    assert!(dir.0.join(".oot-save-relay-manifest.json").is_file());
}

#[test]
fn embedded_save_relay_backend_round_trips_in_process_via_selected_backend() {
    use oot_saves::{EmbeddedRelayConfig, EmbeddedSaveRelayBackend};
    use save_relay::platform::AppDirs;
    use save_relay::remote::{MemoryRemote, Precondition, Remote, RemoteEntry};
    use std::sync::Arc;

    struct SharedRemote(Arc<MemoryRemote>);

    impl Remote for SharedRemote {
        fn list(&self, dir: &str) -> save_relay::Result<Vec<RemoteEntry>> {
            self.0.list(dir)
        }
        fn get(&self, path: &str) -> save_relay::Result<(Vec<u8>, String)> {
            self.0.get(path)
        }
        fn put(&self, path: &str, bytes: &[u8], pre: &Precondition) -> save_relay::Result<String> {
            self.0.put(path, bytes, pre)
        }
        fn mkcol(&self, dir: &str) -> save_relay::Result<()> {
            self.0.mkcol(dir)
        }
        fn copy(&self, from: &str, to: &str) -> save_relay::Result<()> {
            self.0.copy(from, to)
        }
        fn move_to(&self, from: &str, to: &str) -> save_relay::Result<()> {
            self.0.move_to(from, to)
        }
        fn delete(&self, path: &str) -> save_relay::Result<()> {
            self.0.delete(path)
        }
    }

    let dir = TempDir::new("embedded");
    let saves_a = dir.0.join("device-a-saves");
    let saves_b = dir.0.join("device-b-saves");
    fs::create_dir_all(&saves_a).unwrap();
    fs::create_dir_all(&saves_b).unwrap();
    fs::write(saves_a.join("save00.bin"), b"hyrule-slot-1").unwrap();

    // Shared in-memory remote simulates a cloud store across two devices.
    let remote = Arc::new(MemoryRemote::new());

    let cfg_a = EmbeddedRelayConfig {
        remote_root: "save-relay-test".to_owned(),
        device: "deck-a".to_owned(),
        app_dirs: AppDirs {
            config: dir.0.join("cfg-a"),
            data: dir.0.join("data-a"),
        },
        manifest: provisional(),
        saves_dir: saves_a.clone(),
    };
    let embedded_a = EmbeddedSaveRelayBackend::new(cfg_a, SharedRemote(Arc::clone(&remote)))
        .unwrap()
        .with_clock(1_734_429_600);
    let mut backend_a = SelectedRelayBackend::from_embedded(embedded_a);
    assert!(backend_a.is_embedded());
    assert!(!backend_a.is_local_only());

    // Push from device A
    let pushed = backend_a.push(&saves_a, TransferMode::Auto).unwrap();
    assert_eq!(pushed.revision, "1");

    // Observe and pull from device B using the same shared MemoryRemote
    let cfg_b = EmbeddedRelayConfig {
        remote_root: "save-relay-test".to_owned(),
        device: "phone-b".to_owned(),
        app_dirs: AppDirs {
            config: dir.0.join("cfg-b"),
            data: dir.0.join("data-b"),
        },
        manifest: provisional(),
        saves_dir: saves_b.clone(),
    };
    let embedded_b = EmbeddedSaveRelayBackend::new(cfg_b, SharedRemote(Arc::clone(&remote)))
        .unwrap()
        .with_clock(1_734_429_660);
    let mut backend_b = SelectedRelayBackend::from_embedded(embedded_b);

    let remote_state = backend_b.observe_remote().unwrap();
    assert!(remote_state.online);
    assert_eq!(remote_state.revision.as_deref(), Some("1"));

    let pulled = backend_b.pull(&saves_b, TransferMode::Auto).unwrap();
    assert_eq!(pulled.revision, "1");
    assert_eq!(
        fs::read(saves_b.join("save00.bin")).unwrap(),
        b"hyrule-slot-1"
    );

    // Offline transition reports online=false without panicking
    remote.set_reachable(false);
    let offline_state = backend_b.observe_remote().unwrap();
    assert!(!offline_state.online);
}
