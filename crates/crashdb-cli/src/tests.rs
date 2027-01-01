use std::io;

use crashdb::db::{DbError, Limit};
use crashdb::mark::MarkProblem;
use serde_json::{Value, json};

use super::{
    append_stderr, args::parse_bool, attach_mark_problem, complete_output, condition_value,
    db_error_response, format_iso8601, mark_problem_code, mark_problem_warning, parse_condition,
    parse_json_strict, read_bounded, version_line, warning_line,
};

#[test]
fn lists_program_name_and_version() {
    assert_eq!(
        version_line(),
        format!("crashdb {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn formats_iso8601_epoch_and_boundaries() {
    assert_eq!(format_iso8601(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_iso8601(1), "1970-01-01T00:00:01Z");
    assert_eq!(format_iso8601(86_399), "1970-01-01T23:59:59Z");
    assert_eq!(format_iso8601(86_400), "1970-01-02T00:00:00Z");
    assert_eq!(format_iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(format_iso8601(1_798_761_600), "2027-01-01T00:00:00Z");
}

#[test]
fn formats_iso8601_leap_day() {
    assert_eq!(format_iso8601(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(format_iso8601(951_868_800), "2000-03-01T00:00:00Z");
}

#[test]
fn formats_iso8601_century_boundaries() {
    assert_eq!(format_iso8601(4_107_456_000), "2100-02-28T00:00:00Z");
    assert_eq!(format_iso8601(4_107_542_400), "2100-03-01T00:00:00Z");
    assert_eq!(format_iso8601(7_263_216_000), "2200-03-01T00:00:00Z");
    assert_eq!(format_iso8601(10_418_889_600), "2300-03-01T00:00:00Z");
    assert_eq!(format_iso8601(13_574_563_200), "2400-02-29T00:00:00Z");
}

#[test]
fn formats_iso8601_extreme_value_without_loop() {
    assert_eq!(format_iso8601(u64::MAX), "584554051223-11-09T07:00:15Z");
}

#[test]
fn parses_json_without_duplicate_keys() {
    assert_eq!(
        parse_json_strict(r#"{"a": 1, "b": [true, null, "x"]}"#),
        Ok(json!({"a": 1, "b": [true, null, "x"]}))
    );
}

#[test]
fn rejects_duplicate_keys_at_every_level() {
    for input in [
        r#"{"get":"a","get":"b"}"#,
        r#"{"changes":[{"put":"k","value":"v","value":"w"}]}"#,
        r#"{"get":"a","\u0067et":"b"}"#,
    ] {
        let error = parse_json_strict(input).unwrap_err();
        assert!(error.starts_with("Duplicate key:"), "{input}: {error}");
    }
}

#[test]
fn strict_visitor_describes_expected_json() {
    struct CaptureDisplay;
    impl std::fmt::Display for CaptureDisplay {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            serde::de::Visitor::expecting(&super::StrictVisitor, f)
        }
    }
    let rendered = format!("{CaptureDisplay}");
    assert!(
        rendered.contains("without duplicate object keys"),
        "{rendered}"
    );
}

#[test]
fn decodes_surrogate_pairs_before_checking_duplicates() {
    let duplicate = parse_json_strict(r#"{"😀":1,"\uD83D\uDE00":2}"#).unwrap_err();
    assert!(duplicate.contains("Duplicate key"), "{duplicate}");
    let distinct = parse_json_strict(r#"{"uD83DuDE00":1,"\uD83D\uDE00":2}"#).unwrap();
    assert_eq!(distinct, json!({"uD83DuDE00": 1, "😀": 2}));
}

#[test]
fn rejects_invalid_json() {
    let error = parse_json_strict("{not json").unwrap_err();
    assert!(error.starts_with("Bad JSON:"), "{error}");
}

#[test]
fn parses_conditions() {
    let if_value = json!({"if_value": "expected"});
    let obj = if_value.as_object().unwrap();
    assert_eq!(
        parse_condition(obj, true, false).unwrap(),
        Some(crashdb::db::Condition::Value(b"expected".to_vec()))
    );
    let if_absent = json!({"if_absent": true});
    let obj = if_absent.as_object().unwrap();
    assert_eq!(
        parse_condition(obj, false, true).unwrap(),
        Some(crashdb::db::Condition::Absent)
    );
    let none = json!({});
    assert_eq!(
        parse_condition(none.as_object().unwrap(), false, false).unwrap(),
        None
    );
}

#[test]
fn rejects_false_or_non_boolean_if_absent() {
    for value in [json!(false), json!("true"), json!(1), json!(null)] {
        let map = json!({"if_absent": value});
        let error = parse_condition(map.as_object().unwrap(), false, true).unwrap_err();
        assert_eq!(
            error.get("error").and_then(Value::as_str),
            Some("invalid_request")
        );
    }
}

#[test]
fn rejects_non_string_if_value() {
    let map = json!({"if_value": 5});
    let error = parse_condition(map.as_object().unwrap(), true, false).unwrap_err();
    assert_eq!(
        error.get("error").and_then(Value::as_str),
        Some("invalid_request")
    );
}

#[test]
fn represents_condition_values() {
    assert_eq!(condition_value(None), Value::Null);
    assert_eq!(condition_value(Some(b"text")), json!("text"));
    assert_eq!(condition_value(Some(&[0xff])), json!({"not_text": true}));
}

#[test]
fn maps_all_db_errors_to_stable_codes() {
    assert_eq!(
        db_error_response(&DbError::GoalRequired),
        json!({
            "ok": false,
            "error": "goal_required",
            "message": "this database requires a goal. Nothing was written."
        })
    );
    assert_eq!(
        db_error_response(&DbError::DuplicateKey { key: b"k".to_vec() }),
        json!({
            "ok": false,
            "error": "invalid_request",
            "key": "k",
            "message": "key \"k\" appears more than once. Nothing was written."
        })
    );
    assert_eq!(
        db_error_response(&DbError::LimitExceeded {
            limit: Limit::KeyBytes,
            actual: 130
        }),
        json!({
            "ok": false,
            "error": "limit_exceeded",
            "message": "key has 130 bytes, the limit is 128 (2 over). Nothing was written."
        })
    );
    assert_eq!(
        db_error_response(&DbError::ConditionFailed {
            key: b"price/42".to_vec(),
            expected: Some(b"69".to_vec()),
            actual: Some(b"65".to_vec())
        }),
        json!({
            "ok": false,
            "error": "condition_failed",
            "key": "price/42",
            "expected": "69",
            "actual": "65",
            "message": "The value has changed. Nothing was written."
        })
    );
    assert_eq!(
        db_error_response(&DbError::ConditionFailed {
            key: b"k".to_vec(),
            expected: None,
            actual: Some(vec![0xff])
        }),
        json!({
            "ok": false,
            "error": "condition_failed",
            "key": "k",
            "expected": null,
            "actual": {"not_text": true},
            "message": "The value has changed. Nothing was written."
        })
    );
}

#[test]
fn maps_remaining_db_errors_to_stable_codes() {
    assert_eq!(
        db_error_response(&DbError::ReservedKey {
            key: b"_history/x".to_vec()
        }),
        json!({
            "ok": false,
            "error": "reserved_key",
            "key": "_history/x",
            "message": "key \"_history/x\" is under _history/; history is written only by the database. Nothing was written."
        })
    );
    assert_eq!(
        db_error_response(&DbError::ReadOnly),
        json!({
            "ok": false,
            "error": "read_only",
            "message": "the database stopped accepting writes after a disk error; open it again"
        })
    );
    assert_eq!(
        db_error_response(&DbError::CommitUnknown(io::Error::other("boom"))),
        json!({
            "ok": false,
            "error": "commit_unknown",
            "message": "the disk failed during commit (boom): the change may or may not be saved. Open the database again and check before retrying"
        })
    );
    assert_eq!(
        db_error_response(&DbError::History(
            crashdb::history::HistoryError::InvalidUtf8
        )),
        json!({
            "ok": false,
            "error": "not_text",
            "message": "Stored history goal is not valid UTF-8"
        })
    );
    assert_eq!(
        db_error_response(&DbError::MissingJournal),
        json!({
            "ok": false,
            "error": "storage_error",
            "message": "the journal data.wal is missing"
        })
    );
    assert_eq!(
        db_error_response(&DbError::Io(io::Error::other("disk full"))),
        json!({
            "ok": false,
            "error": "storage_error",
            "message": "disk error: disk full"
        })
    );
}

#[test]
fn describes_mark_problems() {
    assert_eq!(mark_problem_code(MarkProblem::Missing), "missing");
    assert_eq!(mark_problem_code(MarkProblem::Damaged), "damaged");
    assert_eq!(
        mark_problem_code(MarkProblem::Unreadable(io::ErrorKind::PermissionDenied)),
        "unreadable: PermissionDenied"
    );
    assert_eq!(
        mark_problem_warning(MarkProblem::Missing, true),
        "warning: confirmation mark was missing; a new mark was written"
    );
    assert_eq!(
        mark_problem_warning(MarkProblem::Damaged, true),
        "warning: confirmation mark was damaged; the mark was rewritten"
    );
    assert_eq!(
        mark_problem_warning(
            MarkProblem::Unreadable(io::ErrorKind::PermissionDenied),
            true
        ),
        "warning: confirmation mark could not be read (PermissionDenied); the mark was rewritten"
    );
    assert_eq!(
        mark_problem_warning(MarkProblem::Missing, false),
        "warning: confirmation mark was missing (open failed before repair completed)"
    );
    assert_eq!(
        mark_problem_warning(MarkProblem::Damaged, false),
        "warning: confirmation mark was damaged (open failed before repair completed)"
    );
    assert_eq!(
        mark_problem_warning(
            MarkProblem::Unreadable(io::ErrorKind::PermissionDenied),
            false
        ),
        "warning: confirmation mark could not be read (PermissionDenied) (open failed before repair completed)"
    );
    assert_eq!(warning_line(None, true), "");
    assert_eq!(
        warning_line(Some(MarkProblem::Missing), true),
        "warning: confirmation mark was missing; a new mark was written"
    );
    assert_eq!(
        warning_line(Some(MarkProblem::Missing), false),
        "warning: confirmation mark was missing (open failed before repair completed)"
    );
    assert_eq!(append_stderr(String::new(), "warn"), "warn");
    assert_eq!(append_stderr("error".to_owned(), ""), "error");
    assert_eq!(append_stderr("error".to_owned(), "warn"), "error\nwarn");
}

#[test]
fn parses_booleans_and_reports_accepted_forms() {
    for value in ["true", "1", "yes"] {
        assert_eq!(parse_bool(value), Ok(true));
    }
    for value in ["false", "0", "no"] {
        assert_eq!(parse_bool(value), Ok(false));
    }
    let error = parse_bool("maybe").unwrap_err();
    assert!(error.contains("true/false"), "{error}");
    assert!(error.contains("yes/no"), "{error}");
    assert!(error.contains("1/0"), "{error}");
}

#[test]
fn attaches_mark_problem_only_when_present() {
    let response = json!({"ok": true});
    assert_eq!(
        attach_mark_problem(response.clone(), None),
        json!({"ok": true})
    );
    assert_eq!(
        attach_mark_problem(response, Some(MarkProblem::Missing)),
        json!({"ok": true, "mark_problem": "missing"})
    );
}

#[test]
fn maps_stdout_write_results_to_exit_codes() {
    assert_eq!(complete_output(Ok(()), true, ""), (0, None));
    assert_eq!(
        complete_output(Ok(()), true, "warn"),
        (0, Some("warn".to_owned()))
    );
    assert_eq!(complete_output(Ok(()), false, ""), (1, None));
    assert_eq!(
        complete_output(Ok(()), false, "err"),
        (1, Some("err".to_owned()))
    );
    assert_eq!(
        complete_output(
            Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            true,
            "warn"
        ),
        (0, None)
    );
    assert_eq!(
        complete_output(
            Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            false,
            "warn"
        ),
        (1, None)
    );
    let (code, message) = complete_output(Err(io::Error::other("disk full")), true, "warn");
    assert_eq!(code, 1);
    assert_eq!(
        message.as_deref(),
        Some("failed to write output: disk full\nwarn")
    );
}

#[test]
fn read_bounded_accepts_exact_limit_and_rejects_one_byte_over() {
    let ok = read_bounded(&b"12345"[..], 5, "from stdin").unwrap();
    assert_eq!(ok, "12345");

    let err = read_bounded(&b"123456"[..], 5, "from stdin").unwrap_err();
    assert_eq!(err, "request from stdin exceeds maximum size of 5 bytes");

    let err = read_bounded(&[0xff_u8; 6][..], 5, "file req.json").unwrap_err();
    assert_eq!(err, "request file req.json exceeds maximum size of 5 bytes");

    let err = read_bounded(&[0xff_u8; 5][..], 5, "from stdin").unwrap_err();
    assert!(
        err.starts_with("failed to read request from stdin:"),
        "{err}"
    );
}
