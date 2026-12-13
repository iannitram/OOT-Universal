use oot_build_probe::relink_progress::{
    parse_progress_line, ProgressEvent, RelinkStage, MAX_PROGRESS_LINE_BYTES,
};

fn parse(line: &str) -> ProgressEvent {
    parse_progress_line(line)
}

fn log_text(event: &ProgressEvent) -> &str {
    match event {
        ProgressEvent::Log { text } => text,
        other => panic!("expected Log, got {other:?}"),
    }
}

#[test]
fn stage_lines_map_to_each_pinned_stage_with_text() {
    assert_eq!(
        parse("@@stage read Reading your game files"),
        ProgressEvent::Stage {
            stage: RelinkStage::Read,
            text: "Reading your game files".to_owned(),
        }
    );
    assert_eq!(
        parse("@@stage lift Lifting the code"),
        ProgressEvent::Stage {
            stage: RelinkStage::Lift,
            text: "Lifting the code".to_owned(),
        }
    );
    assert_eq!(
        parse("@@stage compile Compiling"),
        ProgressEvent::Stage {
            stage: RelinkStage::Compile,
            text: "Compiling".to_owned(),
        }
    );
    assert_eq!(
        parse("@@stage finish Finishing"),
        ProgressEvent::Stage {
            stage: RelinkStage::Finish,
            text: "Finishing".to_owned(),
        }
    );
}

#[test]
fn stage_without_text_has_empty_text() {
    assert_eq!(
        parse("@@stage read"),
        ProgressEvent::Stage {
            stage: RelinkStage::Read,
            text: String::new(),
        }
    );
}

#[test]
fn unknown_stage_id_is_log_only() {
    assert!(matches!(
        parse("@@stage bake Baking"),
        ProgressEvent::Log { .. }
    ));
}

#[test]
fn at_progress_line_reads_a_fraction() {
    assert_eq!(
        parse("@@progress 0.5"),
        ProgressEvent::Progress { fraction: 0.5 }
    );
    assert_eq!(
        parse("@@progress 0.000"),
        ProgressEvent::Progress { fraction: 0.0 }
    );
}

#[test]
fn at_progress_fraction_is_clamped_to_unit_range() {
    assert_eq!(
        parse("@@progress 1.5"),
        ProgressEvent::Progress { fraction: 1.0 }
    );
    assert_eq!(
        parse("@@progress -1"),
        ProgressEvent::Progress { fraction: 0.0 }
    );
}

#[test]
fn non_finite_fractions_are_rejected_as_log() {
    for line in [
        "@@progress nan",
        "@@progress NaN",
        "@@progress inf",
        "@@progress -inf",
        "progress nan Compiling",
        "progress inf Compiling",
    ] {
        assert!(
            matches!(parse(line), ProgressEvent::Log { .. }),
            "non-finite line was not log-only: {line}"
        );
    }
}

#[test]
fn malformed_progress_lines_are_log_only() {
    assert!(matches!(parse("@@progress"), ProgressEvent::Log { .. }));
    assert!(matches!(
        parse("@@progress 0.5 extra"),
        ProgressEvent::Log { .. }
    ));
    assert!(matches!(
        parse("@@progress half"),
        ProgressEvent::Log { .. }
    ));
}

#[test]
fn step_progress_line_carries_share_and_text() {
    assert_eq!(
        parse("progress 0.250 Compiling"),
        ProgressEvent::Step {
            fraction: 0.25,
            text: "Compiling".to_owned(),
        }
    );
}

#[test]
fn step_progress_line_clamps_and_keeps_empty_text() {
    assert_eq!(
        parse("progress 1 The game is ready"),
        ProgressEvent::Step {
            fraction: 1.0,
            text: "The game is ready".to_owned(),
        }
    );
    assert_eq!(
        parse("progress 2.0 Over"),
        ProgressEvent::Step {
            fraction: 1.0,
            text: "Over".to_owned(),
        }
    );
}

#[test]
fn error_line_keeps_the_compiler_message() {
    assert_eq!(
        parse("@@error compile failed: undefined symbol"),
        ProgressEvent::Error {
            text: "compile failed: undefined symbol".to_owned(),
        }
    );
}

#[test]
fn times_line_reads_total_compile_and_previous() {
    assert_eq!(
        parse("@@times 120.5 98.0 110.25"),
        ProgressEvent::Times {
            total_secs: 120.5,
            compile_secs: 98.0,
            previous_secs: Some(110.25),
        }
    );
}

#[test]
fn times_line_with_minus_one_has_no_previous() {
    assert_eq!(
        parse("@@times 120 98 -1"),
        ProgressEvent::Times {
            total_secs: 120.0,
            compile_secs: 98.0,
            previous_secs: None,
        }
    );
}

#[test]
fn times_line_rejects_non_finite_and_negative_values() {
    for line in [
        "@@times nan 1 -1",
        "@@times 1 inf -1",
        "@@times -5 1 -1",
        "@@times 1 2",
    ] {
        assert!(
            matches!(parse(line), ProgressEvent::Log { .. }),
            "bad times line was not log-only: {line}"
        );
    }
}

#[test]
fn done_line_never_exposes_the_folder() {
    assert_eq!(parse("@@done /srv/fixture/build/out"), ProgressEvent::Done);
    assert_eq!(parse("@@done"), ProgressEvent::Done);
    assert_eq!(parse("@@done D:\\fixture\\out"), ProgressEvent::Done);
}

#[test]
fn absolute_paths_in_error_text_are_redacted() {
    let event = parse("@@error cannot read /srv/fixture/game/main.npdm");
    match event {
        ProgressEvent::Error { text } => {
            assert!(!text.contains("/srv/fixture"), "host path leaked: {text}");
            assert!(text.starts_with("cannot read "), "{text}");
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn windows_paths_in_step_text_are_redacted() {
    let event = parse("progress 0.100 Copying D:\\fixture\\game");
    match event {
        ProgressEvent::Step { text, .. } => {
            assert!(!text.contains("fixture"), "host path leaked: {text}");
            assert!(text.starts_with("Copying "), "{text}");
        }
        other => panic!("expected Step, got {other:?}"),
    }
}

#[test]
fn unknown_lines_are_log_only() {
    for line in [
        "",
        "some compiler chatter",
        "@@plan 3 10",
        "@@file main.c 1.2 new",
        "@@eta 40",
        "@@check ok fine",
    ] {
        assert!(
            matches!(parse(line), ProgressEvent::Log { .. }),
            "unknown line was not log-only: {line:?}"
        );
    }
}

#[test]
fn trailing_line_endings_are_ignored() {
    assert_eq!(parse("@@done\r"), ProgressEvent::Done);
    assert_eq!(
        parse("@@progress 0.5\r\n"),
        ProgressEvent::Progress { fraction: 0.5 }
    );
}

#[test]
fn overlong_lines_are_never_parsed_as_protocol() {
    let padding = "x".repeat(MAX_PROGRESS_LINE_BYTES);
    let line = format!("@@progress 0.5 {padding}");
    let event = parse(&line);
    let text = log_text(&event);
    assert!(
        text.len() <= MAX_PROGRESS_LINE_BYTES,
        "log text not bounded: {}",
        text.len()
    );
}

#[test]
fn overlong_log_text_is_truncated_on_a_char_boundary() {
    let line = "é".repeat(MAX_PROGRESS_LINE_BYTES);
    let event = parse(&line);
    let text = log_text(&event);
    assert!(text.len() <= MAX_PROGRESS_LINE_BYTES);
    assert!(text.chars().all(|c| c == 'é'));
}
