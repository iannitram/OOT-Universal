//! Strict envelope codec tests. Every fixture is authored JSON written from the public
//! save-relay launcher contract; nothing here comes from a real save or game copy.

use oot_saves::relay::envelope::{
    decode, effective_game, Action, Command, Decision, Decoded, EnvelopeError, FailureClass,
    MAX_ENVELOPE_BYTES,
};
use serde_json::{json, Value};

const GAME: &str = "oot-universal";

fn side(revision: Value) -> Value {
    json!({"device": "deck-a", "time": "2026-12-01T10:00:00Z", "revision": revision})
}

fn sync_data(action: &str, revision: Value) -> Value {
    json!({
        "game": GAME,
        "action": action,
        "revision": revision,
        "server": side(json!(7)),
        "local": side(Value::Null),
        "backup": null,
        "counts": {"uploaded": 1, "downloaded": 2, "deleted": 0},
        "message": "ok",
        "held": null,
        "server_card": null,
        "local_card": null
    })
}

fn envelope(command: &str, data: Value) -> Vec<u8> {
    json!({"ok": true, "command": command, "data": data})
        .to_string()
        .into_bytes()
}

fn failure(command: &str, code: &str) -> Vec<u8> {
    json!({"ok": false, "command": command, "error": {"code": code, "message": "no"}})
        .to_string()
        .into_bytes()
}

fn status_data() -> Value {
    json!({
        "game": GAME,
        "service": "nextcloud",
        "reachable": true,
        "would": "pull",
        "server": side(json!(7)),
        "local": null,
        "last_synced_revision": 6,
        "local_changed": false,
        "message": "m"
    })
}

fn sync(bytes: &[u8], exit: i32, command: Command) -> Result<Decoded, EnvelopeError> {
    decode(bytes, exit, command, GAME)
}

#[test]
fn pulled_report_decodes_with_exit_zero() {
    let out = sync(
        &envelope("pull", sync_data("pulled", json!(7))),
        0,
        Command::Pull,
    )
    .unwrap();
    let Decoded::Sync(report) = out else { panic!() };
    assert_eq!(report.action, Action::Pulled);
    assert_eq!(report.revision, Some(7));
    assert_eq!(report.counts.downloaded, 2);
    assert_eq!(report.server.unwrap().revision, Some(7));
    assert!(report.local.is_none() || report.local.unwrap().revision.is_none());
}

#[test]
fn every_non_failing_action_matches_its_exit_code() {
    let mut held = sync_data("held", Value::Null);
    held["held"] = json!({"device": "deck-b", "since": "2026-12-01T09:00:00Z"});
    let cases: Vec<(&str, Value, i32, Command)> = vec![
        ("noop", sync_data("noop", json!(7)), 0, Command::Pull),
        ("adopted", sync_data("adopted", json!(7)), 0, Command::Push),
        ("pulled", sync_data("pulled", json!(7)), 0, Command::Pull),
        ("pushed", sync_data("pushed", json!(8)), 0, Command::Push),
        (
            "offline",
            sync_data("offline", Value::Null),
            0,
            Command::Pull,
        ),
        (
            "deferred",
            sync_data("deferred", Value::Null),
            0,
            Command::Push,
        ),
        (
            "conflict",
            sync_data("conflict", Value::Null),
            3,
            Command::Pull,
        ),
        ("held", held, 6, Command::Pull),
    ];
    for (name, data, exit, command) in cases {
        let cmd = if command == Command::Pull {
            "pull"
        } else {
            "push"
        };
        let out = sync(&envelope(cmd, data), exit, command);
        assert!(out.is_ok(), "{name}: {out:?}");
    }
}

#[test]
fn exit_code_disagreeing_with_action_is_rejected() {
    for (action, exit) in [("conflict", 0), ("conflict", 6), ("noop", 3), ("pulled", 6)] {
        let rev = if action == "pulled" || action == "noop" {
            json!(7)
        } else {
            Value::Null
        };
        let err = sync(
            &envelope("pull", sync_data(action, rev)),
            exit,
            Command::Pull,
        )
        .unwrap_err();
        assert!(
            matches!(err, EnvelopeError::ExitMismatch { .. }),
            "{action}/{exit}: {err:?}"
        );
    }
}

#[test]
fn success_envelope_with_failure_exit_and_the_reverse_are_rejected() {
    for exit in [1, 2, 4, 5] {
        let err = sync(
            &envelope("pull", sync_data("pulled", json!(7))),
            exit,
            Command::Pull,
        )
        .unwrap_err();
        assert!(matches!(err, EnvelopeError::ExitMismatch { .. }), "{exit}");
    }
    for exit in [0, 3, 6] {
        let err = sync(&failure("pull", "server_error"), exit, Command::Pull).unwrap_err();
        assert!(matches!(err, EnvelopeError::ExitMismatch { .. }), "{exit}");
    }
}

