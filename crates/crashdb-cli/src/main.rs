use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

use crashdb::db::{Condition, Database, DbError, Transaction};
use crashdb::disk::RealFs;
use crashdb::format::Settings;
use crashdb::history::HistoryAnswer;
use crashdb::mark::MarkProblem;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value, json};

const USAGE: &str = r#"
crashdb-cli — command-line interface for crashdb

Usage:
  crashdb-cli --version
  crashdb-cli create <dir> [--require-goal <bool>] [--history-len <n>]
  crashdb-cli <dir> '<json request>'
  crashdb-cli <dir> check
  crashdb-cli <dir> settings [--require-goal <bool>] [--history-len <n>]

Requests (JSON, see docs/decisions/0012-agent-request-format.md):
  Write: {"goal": "...", "changes": [{"put": "k", "value": "v", "if_value": "x"}, {"delete": "k2"}]}
  Read:  {"get": "key"}
  Scan:  {"scan": {"from": "a", "to": "b"}}
  History: {"history": "key"}

Exit status is 0 when ok is true or a command succeeds, 1 otherwise.
"#;

enum CliError {
    Json(String),
    Human(String),
}

fn version_line() -> String {
    format!("crashdb {}", crashdb::VERSION)
}

fn write_line(mut writer: impl Write, line: &str) -> io::Result<()> {
    writeln!(writer, "{line}")
}

