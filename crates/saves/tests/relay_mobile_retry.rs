//! Tests for `MobileRelayBackend` (status/pull/push/offline/conflict/held/size bounds/`M10`)
//! and `RetryBackoffPolicy` / `is_retryable_relay_error`.

use oot_saves::relay::cli::RelayCliError;
use oot_saves::relay::envelope::{EnvelopeError, FailureClass};
use oot_saves::{
    is_retryable_mobile_error, is_retryable_relay_error, MobileHttpResponse,
    MobileHttpsRelayTransport, MobileRelayBackend, MobileRelayConfig, MobileRelayError,
    RelayBackend, RetryBackoffPolicy, RetryDecision, TransferMode, MAX_MOBILE_RESPONSE_BYTES,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

const GAME: &str = "oot-universal";

struct MockTransport {
    status_responses: VecDeque<Result<MobileHttpResponse, MobileRelayError>>,
    pull_responses: VecDeque<Result<MobileHttpResponse, MobileRelayError>>,
    push_responses: VecDeque<Result<MobileHttpResponse, MobileRelayError>>,
    status_calls: usize,
    pull_modes: Vec<TransferMode>,
    push_modes: Vec<TransferMode>,
}

impl MockTransport {
    fn new() -> Self {
        Self {
            status_responses: VecDeque::new(),
            pull_responses: VecDeque::new(),
            push_responses: VecDeque::new(),
            status_calls: 0,
            pull_modes: Vec::new(),
            push_modes: Vec::new(),
        }
    }
}

impl MobileHttpsRelayTransport for MockTransport {
    fn status(
        &mut self,
        _config: &MobileRelayConfig,
        _save_dir: &Path,
    ) -> Result<MobileHttpResponse, MobileRelayError> {
        self.status_calls += 1;
        self.status_responses
            .pop_front()
            .unwrap_or(Err(MobileRelayError::Offline))
    }

    fn pull(
        &mut self,
        _config: &MobileRelayConfig,
        _save_dir: &Path,
        mode: TransferMode,
    ) -> Result<MobileHttpResponse, MobileRelayError> {
        self.pull_modes.push(mode);
        self.pull_responses
            .pop_front()
            .unwrap_or(Err(MobileRelayError::Offline))
    }

    fn push(
        &mut self,
        _config: &MobileRelayConfig,
        _save_dir: &Path,
        mode: TransferMode,
    ) -> Result<MobileHttpResponse, MobileRelayError> {
        self.push_modes.push(mode);
        self.push_responses
            .pop_front()
            .unwrap_or(Err(MobileRelayError::Offline))
    }
}

fn abs_save_dir() -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(r"C:\Users\alice\AppData\Local\OOT-Universal\saves")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/var/mobile/Containers/Data/Application/secret-id/saves")
    }
}

fn side(revision: u64) -> Value {
    json!({"device": "ipad-pro", "time": "2026-12-17T10:00:00Z", "revision": revision})
}

fn status_body(
    would: &str,
    server: Option<u64>,
    local: Option<u64>,
    held: Option<Value>,
) -> Vec<u8> {
    json!({
        "ok": true,
        "command": "status",
        "data": {
            "game": GAME,
            "service": "https",
            "reachable": would != "offline",
            "would": would,
            "server": server.map(side),
            "local": local.map(side),
            "last_synced_revision": local,
            "local_changed": false,
            "message": "ok",
            "held": held
        }
    })
    .to_string()
    .into_bytes()
}

fn sync_body(command: &str, action: &str, revision: Option<u64>, held: Option<Value>) -> Vec<u8> {
    json!({
        "ok": true,
        "command": command,
        "data": {
            "game": GAME,
            "action": action,
            "revision": revision,
            "server": revision.map(side),
            "local": null,
            "backup": null,
            "counts": {"uploaded": 1, "downloaded": 0, "deleted": 0},
            "message": "ok",
            "held": held,
            "server_card": null,
            "local_card": null
        }
    })
    .to_string()
    .into_bytes()
}

