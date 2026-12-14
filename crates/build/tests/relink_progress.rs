use oot_build_probe::relink_progress::{
    parse_progress_line, ProgressEvent, RelinkStage, MAX_LOG_TEXT_BYTES, MAX_PROGRESS_LINE_BYTES,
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
    assert_eq!(parse("@@done /srv/fixture/out\r"), ProgressEvent::Done);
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

#[test]
fn unix_path_with_spaces_is_fully_redacted() {
    let event = parse(
        "@@error Your copy of the game was not found at /home/fixture/My Games/Ocarina of Time (USA).nup.",
    );
    match event {
        ProgressEvent::Error { text } => {
            for leaked in ["fixture", "Games", "Ocarina", "Time", "USA", "nup"] {
                assert!(
                    !text.contains(leaked),
                    "path fragment {leaked} leaked: {text}"
                );
            }
            assert_eq!(text, "Your copy of the game was not found at <path>");
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn windows_path_with_spaces_is_fully_redacted() {
    let event =
        parse("@@error The folder D:\\fixture\\My Games\\Zelda OoT.nup does not hold a game");
    match event {
        ProgressEvent::Error { text } => {
            for leaked in ["fixture", "Games", "Zelda", "OoT", "nup", "hold"] {
                assert!(
                    !text.contains(leaked),
                    "path fragment {leaked} leaked: {text}"
                );
            }
            assert_eq!(text, "The folder <path>");
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn exception_text_with_user_home_path_with_space_is_redacted() {
    let event = parse(
        "@@error The builder stopped on an error it did not expect: FileNotFoundError: [Errno 2] No such file or directory: 'C:\\Users\\Jane Doe'",
    );
    match event {
        ProgressEvent::Error { text } => {
            assert!(!text.contains("Jane"), "name leaked: {text}");
            assert!(!text.contains("Doe"), "surname leaked: {text}");
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn plain_log_line_with_spaced_path_is_redacted() {
    let event = parse("cannot read /home/fixture/Save Folder/slot one.bin");
    match event {
        ProgressEvent::Log { text } => {
            assert_eq!(text, "cannot read <path>");
        }
        other => panic!("expected Log, got {other:?}"),
    }
}

#[test]
fn log_text_bound_is_512_bytes_on_a_char_boundary() {
    // One ASCII byte, then 2-byte characters: byte 512 falls inside a character,
    // so the bound must walk back to the previous boundary (511 bytes).
    let line = format!("a{}", "é".repeat(600));
    let event = parse(&line);
    let text = log_text(&event);
    assert!(text.len() <= MAX_LOG_TEXT_BYTES, "len {}", text.len());
    assert_eq!(text.len(), 511);
    assert!(text.starts_with('a'));
    assert!(text[1..].chars().all(|c| c == 'é'));
}

#[test]
fn done_and_error_without_their_argument_are_log_lines() {
    assert_eq!(log_text(&parse("@@done")), "@@done");
    assert_eq!(log_text(&parse("@@done ")), "@@done ");
    assert_eq!(log_text(&parse("@@error")), "@@error");
    assert_eq!(log_text(&parse("@@error ")), "@@error ");
}

#[test]
fn otherwise_valid_overlong_protocol_lines_are_log_not_protocol() {
    let padding = "x".repeat(MAX_PROGRESS_LINE_BYTES);
    for line in [
        format!("@@done {padding}"),
        format!("@@stage read {padding}"),
        format!("@@error {padding}"),
        format!("progress 0.5 {padding}"),
    ] {
        let event = parse(&line);
        let text = log_text(&event);
        assert!(text.len() <= MAX_LOG_TEXT_BYTES, "len {}", text.len());
        assert!(
            text.starts_with('@') || text.starts_with("progress"),
            "{text}"
        );
    }
    // Exactly at the bound the line is still protocol.
    let at_bound = format!("@@done {}", "x".repeat(MAX_PROGRESS_LINE_BYTES - 7));
    assert_eq!(at_bound.len(), MAX_PROGRESS_LINE_BYTES);
    assert_eq!(parse(&at_bound), ProgressEvent::Done);
}

#[test]
fn overlong_spaced_input_is_cut_before_it_is_split() {
    // 8 MiB of one-letter words must give the bounded log text.
    let line = "a ".repeat(4 * 1024 * 1024);
    let event = parse(&line);
    assert_eq!(log_text(&event).len(), MAX_LOG_TEXT_BYTES);
}

#[test]
fn path_word_split_by_the_length_cut_is_still_redacted() {
    // The first component of a relative or `~user` path must not survive the cut.
    for (pad, word) in [
        (MAX_LOG_TEXT_BYTES - 7, "~jdoeuser/game.nup"),
        (MAX_LOG_TEXT_BYTES - 7, "jdoeuser/Documents/game.nup"),
        (MAX_LOG_TEXT_BYTES - 7, "C:\\Users\\jdoe\\game.nup"),
        (MAX_LOG_TEXT_BYTES - 8, "jdoeuser/x"),
    ] {
        let line = format!("@@error {} {word}", "x".repeat(pad));
        let text = match parse(&line) {
            ProgressEvent::Error { text } => text,
            other => panic!("expected Error, got {other:?}"),
        };
        assert!(text.ends_with(" <path>"), "{text}");
        assert!(!text.contains("jdoe") && !text.contains("C:"), "{text}");
        assert!(text.len() <= MAX_LOG_TEXT_BYTES);
    }
    // A split word that is not a path is kept as far as the bound allows.
    let line = format!("@@error {} plainword", "x".repeat(MAX_LOG_TEXT_BYTES - 6));
    match parse(&line) {
        ProgressEvent::Error { text } => assert!(
            text.ends_with(" plain") && !text.contains("<path>"),
            "{text}"
        ),
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn path_marker_is_never_cut_by_the_length_bound() {
    for pad in (MAX_LOG_TEXT_BYTES - 12)..MAX_LOG_TEXT_BYTES {
        for tail in ["a/b", "/", "jdoe/x", "~jdoe/game.nup", "C:\\x"] {
            let pad_text = "x".repeat(pad);
            for line in [
                format!("@@error {pad_text} {tail}"),
                format!("{pad_text} {tail}"),
            ] {
                let text = match parse(&line) {
                    ProgressEvent::Error { text } | ProgressEvent::Log { text } => text,
                    other => panic!("expected Error or Log, got {other:?}"),
                };
                assert!(text.ends_with(" <path>"), "pad {pad} tail {tail}: {text}");
                assert!(text.len() <= MAX_LOG_TEXT_BYTES, "pad {pad}");
                assert!(!text.contains("jdoe"), "{text}");
            }
        }
    }
}