fn main() -> ExitCode {
    let Ok(args): Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect()
    else {
        let result = write_line(io::stderr().lock(), "error: argument is not valid UTF-8");
        if result.is_err() {
            return ExitCode::FAILURE;
        }
        return ExitCode::FAILURE;
    };
    match run(&args) {
        Ok(output) => match write_line(io::stdout().lock(), &output) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
            Err(err) => {
                let _ignored = write_line(io::stderr().lock(), &format!("error: {err}"));
                ExitCode::FAILURE
            }
        },
        Err(CliError::Json(response)) => {
            let result = write_line(io::stdout().lock(), &response);
            if let Err(err) = result
                && err.kind() != io::ErrorKind::BrokenPipe
            {
                let _ignored = write_line(io::stderr().lock(), &format!("error: {err}"));
            }
            ExitCode::FAILURE
        }
        Err(CliError::Human(message)) => {
            let result = write_line(io::stderr().lock(), &message);
            if let Err(err) = result {
                let _ignored = write_line(io::stderr().lock(), &format!("error: {err}"));
            }
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<String, CliError> {
    let Some(first) = args.first() else {
        return Err(CliError::Human(USAGE.to_owned()));
    };
    match first.as_str() {
        "--version" | "-V" => Ok(version_line()),
        "create" => cmd_create(args),
        _ => {
            let Some(second) = args.get(1) else {
                return Err(CliError::Human(USAGE.to_owned()));
            };
            match second.as_str() {
                "check" => cmd_check(args),
                "settings" => cmd_settings(args),
                _ => cmd_request(args),
            }
        }
    }
}

fn parse_bool(s: &str) -> Result<bool, String> {
    match s {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!("invalid boolean: {s} (expected true/false)")),
    }
}

fn parse_flags(args: &[String], start: usize, settings: &mut Settings) -> Result<bool, String> {
    let mut changed = false;
    let mut i = start;
    while i < args.len() {
        let Some(arg) = args.get(i) else {
            break;
        };
        match arg.as_str() {
            "--require-goal" => {
                let Some(val) = args.get(i.saturating_add(1)) else {
                    return Err("--require-goal: missing value".to_owned());
                };
                settings.require_goal = parse_bool(val)?;
                changed = true;
                i = i.saturating_add(2);
            }
            "--history-len" => {
                let Some(val) = args.get(i.saturating_add(1)) else {
                    return Err("--history-len: missing value".to_owned());
                };
                settings.history_len = val
                    .parse()
                    .map_err(|e| format!("--history-len: invalid number: {val}: {e}"))?;
                changed = true;
                i = i.saturating_add(2);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(changed)
}

fn cmd_create(args: &[String]) -> Result<String, CliError> {
    let Some(dir) = args.get(1) else {
        return Err(CliError::Human(
            "create: missing directory argument\n\n".to_owned() + USAGE,
        ));
    };
    let mut settings = Settings::default();
    let _changed =
        parse_flags(args, 2, &mut settings).map_err(|e| CliError::Human(format!("create: {e}")))?;
    let disk = RealFs::new(dir).map_err(|e| CliError::Human(format!("create: {e}")))?;
    let _db =
        Database::create(&disk, settings).map_err(|e| CliError::Human(format!("create: {e}")))?;
    Ok(format!("Database created at {dir}"))
}

fn emit_mark_warning(problem: Option<MarkProblem>) -> Result<(), CliError> {
    let Some(problem) = problem else {
        return Ok(());
    };
    write_line(io::stderr().lock(), &format!("warning: {problem}"))
        .map_err(|err| CliError::Human(format!("cannot write warning: {err}")))
}

fn cmd_check(args: &[String]) -> Result<String, CliError> {
    let Some(dir) = args.first() else {
        return Err(CliError::Human(
            "check: missing directory argument\n\n".to_owned() + USAGE,
        ));
    };
    if args.len() > 2 {
        let Some(extra) = args.get(2) else {
            return Err(CliError::Human("check: unexpected argument".to_owned()));
        };
        return Err(CliError::Human(format!(
            "check: unexpected argument: {extra}"
        )));
    }
    let disk = RealFs::new(dir).map_err(|e| CliError::Human(format!("check: {e}")))?;
    let mut db = Database::open(&disk).map_err(|e| CliError::Human(format!("check: {e}")))?;
    emit_mark_warning(db.mark_problem())?;
    db.check()
        .map_err(|e| CliError::Human(format!("check: {e}")))?;
    Ok("OK".to_owned())
}

fn cmd_settings(args: &[String]) -> Result<String, CliError> {
    let Some(dir) = args.first() else {
        return Err(CliError::Human(
            "settings: missing directory argument\n\n".to_owned() + USAGE,
        ));
    };
    let disk = RealFs::new(dir).map_err(|e| CliError::Human(format!("settings: {e}")))?;
    let mut db = Database::open(&disk).map_err(|e| CliError::Human(format!("settings: {e}")))?;
    emit_mark_warning(db.mark_problem())?;
    let current = db.superblock().settings;
    let mut new_settings = current;
    let changed = parse_flags(args, 2, &mut new_settings)
        .map_err(|e| CliError::Human(format!("settings: {e}")))?;
    if changed {
        db.set_settings(new_settings)
            .map_err(|e| CliError::Human(format!("settings: {e}")))?;
        Ok(format!(
            "Settings updated: require_goal={}, history_len={}",
            new_settings.require_goal, new_settings.history_len
        ))
    } else {
        Ok(format!(
            "Current settings: require_goal={}, history_len={}",
            current.require_goal, current.history_len
        ))
    }
}

struct UniqueValue(Value);

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = UniqueValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::Bool(value)))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::Number(Number::from(value))))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::Number(Number::from(value))))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        match Number::from_f64(value) {
            Some(number) => Ok(UniqueValue(Value::Number(number))),
            None => Err(E::custom("number out of range")),
        }
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::String(value.to_owned())))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::String(value)))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::Null))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(UniqueValue(value)) = seq.next_element::<UniqueValue>()? {
            items.push(value);
        }
        Ok(UniqueValue(Value::Array(items)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(de::Error::custom(format!("Duplicate key: {key:?}")));
            }
            let UniqueValue(value) = map.next_value::<UniqueValue>()?;
            let _old = object.insert(key, value);
        }
        Ok(UniqueValue(Value::Object(object)))
    }
}

impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueVisitor)
    }
}

fn parse_request(request_str: &str) -> Result<Value, String> {
    match serde_json::from_str::<UniqueValue>(request_str) {
        Ok(UniqueValue(value)) => Ok(value),
        Err(err) => {
            let text = err.to_string();
            if text.contains("Duplicate key") {
                Err(text)
            } else {
                Err(format!("Bad JSON: {text}"))
            }
        }
    }
}