#[test]
fn mobile_relay_config_validates_https_endpoint_and_game_id() {
    let ok = MobileRelayConfig::new("https://relay.example.com/v2/", GAME).unwrap();
    assert_eq!(ok.endpoint_url(), "https://relay.example.com/v2");
    assert_eq!(ok.game_id(), GAME);

    assert!(matches!(
        MobileRelayConfig::new("http://relay.example.com", GAME),
        Err(MobileRelayError::InvalidEndpoint(_))
    ));
    assert!(matches!(
        MobileRelayConfig::new("https://user:pass@relay.example.com", GAME),
        Err(MobileRelayError::InvalidEndpoint(_))
    ));
    assert!(matches!(
        MobileRelayConfig::new("https://relay.example.com/../etc", GAME),
        Err(MobileRelayError::InvalidEndpoint(_))
    ));
    assert!(matches!(
        MobileRelayConfig::new("https://", GAME),
        Err(MobileRelayError::InvalidEndpoint(_))
    ));
    assert!(matches!(
        MobileRelayConfig::new("https://relay.example.com", "BAD_ID!"),
        Err(MobileRelayError::InvalidGameId)
    ));
}

#[test]
fn mobile_relay_backend_status_pull_push_and_shared_status_cache() {
    let saves = abs_save_dir();
    let cfg = MobileRelayConfig::new("https://relay.example.com", GAME).unwrap();
    let mut transport = MockTransport::new();
    transport.status_responses.push_back(Ok(MobileHttpResponse {
        status_code: 200,
        body: status_body("pull", Some(9), Some(7), None),
    }));
    transport.pull_responses.push_back(Ok(MobileHttpResponse {
        status_code: 200,
        body: sync_body("pull", "pulled", Some(9), None),
    }));
    transport.push_responses.push_back(Ok(MobileHttpResponse {
        status_code: 200,
        body: sync_body("push", "pushed", Some(10), None),
    }));

    let mut backend = MobileRelayBackend::new(cfg, &saves, transport).unwrap();
    let local = backend.observe_local(&saves).unwrap();
    let remote = backend.observe_remote().unwrap();
    assert_eq!(local.as_deref(), Some("7"));
    assert!(remote.online);
    assert_eq!(remote.revision.as_deref(), Some("9"));
    assert_eq!(backend.transport().status_calls, 1);

    let pulled = backend.pull(&saves, TransferMode::Auto).unwrap();
    assert_eq!(pulled.revision, "9");
    let pushed = backend.push(&saves, TransferMode::KeepLocal).unwrap();
    assert_eq!(pushed.revision, "10");
    assert_eq!(backend.transport().pull_modes, vec![TransferMode::Auto]);
    assert_eq!(
        backend.transport().push_modes,
        vec![TransferMode::KeepLocal]
    );
}

#[test]
fn mobile_relay_backend_classifies_offline_conflict_held_auth_and_oversize() {
    let saves = abs_save_dir();
    let cfg = MobileRelayConfig::new("https://relay.example.com", GAME).unwrap();
    let mut transport = MockTransport::new();

    // 1. Offline (HTTP 503)
    transport.pull_responses.push_back(Ok(MobileHttpResponse {
        status_code: 503,
        body: Vec::new(),
    }));
    // 2. Conflict (HTTP 409 + conflict envelope)
    transport.pull_responses.push_back(Ok(MobileHttpResponse {
        status_code: 409,
        body: sync_body("pull", "conflict", None, None),
    }));
    // 3. Held (HTTP 423 + held envelope)
    transport.pull_responses.push_back(Ok(MobileHttpResponse {
        status_code: 423,
        body: sync_body(
            "pull",
            "held",
            None,
            Some(json!({"device": "steam-deck", "since": "2026-12-17T09:00:00Z"})),
        ),
    }));
    // 4. Unauthorized (HTTP 401)
    transport.push_responses.push_back(Ok(MobileHttpResponse {
        status_code: 401,
        body: Vec::new(),
    }));
    // 5. Oversize response (> 64 KiB)
    transport.push_responses.push_back(Ok(MobileHttpResponse {
        status_code: 200,
        body: vec![b'x'; MAX_MOBILE_RESPONSE_BYTES + 1],
    }));

    let mut backend = MobileRelayBackend::new(cfg, &saves, transport).unwrap();

    assert_eq!(
        backend.pull(&saves, TransferMode::Auto).unwrap_err(),
        MobileRelayError::Offline
    );
    assert_eq!(
        backend.pull(&saves, TransferMode::Auto).unwrap_err(),
        MobileRelayError::Conflict
    );
    assert_eq!(
        backend.pull(&saves, TransferMode::Auto).unwrap_err(),
        MobileRelayError::Held {
            device: "steam-deck".to_owned(),
            since: "2026-12-17T09:00:00Z".to_owned(),
        }
    );
    assert_eq!(
        backend.push(&saves, TransferMode::Auto).unwrap_err(),
        MobileRelayError::Unauthorized
    );
    let too_large = backend.push(&saves, TransferMode::Auto).unwrap_err();
    assert!(matches!(
        too_large,
        MobileRelayError::ResponseTooLarge { .. }
    ));

    // Wrong save dir error must not leak host path (M10)
    let wrong_err = backend
        .observe_local(Path::new("/tmp/other-secret-path"))
        .unwrap_err();
    assert_eq!(wrong_err, MobileRelayError::WrongSaveDir);
    assert!(!wrong_err.to_string().contains("other-secret-path"));
}