#[test]
fn failure_classes_follow_the_exit_code() {
    let cases = [
        ("io", 1, FailureClass::Local),
        ("usage", 2, FailureClass::Usage),
        ("not_set_up", 4, FailureClass::Auth),
        ("server_unreachable", 5, FailureClass::Server),
    ];
    for (code, exit, class) in cases {
        let err = sync(&failure("pull", code), exit, Command::Pull).unwrap_err();
        match err {
            EnvelopeError::Failed {
                exit_code,
                class: got,
                code: got_code,
                ..
            } => {
                assert_eq!((exit_code, got, got_code.as_str()), (exit, class, code));
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn known_error_code_on_the_wrong_exit_is_rejected() {
    let err = sync(&failure("pull", "not_set_up"), 5, Command::Pull).unwrap_err();
    assert!(matches!(err, EnvelopeError::ExitMismatch { .. }), "{err:?}");
}

#[test]
fn unexpected_exit_codes_are_rejected() {
    for exit in [-1, 7, 101, 255] {
        let err = sync(&failure("pull", "io"), exit, Command::Pull).unwrap_err();
        assert!(matches!(err, EnvelopeError::UnknownExitCode(_)), "{exit}");
    }
}

#[test]
fn wrong_game_is_rejected_including_slot_suffix() {
    let mut data = sync_data("pulled", json!(7));
    data["game"] = json!("other-game");
    let err = sync(&envelope("pull", data), 0, Command::Pull).unwrap_err();
    assert!(matches!(err, EnvelopeError::GameMismatch { .. }));

    let mut data = sync_data("pulled", json!(7));
    data["game"] = json!("oot-universal-slot-2");
    let err = sync(&envelope("pull", data), 0, Command::Pull).unwrap_err();
    assert!(matches!(err, EnvelopeError::GameMismatch { .. }));
}

#[test]
fn slot_identity_is_validated_and_suffixed() {
    assert_eq!(effective_game(GAME, None).unwrap(), "oot-universal");
    assert_eq!(
        effective_game(GAME, Some(3)).unwrap(),
        "oot-universal-slot-3"
    );
    assert_eq!(
        effective_game(GAME, Some(10)).unwrap(),
        "oot-universal-slot-10"
    );
    assert!(effective_game(GAME, Some(0)).is_err());
    assert!(effective_game(GAME, Some(11)).is_err());
    for bad in [
        "",
        "Upper",
        "-lead",
        "has space",
        "a/b",
        "con",
        "nul",
        "com0",
        "com1",
        "lpt0",
        "lpt9",
        &"a".repeat(65),
    ] {
        assert!(effective_game(bad, None).is_err(), "{bad:?}");
    }
    let mut data = sync_data("pulled", json!(7));
    data["game"] = json!("oot-universal-slot-2");
    let out = decode(
        &envelope("pull", data),
        0,
        Command::Pull,
        "oot-universal-slot-2",
    );
    assert!(out.is_ok());
}

#[test]
fn command_must_match_the_request() {
    let err = sync(
        &envelope("push", sync_data("pushed", json!(8))),
        0,
        Command::Pull,
    )
    .unwrap_err();
    assert!(matches!(err, EnvelopeError::CommandMismatch { .. }));
}

#[test]
fn action_impossible_for_the_command_is_rejected() {
    let err = sync(
        &envelope("pull", sync_data("deferred", Value::Null)),
        0,
        Command::Pull,
    )
    .unwrap_err();
    assert!(matches!(err, EnvelopeError::InvalidField { .. }), "{err:?}");
    let err = sync(
        &envelope("push", sync_data("offline", Value::Null)),
        0,
        Command::Push,
    )
    .unwrap_err();
    assert!(matches!(err, EnvelopeError::InvalidField { .. }), "{err:?}");
}

#[test]
fn pull_may_upload_and_push_may_download() {
    // Upstream plans a launch as a push when only local changed (or the server is
    // empty), and an exit as a pull when the local set is empty; both exit 0.
    let report = sync(
        &envelope("pull", sync_data("pushed", json!(8))),
        0,
        Command::Pull,
    )
    .unwrap();
    let Decoded::Sync(report) = report else {
        panic!()
    };
    assert_eq!(report.action, Action::Pushed);
    let report = sync(
        &envelope("push", sync_data("pulled", json!(8))),
        0,
        Command::Push,
    )
    .unwrap();
    let Decoded::Sync(report) = report else {
        panic!()
    };
    assert_eq!(report.action, Action::Pulled);
}

#[test]
fn revision_must_agree_with_the_action() {
    // offline and deferred never advance the synced revision.
    for (action, command, name) in [
        ("offline", Command::Pull, "pull"),
        ("deferred", Command::Push, "push"),
    ] {
        let err = sync(&envelope(name, sync_data(action, json!(7))), 0, command).unwrap_err();
        assert!(
            matches!(err, EnvelopeError::InvalidField { .. }),
            "{action}"
        );
    }
    let err = sync(
        &envelope("pull", sync_data("pulled", Value::Null)),
        0,
        Command::Pull,
    )
    .unwrap_err();
    assert!(matches!(err, EnvelopeError::InvalidField { .. }));
}

#[test]
fn held_action_requires_the_holder() {
    let err = sync(
        &envelope("pull", sync_data("held", Value::Null)),
        6,
        Command::Pull,
    )
    .unwrap_err();
    assert!(matches!(err, EnvelopeError::InvalidField { .. }), "{err:?}");
}

#[test]
fn missing_required_fields_fail_closed_even_when_nullable() {
    for field in [
        "game", "action", "revision", "server", "local", "backup", "counts", "message",
    ] {
        let mut data = sync_data("pulled", json!(7));
        data.as_object_mut().unwrap().remove(field);
        let err = sync(&envelope("pull", data), 0, Command::Pull).unwrap_err();
        assert!(
            matches!(err, EnvelopeError::MissingField { .. }),
            "{field}: {err:?}"
        );
    }
    for field in [
        "service",
        "reachable",
        "would",
        "server",
        "local",
        "last_synced_revision",
        "local_changed",
        "message",
    ] {
        let mut data = status_data();
        data.as_object_mut().unwrap().remove(field);
        let err = sync(&envelope("status", data), 0, Command::Status).unwrap_err();
        assert!(
            matches!(err, EnvelopeError::MissingField { .. }),
            "{field}: {err:?}"
        );
    }
    let mut data = sync_data("pulled", json!(7));
    data["server"].as_object_mut().unwrap().remove("revision");
    assert!(sync(&envelope("pull", data), 0, Command::Pull).is_err());
}

#[test]
fn unknown_fields_are_tolerated_but_wrong_types_are_not() {
    let mut data = sync_data("pulled", json!(7));
    data["future_field"] = json!({"x": 1});
    let mut value: Value = json!({"ok": true, "command": "pull", "data": data, "extra": 1});
    assert!(sync(value.to_string().as_bytes(), 0, Command::Pull).is_ok());

    value["data"]["revision"] = json!("7");
    assert!(matches!(
        sync(value.to_string().as_bytes(), 0, Command::Pull).unwrap_err(),
        EnvelopeError::InvalidField { .. }
    ));
    for bad in [json!(-1), json!(1.5), json!(1.0e30)] {
        value["data"]["revision"] = bad;
        assert!(sync(value.to_string().as_bytes(), 0, Command::Pull).is_err());
    }
    value["data"]["revision"] = json!(7);
    value["data"]["counts"]["uploaded"] = json!(u64::from(u32::MAX) + 1);
    assert!(sync(value.to_string().as_bytes(), 0, Command::Pull).is_err());
}

#[test]
fn data_and_error_are_mutually_exclusive() {
    let both = json!({"ok": true, "command": "pull", "data": sync_data("pulled", json!(7)),
        "error": {"code": "io", "message": "x"}});
    assert!(sync(both.to_string().as_bytes(), 0, Command::Pull).is_err());
    let both = json!({"ok": false, "command": "pull", "data": sync_data("pulled", json!(7)),
        "error": {"code": "io", "message": "x"}});
    assert!(sync(both.to_string().as_bytes(), 1, Command::Pull).is_err());
    let neither = json!({"ok": true, "command": "pull"});
    assert!(sync(neither.to_string().as_bytes(), 0, Command::Pull).is_err());
    let neither = json!({"ok": false, "command": "pull"});
    assert!(sync(neither.to_string().as_bytes(), 1, Command::Pull).is_err());
}

#[test]
fn status_decodes_and_only_exits_zero() {
    let out = sync(&envelope("status", status_data()), 0, Command::Status).unwrap();
    let Decoded::Status(status) = out else {
        panic!()
    };
    assert!(status.reachable);
    assert_eq!(status.would, Decision::Pull);
    assert_eq!(status.last_synced_revision, Some(6));
    assert!(!status.local_changed);
    assert!(status.held.is_none() && status.pending.is_none());

    for exit in [3, 6] {
        let err = sync(&envelope("status", status_data()), exit, Command::Status).unwrap_err();
        assert!(matches!(err, EnvelopeError::ExitMismatch { .. }), "{exit}");
    }
    let mut wrong = status_data();
    wrong["game"] = json!("nope");
    assert!(matches!(
        sync(&envelope("status", wrong), 0, Command::Status).unwrap_err(),
        EnvelopeError::GameMismatch { .. }
    ));
}

#[test]
fn status_reports_the_holder_and_unknown_decisions_are_rejected() {
    let mut data = status_data();
    data["held"] = json!({"device": "deck-b", "since": "2026-12-01T09:00:00Z"});
    let Decoded::Status(status) = sync(&envelope("status", data), 0, Command::Status).unwrap()
    else {
        panic!()
    };
    assert_eq!(status.held.unwrap().device, "deck-b");

    let mut data = status_data();
    data["would"] = json!("explode");
    assert!(sync(&envelope("status", data), 0, Command::Status).is_err());
}

#[test]
fn cards_are_decoded_strictly() {
    let mut data = sync_data("pulled", json!(7));
    data["server_card"] = json!({"format": 1, "device": "deck-a", "time": "2026-12-01T10:00:00Z",
        "playtime_secs": 90, "place": "Dungeon", "picture": null});
    let Decoded::Sync(report) = sync(&envelope("pull", data), 0, Command::Pull).unwrap() else {
        panic!()
    };
    let card = report.server_card.unwrap();
    assert_eq!(card.place.as_deref(), Some("Dungeon"));
    assert_eq!(card.playtime_secs, Some(90));

    let mut data = sync_data("pulled", json!(7));
    data["local_card"] = json!({"format": 1, "time": "t"});
    assert!(sync(&envelope("pull", data), 0, Command::Pull).is_err());
}

#[test]
fn size_bound_is_enforced_before_parsing() {
    assert_eq!(MAX_ENVELOPE_BYTES, 64 * 1024);
    let mut data = sync_data("pulled", json!(7));
    let base = envelope("pull", data.clone()).len();
    data["message"] = json!("x".repeat(MAX_ENVELOPE_BYTES - base + 10));
    let big = envelope("pull", data.clone());
    assert!(big.len() > MAX_ENVELOPE_BYTES);
    assert!(matches!(
        sync(&big, 0, Command::Pull).unwrap_err(),
        EnvelopeError::TooLarge { .. }
    ));
    // Exactly at the limit still parses ("ok" is two bytes, so pad by that much less).
    data["message"] = json!("x".repeat(MAX_ENVELOPE_BYTES - base + 2));
    let exact = envelope("pull", data);
    assert_eq!(exact.len(), MAX_ENVELOPE_BYTES);
    assert!(sync(&exact, 0, Command::Pull).is_ok());
}

#[test]
fn malformed_input_is_rejected() {
    let good = envelope("pull", sync_data("pulled", json!(7)));
    let mut trailing = good.clone();
    trailing.extend_from_slice(b"{}");
    let mut newline = good.clone();
    newline.push(b'\n');
    assert!(sync(&newline, 0, Command::Pull).is_ok());
    for bad in [
        b"".as_slice(),
        b"   ",
        b"not json",
        b"[]",
        b"null",
        b"{\"ok\":true}",
        b"\xff\xfe",
        trailing.as_slice(),
        &good[..good.len() / 2],
    ] {
        assert!(sync(bad, 0, Command::Pull).is_err(), "{bad:?}");
    }
    let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    assert!(sync(deep.as_bytes(), 0, Command::Pull).is_err());
}

#[test]
fn ok_must_be_a_boolean_and_failure_needs_code_and_message() {
    let bad = json!({"ok": "true", "command": "pull", "data": sync_data("pulled", json!(7))});
    assert!(sync(bad.to_string().as_bytes(), 0, Command::Pull).is_err());
    let bad = json!({"ok": false, "command": "pull", "error": {"message": "m"}});
    assert!(sync(bad.to_string().as_bytes(), 1, Command::Pull).is_err());
    let bad = json!({"ok": false, "command": "pull", "error": {"code": "", "message": "m"}});
    assert!(sync(bad.to_string().as_bytes(), 1, Command::Pull).is_err());
    let with_class = json!({"ok": false, "command": "pull",
        "error": {"code": "io", "message": "m", "class": "fatal"}});
    assert!(matches!(
        sync(with_class.to_string().as_bytes(), 1, Command::Pull).unwrap_err(),
        EnvelopeError::Failed { .. }
    ));
}