fn invalid_request(message: impl Into<String>) -> CliError {
    CliError::Json(
        json!({
            "ok": false,
            "error": "invalid_request",
            "message": message.into()
        })
        .to_string(),
    )
}

fn cmd_request(args: &[String]) -> Result<String, CliError> {
    let Some(dir) = args.first() else {
        return Err(CliError::Human(USAGE.to_owned()));
    };
    let Some(request_str) = args.get(1) else {
        return Err(CliError::Human(
            "missing JSON request\n\n".to_owned() + USAGE,
        ));
    };
    if args.len() > 2 {
        let Some(extra) = args.get(2) else {
            return Err(CliError::Human("unexpected argument".to_owned()));
        };
        return Err(CliError::Human(format!("unexpected argument: {extra}")));
    }
    let request = parse_request(request_str).map_err(invalid_request)?;
    let disk = match RealFs::new(dir) {
        Ok(d) => d,
        Err(e) => {
            return Err(CliError::Json(
                json!({
                    "ok": false,
                    "error": "storage_error",
                    "message": e.to_string()
                })
                .to_string(),
            ));
        }
    };
    let mut db = match Database::open(&disk) {
        Ok(db) => db,
        Err(e) => {
            return Err(CliError::Json(db_error_response(&e).to_string()));
        }
    };
    emit_mark_warning(db.mark_problem())?;
    let response = handle_request(&mut db, &request);
    let text = response.to_string();
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(text)
    } else {
        Err(CliError::Json(text))
    }
}

fn handle_request(db: &mut Database<crashdb::disk::RealFile>, request: &Value) -> Value {
    let Some(obj) = request.as_object() else {
        return error_response("invalid_request", "Request must be a JSON object");
    };
    if obj.contains_key("get") {
        return handle_get(db, obj);
    }
    if obj.contains_key("scan") {
        return handle_scan(db, obj);
    }
    if obj.contains_key("history") {
        return handle_history(db, obj);
    }
    if obj.contains_key("changes") || obj.contains_key("goal") {
        return handle_write(db, obj);
    }
    error_response(
        "invalid_request",
        "Unknown request type. Expected get, scan, history, or a write with changes.",
    )
}

fn validate_fields(obj: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<(), Value> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(error_response(
                "invalid_request",
                &format!("Unknown field: {key:?}"),
            ));
        }
    }
    Ok(())
}

fn handle_get(
    db: &mut Database<crashdb::disk::RealFile>,
    obj: &serde_json::Map<String, Value>,
) -> Value {
    if let Err(e) = validate_fields(obj, &["get"]) {
        return e;
    }
    let Some(key) = obj.get("get") else {
        return error_response("invalid_request", "Missing get field");
    };
    let Some(key_str) = key.as_str() else {
        return error_response("invalid_request", "get: key must be a string");
    };
    match db.get(key_str.as_bytes()) {
        Ok(Some(value)) => match String::from_utf8(value) {
            Ok(s) => json!({"ok": true, "value": s}),
            Err(_) => error_response("not_text", "Stored value is not valid UTF-8"),
        },
        Ok(None) => json!({"ok": true, "value": null}),
        Err(e) => db_error_response(&e),
    }
}

fn handle_scan(
    db: &mut Database<crashdb::disk::RealFile>,
    obj: &serde_json::Map<String, Value>,
) -> Value {
    if let Err(e) = validate_fields(obj, &["scan"]) {
        return e;
    }
    let Some(scan) = obj.get("scan") else {
        return error_response("invalid_request", "Missing scan field");
    };
    let Some(scan_obj) = scan.as_object() else {
        return error_response("invalid_request", "scan: expected an object");
    };
    if let Err(e) = validate_fields(scan_obj, &["from", "to"]) {
        return e;
    }
    let from = match scan_obj.get("from") {
        Some(v) => match v.as_str() {
            Some(s) => s,
            None => return error_response("invalid_request", "scan.from must be a string"),
        },
        None => "",
    };
    let to = match scan_obj.get("to") {
        Some(v) => match v.as_str() {
            Some(s) => Some(s),
            None => return error_response("invalid_request", "scan.to must be a string"),
        },
        None => None,
    };
    let range: &[u8] = from.as_bytes();
    let scan_result = match to {
        Some(to_str) => db.scan(range..to_str.as_bytes()),
        None => db.scan(range..),
    };
    match scan_result {
        Ok(iterator) => collect_scan_items(iterator),
        Err(e) => db_error_response(&e),
    }
}