#[test]
fn retry_backoff_policy_bounds_and_error_classification() {
    let policy = RetryBackoffPolicy::new(4, 250, 1_000, 2);
    assert_eq!(policy.next_decision(0), RetryDecision::GiveUp);
    assert_eq!(
        policy.next_decision(1),
        RetryDecision::RetryAfter(Duration::from_millis(250))
    );
    assert_eq!(
        policy.next_decision(2),
        RetryDecision::RetryAfter(Duration::from_millis(500))
    );
    assert_eq!(
        policy.next_decision(3),
        RetryDecision::RetryAfter(Duration::from_millis(1_000))
    );
    assert_eq!(policy.next_decision(4), RetryDecision::GiveUp);
    assert_eq!(policy.next_decision(99), RetryDecision::GiveUp);

    // Overflow-safe saturation
    let huge = RetryBackoffPolicy::new(10, u64::MAX / 2, 5_000, 10);
    assert_eq!(
        huge.next_decision(5),
        RetryDecision::RetryAfter(Duration::from_millis(5_000))
    );

    // CLI error retryability
    assert!(is_retryable_relay_error(&RelayCliError::Offline));
    assert!(is_retryable_relay_error(&RelayCliError::Deferred));
    assert!(is_retryable_relay_error(&RelayCliError::Timeout));
    assert!(is_retryable_relay_error(&RelayCliError::Envelope(
        EnvelopeError::Failed {
            exit_code: 5,
            class: FailureClass::Server,
            code: "server".to_owned(),
            message: "unavailable".to_owned(),
        }
    )));
    assert!(!is_retryable_relay_error(&RelayCliError::Conflict));
    assert!(!is_retryable_relay_error(&RelayCliError::NotSetUp {
        code: "auth".to_owned(),
        message: "sign in".to_owned(),
    }));
    assert!(!is_retryable_relay_error(&RelayCliError::Held {
        device: "deck".to_owned(),
        since: "now".to_owned(),
    }));
    assert!(!is_retryable_relay_error(&RelayCliError::OutputTooLarge));

    // Mobile error retryability
    assert!(is_retryable_mobile_error(&MobileRelayError::Offline));
    assert!(is_retryable_mobile_error(&MobileRelayError::Timeout));
    assert!(is_retryable_mobile_error(&MobileRelayError::HttpStatus(
        503
    )));
    assert!(is_retryable_mobile_error(&MobileRelayError::HttpStatus(
        429
    )));
    assert!(!is_retryable_mobile_error(&MobileRelayError::Unauthorized));
    assert!(!is_retryable_mobile_error(&MobileRelayError::Conflict));
    assert!(!is_retryable_mobile_error(&MobileRelayError::HttpStatus(
        400
    )));

    // Combined helper
    assert_eq!(
        policy.decide_for_error(1, is_retryable_relay_error(&RelayCliError::Conflict)),
        RetryDecision::GiveUp
    );
    assert_eq!(
        policy.decide_for_error(1, is_retryable_relay_error(&RelayCliError::Offline)),
        RetryDecision::RetryAfter(Duration::from_millis(250))
    );
}