fn collect_scan_items(iterator: crashdb::tree::Scan<'_, crashdb::disk::RealFile>) -> Value {
    let mut items: Vec<Value> = Vec::new();
    let mut skipped = 0_u64;
    for item in iterator {
        match item {
            Ok((key, value)) => {
                let (Ok(key_str), Ok(value_str)) =
                    (String::from_utf8(key), String::from_utf8(value))
                else {
                    skipped = skipped.saturating_add(1);
                    continue;
                };
                items.push(json!({"key": key_str, "value": value_str}));
            }
            Err(e) => return db_error_response(&e.into()),
        }
    }
    json!({"ok": true, "items": items, "skipped": skipped})
}

fn handle_history(
    db: &mut Database<crashdb::disk::RealFile>,
    obj: &serde_json::Map<String, Value>,
) -> Value {
    if let Err(e) = validate_fields(obj, &["history"]) {
        return e;
    }
    let Some(key) = obj.get("history") else {
        return error_response("invalid_request", "Missing history field");
    };
    let Some(key_str) = key.as_str() else {
        return error_response("invalid_request", "history: key must be a string");
    };
    match db.history(key_str.as_bytes()) {
        Ok(HistoryAnswer::Found(entry)) => {
            let time = match format_iso8601(entry.commit_time) {
                Ok(time) => time,
                Err(err) => return db_error_response(&DbError::Io(err)),
            };
            json!({
                "ok": true,
                "found": true,
                "tx": entry.tx_id,
                "time": time,
                "goal_declared_by_agent": entry.goal
            })
        }
        Ok(HistoryAnswer::NotFound) => json!({
            "ok": true,
            "found": false,
            "message": crashdb::history::NOT_FOUND_MESSAGE
        }),
        Err(e) => db_error_response(&e),
    }
}

fn handle_write<'a>(
    db: &mut Database<crashdb::disk::RealFile>,
    obj: &'a serde_json::Map<String, Value>,
) -> Value {
    if let Err(e) = validate_fields(obj, &["goal", "changes"]) {
        return e;
    }
    let goal = match obj.get("goal") {
        Some(v) => match v.as_str() {
            Some(s) => s,
            None => return error_response("invalid_request", "goal must be a string"),
        },
        None => "",
    };
    let Some(changes) = obj.get("changes").and_then(Value::as_array) else {
        return error_response("invalid_request", "Write request must have a changes array");
    };
    if changes.is_empty() {
        return error_response(
            "invalid_request",
            "Write request must have at least one change",
        );
    }
    let mut tx = Transaction::new(goal);
    let mut seen_keys: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
    for change in changes {
        match parse_change(change, &mut seen_keys, &mut tx) {
            Ok(()) => {}
            Err(e) => return e,
        }
    }
    match db.commit(&tx) {
        Ok(tx_id) => json!({"ok": true, "tx": tx_id}),
        Err(e) => db_error_response(&e),
    }
}

fn parse_change<'a>(
    change: &'a Value,
    seen_keys: &mut std::collections::HashSet<&'a str>,
    tx: &mut Transaction,
) -> Result<(), Value> {
    let Some(change_obj) = change.as_object() else {
        return Err(error_response(
            "invalid_request",
            "Each change must be an object",
        ));
    };
    validate_fields(
        change_obj,
        &["put", "delete", "value", "if_value", "if_absent"],
    )?;
    let has_if_value = change_obj.contains_key("if_value");
    let has_if_absent = change_obj.contains_key("if_absent");
    if has_if_value && has_if_absent {
        return Err(error_response(
            "invalid_request",
            "A change has at most one condition (if_value or if_absent)",
        ));
    }
    let has_put = change_obj.contains_key("put");
    let has_delete = change_obj.contains_key("delete");
    if has_put == has_delete {
        return Err(error_response(
            "invalid_request",
            "Each change must have exactly one of: put or delete",
        ));
    }
    let key = if has_put {
        change_obj.get("put").and_then(Value::as_str)
    } else {
        change_obj.get("delete").and_then(Value::as_str)
    };
    let Some(key_str) = key else {
        return Err(error_response(
            "invalid_request",
            "Change key must be a string",
        ));
    };
    if !seen_keys.insert(key_str) {
        return Err(error_response(
            "invalid_request",
            &format!("Key {key_str:?} appears more than once in the request"),
        ));
    }
    let condition = parse_condition(change_obj, has_if_value, has_if_absent)?;
    if has_put {
        parse_put(change_obj, key_str, condition, tx)
    } else {
        parse_delete(change_obj, key_str, condition, tx)
    }
}

fn parse_condition(
    change_obj: &serde_json::Map<String, Value>,
    has_if_value: bool,
    has_if_absent: bool,
) -> Result<Option<Condition>, Value> {
    if has_if_value {
        let Some(v) = change_obj.get("if_value") else {
            return Ok(None);
        };
        let Some(s) = v.as_str() else {
            return Err(error_response(
                "invalid_request",
                "if_value must be a string",
            ));
        };
        Ok(Some(Condition::Value(s.as_bytes().to_vec())))
    } else if has_if_absent {
        let Some(v) = change_obj.get("if_absent") else {
            return Err(error_response("invalid_request", "if_absent must be true"));
        };
        if v.as_bool() == Some(true) {
            Ok(Some(Condition::Absent))
        } else {
            Err(error_response("invalid_request", "if_absent must be true"))
        }
    } else {
        Ok(None)
    }
}

fn parse_put(
    change_obj: &serde_json::Map<String, Value>,
    key_str: &str,
    condition: Option<Condition>,
    tx: &mut Transaction,
) -> Result<(), Value> {
    if !change_obj.contains_key("value") {
        return Err(error_response(
            "invalid_request",
            "put: missing value field",
        ));
    }
    let Some(value) = change_obj.get("value").and_then(Value::as_str) else {
        return Err(error_response(
            "invalid_request",
            "put: value must be a string",
        ));
    };
    match condition {
        Some(c) => tx.put_if(key_str.as_bytes().to_vec(), value.as_bytes().to_vec(), c),
        None => tx.put(key_str.as_bytes().to_vec(), value.as_bytes().to_vec()),
    }
    Ok(())
}

fn parse_delete(
    change_obj: &serde_json::Map<String, Value>,
    key_str: &str,
    condition: Option<Condition>,
    tx: &mut Transaction,
) -> Result<(), Value> {
    if change_obj.contains_key("value") {
        return Err(error_response(
            "invalid_request",
            "delete: value field is not allowed",
        ));
    }
    match condition {
        Some(c) => tx.delete_if(key_str.as_bytes().to_vec(), c),
        None => tx.delete(key_str.as_bytes().to_vec()),
    }
    Ok(())
}

fn db_error_response(err: &DbError) -> Value {
    let message = err.to_string();
    match err {
        DbError::GoalRequired => {
            json!({"ok": false, "error": "goal_required", "message": message})
        }
        DbError::DuplicateKey { key } => json!({
            "ok": false,
            "error": "invalid_request",
            "key": String::from_utf8_lossy(key),
            "message": message
        }),
        DbError::LimitExceeded { .. } => {
            json!({"ok": false, "error": "limit_exceeded", "message": message})
        }
        DbError::ConditionFailed {
            key,
            expected,
            actual,
        } => {
            let expected_str = match expected.as_ref() {
                Some(v) => match std::str::from_utf8(v) {
                    Ok(s) => Value::String(s.to_owned()),
                    Err(_) => {
                        return json!({
                            "ok": false,
                            "error": "not_text",
                            "key": String::from_utf8_lossy(key),
                            "field": "expected",
                            "message": "Expected value is not valid UTF-8"
                        });
                    }
                },
                None => Value::Null,
            };
            let actual_str = match actual.as_ref() {
                Some(v) => match std::str::from_utf8(v) {
                    Ok(s) => Value::String(s.to_owned()),
                    Err(_) => {
                        return json!({
                            "ok": false,
                            "error": "not_text",
                            "key": String::from_utf8_lossy(key),
                            "field": "actual",
                            "message": "Actual value is not valid UTF-8"
                        });
                    }
                },
                None => Value::Null,
            };
            json!({
                "ok": false,
                "error": "condition_failed",
                "key": String::from_utf8_lossy(key),
                "expected": expected_str,
                "actual": actual_str,
                "message": message
            })
        }
        DbError::ReservedKey { key } => json!({
            "ok": false,
            "error": "reserved_key",
            "key": String::from_utf8_lossy(key),
            "message": message
        }),
        DbError::ReadOnly => {
            json!({"ok": false, "error": "read_only", "message": message})
        }
        DbError::CommitUnknown(_) => {
            json!({"ok": false, "error": "commit_unknown", "message": message})
        }
        _ => json!({"ok": false, "error": "storage_error", "message": message}),
    }
}

fn error_response(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": code, "message": message})
}

fn format_iso8601(unix_secs: u64) -> Result<String, io::Error> {
    let days = unix_secs / 86_400;
    let rem = unix_secs % 86_400;
    let hours = rem / 3_600;
    let minutes = (rem % 3_600) / 60;
    let seconds = rem % 60;
    let (year, month, day) = unix_days_to_ymd(days)?;
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}Z"
    ))
}

fn unix_days_to_ymd(days: u64) -> Result<(u64, u64, u64), io::Error> {
    let z = i64::try_from(days)
        .map_err(io::Error::other)?
        .saturating_add(719_468);
    let era = z / 146_097;
    let doe = z.saturating_sub(era.saturating_mul(146_097));
    let yoe = doe
        .saturating_sub(doe / 1_460)
        .saturating_add(doe / 36_524)
        .saturating_sub(doe / 146_096)
        / 365;
    let y = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe.saturating_sub(
        yoe.saturating_mul(365)
            .saturating_add(yoe / 4)
            .saturating_sub(yoe / 100),
    );
    let mp = doy.saturating_mul(5).saturating_add(2) / 153;
    let day = doy
        .saturating_sub(mp.saturating_mul(153).saturating_add(2) / 5)
        .saturating_add(1);
    let month = if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    };
    let year = y.saturating_add(i64::from(month <= 2));
    let year = u64::try_from(year).map_err(io::Error::other)?;
    let month = u64::try_from(month).map_err(io::Error::other)?;
    let day = u64::try_from(day).map_err(io::Error::other)?;
    Ok((year, month, day))
}

#[cfg(test)]
mod tests {
    use crashdb::db::DbError;

    use super::{db_error_response, format_iso8601, version_line};

    #[test]
    fn lists_program_name_and_version() {
        assert_eq!(
            version_line(),
            format!("crashdb {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn converts_unix_times_to_iso8601() {
        assert_eq!(format_iso8601(0).unwrap(), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_iso8601(11_016_u64.saturating_mul(86_400)).unwrap(),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(format_iso8601(86_399).unwrap(), "1970-01-01T23:59:59Z");
        let huge = format_iso8601(u64::MAX).unwrap();
        assert!(huge.ends_with('Z'));
    }

    #[test]
    fn maps_remaining_error_codes() {
        let cases = [
            (DbError::ReadOnly, "read_only"),
            (
                DbError::CommitUnknown(std::io::Error::other("x")),
                "commit_unknown",
            ),
            (DbError::Io(std::io::Error::other("x")), "storage_error"),
        ];
        for (error, expected) in cases {
            let value = db_error_response(&error);
            assert_eq!(
                value.get("ok").and_then(serde_json::Value::as_bool),
                Some(false)
            );
            assert_eq!(
                value.get("error").and_then(serde_json::Value::as_str),
                Some(expected)
            );
        }
    }
}
