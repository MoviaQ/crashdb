use std::collections::HashSet;
use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

use crashdb::db::{Condition, Database, DbError, Transaction};
use crashdb::disk::RealFs;
use crashdb::format::Settings;
use crashdb::history::HistoryAnswer;
use crashdb::mark::MarkProblem;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};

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

Exit status: 0 when the response has "ok": true (or a text command succeeds),
1 for every "ok": false response, usage error or failed text command.
"#;

fn version_line() -> String {
    format!("crashdb {}", crashdb::VERSION)
}

fn main() -> ExitCode {
    let args = match collect_args() {
        Ok(args) => args,
        Err(message) => return finish(&message, false),
    };
    match run(&args) {
        Ok(output) => finish(&output, true),
        Err(output) => finish(&output, false),
    }
}

fn collect_args() -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(text) => args.push(text),
            Err(_) => return Err("argument is not valid UTF-8".to_owned()),
        }
    }
    Ok(args)
}

fn finish(output: &str, success: bool) -> ExitCode {
    match write_stdout(output) {
        Ok(()) => {
            if success {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(err) => {
            write_stderr(&format!("failed to write output: {err}"));
            ExitCode::from(1)
        }
    }
}

fn write_stdout(text: &str) -> io::Result<()> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    handle.write_all(text.as_bytes())?;
    handle.write_all(b"\n")?;
    handle.flush()
}

fn write_stderr(text: &str) {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    match handle
        .write_all(text.as_bytes())
        .and_then(|()| handle.write_all(b"\n"))
        .and_then(|()| handle.flush())
    {
        Ok(()) | Err(_) => {}
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let Some(first) = args.first() else {
        return Err(USAGE.to_owned());
    };
    match first.as_str() {
        "--version" | "-V" => Ok(version_line()),
        "create" => cmd_create(args),
        _ => {
            let Some(second) = args.get(1) else {
                return Err(USAGE.to_owned());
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

fn cmd_create(args: &[String]) -> Result<String, String> {
    let Some(dir) = args.get(1) else {
        return Err("create: missing directory argument\n\n".to_owned() + USAGE);
    };
    let mut settings = Settings::default();
    let _changed = parse_flags(args, 2, &mut settings).map_err(|e| format!("create: {e}"))?;
    let disk = RealFs::new(dir).map_err(|e| format!("create: {e}"))?;
    let _db = Database::create(&disk, settings).map_err(|e| format!("create: {e}"))?;
    Ok(format!("Database created at {dir}"))
}

fn cmd_check(args: &[String]) -> Result<String, String> {
    let Some(dir) = args.first() else {
        return Err("check: missing directory argument\n\n".to_owned() + USAGE);
    };
    if args.len() > 2 {
        let Some(extra) = args.get(2) else {
            return Err("check: unexpected argument".to_owned());
        };
        return Err(format!("check: unexpected argument: {extra}"));
    }
    let disk = RealFs::new(dir).map_err(|e| format!("check: {e}"))?;
    let mut db = Database::open(&disk).map_err(|e| format!("check: {e}"))?;
    db.check().map_err(|e| format!("check: {e}"))?;
    Ok(with_mark_warning("OK".to_owned(), db.mark_problem()))
}

fn cmd_settings(args: &[String]) -> Result<String, String> {
    let Some(dir) = args.first() else {
        return Err("settings: missing directory argument\n\n".to_owned() + USAGE);
    };
    let disk = RealFs::new(dir).map_err(|e| format!("settings: {e}"))?;
    let mut db = Database::open(&disk).map_err(|e| format!("settings: {e}"))?;
    let current = db.superblock().settings;
    let mut new_settings = current;
    let changed = parse_flags(args, 2, &mut new_settings).map_err(|e| format!("settings: {e}"))?;
    let output = if changed {
        db.set_settings(new_settings)
            .map_err(|e| format!("settings: {e}"))?;
        format!(
            "Settings updated: require_goal={}, history_len={}",
            new_settings.require_goal, new_settings.history_len
        )
    } else {
        format!(
            "Current settings: require_goal={}, history_len={}",
            current.require_goal, current.history_len
        )
    };
    Ok(with_mark_warning(output, db.mark_problem()))
}

fn mark_problem_code(problem: MarkProblem) -> String {
    match problem {
        MarkProblem::Missing => "missing".to_owned(),
        MarkProblem::Damaged => "damaged".to_owned(),
        MarkProblem::Unreadable(kind) => format!("unreadable: {kind:?}"),
    }
}

fn mark_problem_warning(problem: MarkProblem) -> String {
    match problem {
        MarkProblem::Missing => {
            "warning: confirmation mark was missing; a new mark was written".to_owned()
        }
        MarkProblem::Damaged => {
            "warning: confirmation mark was damaged; the mark was rewritten".to_owned()
        }
        MarkProblem::Unreadable(kind) => format!(
            "warning: confirmation mark could not be read ({kind:?}); the mark was rewritten"
        ),
    }
}

fn with_mark_warning(output: String, problem: Option<MarkProblem>) -> String {
    match problem {
        Some(problem) => format!("{output}\n{}", mark_problem_warning(problem)),
        None => output,
    }
}

fn attach_mark_problem(mut response: Value, problem: Option<MarkProblem>) -> Value {
    if let Some(problem) = problem
        && let Some(obj) = response.as_object_mut()
    {
        drop(obj.insert(
            "mark_problem".to_owned(),
            Value::String(mark_problem_code(problem)),
        ));
    }
    response
}

struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictVisitor)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = StrictValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Number(value.into())))
    }

    fn visit_u64<E>(self, value: u64) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Number(value.into())))
    }

    fn visit_f64<E>(self, value: f64) -> Result<StrictValue, E>
    where
        E: de::Error,
    {
        match serde_json::Number::from_f64(value) {
            Some(number) => Ok(StrictValue(Value::Number(number))),
            None => Err(E::custom("non-finite number")),
        }
    }

    fn visit_str<E>(self, value: &str) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::String(value.to_owned())))
    }

    fn visit_string<E>(self, value: String) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::String(value)))
    }

    fn visit_unit<E>(self) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<StrictValue, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(StrictValue(value)) = seq.next_element()? {
            items.push(value);
        }
        Ok(StrictValue(Value::Array(items)))
    }

    fn visit_map<A>(self, mut map: A) -> Result<StrictValue, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = serde_json::Map::new();
        let mut seen = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("Duplicate key: {key:?}")));
            }
            let StrictValue(value) = map.next_value()?;
            drop(object.insert(key, value));
        }
        Ok(StrictValue(Value::Object(object)))
    }
}

fn parse_json_strict(text: &str) -> Result<Value, String> {
    serde_json::from_str::<StrictValue>(text)
        .map(|StrictValue(value)| value)
        .map_err(|err| format!("Bad JSON: {err}"))
}

fn cmd_request(args: &[String]) -> Result<String, String> {
    let Some(dir) = args.first() else {
        return Err(USAGE.to_owned());
    };
    let Some(request_str) = args.get(1) else {
        return Err("missing JSON request\n\n".to_owned() + USAGE);
    };
    if args.len() > 2 {
        let Some(extra) = args.get(2) else {
            return Err("unexpected argument".to_owned());
        };
        return Err(format!("unexpected argument: {extra}"));
    }
    let request: Value = match parse_json_strict(request_str) {
        Ok(v) => v,
        Err(message) => {
            return Err(json!({
                "ok": false,
                "error": "invalid_request",
                "message": message
            })
            .to_string());
        }
    };
    let disk = match RealFs::new(dir) {
        Ok(d) => d,
        Err(e) => {
            return Err(json!({
                "ok": false,
                "error": "storage_error",
                "message": e.to_string()
            })
            .to_string());
        }
    };
    let mut db = match Database::open(&disk) {
        Ok(db) => db,
        Err(e) => {
            return Err(db_error_response(&e).to_string());
        }
    };
    let response = attach_mark_problem(handle_request(&mut db, &request), db.mark_problem());
    let text = response.to_string();
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(text)
    } else {
        Err(text)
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
            json!({
                "ok": true,
                "found": true,
                "tx": entry.tx_id,
                "time": format_iso8601(entry.commit_time),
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
    let mut seen_keys: HashSet<&'a str> = HashSet::new();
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
    seen_keys: &mut HashSet<&'a str>,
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
            return Ok(None);
        };
        let Some(b) = v.as_bool() else {
            return Err(error_response(
                "invalid_request",
                "if_absent must be a boolean",
            ));
        };
        if !b {
            return Err(error_response(
                "invalid_request",
                "if_absent must be true when present",
            ));
        }
        Ok(Some(Condition::Absent))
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
        } => json!({
            "ok": false,
            "error": "condition_failed",
            "key": String::from_utf8_lossy(key),
            "expected": condition_value(expected.as_deref()),
            "actual": condition_value(actual.as_deref()),
            "message": "The value has changed. Nothing was written."
        }),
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

fn condition_value(bytes: Option<&[u8]>) -> Value {
    match bytes {
        None => Value::Null,
        Some(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => Value::String(text.to_owned()),
            Err(_) => json!({"not_text": true}),
        },
    }
}

fn error_response(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": code, "message": message})
}

fn format_iso8601(unix_secs: u64) -> String {
    let days = unix_secs / 86_400;
    let rem = unix_secs % 86_400;
    let hours = rem / 3_600;
    let minutes = (rem % 3_600) / 60;
    let seconds = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}Z")
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "days is at most u64::MAX / 86400, so every intermediate value fits in u64"
)]
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::io;

    use crashdb::db::{DbError, Limit};
    use crashdb::mark::MarkProblem;
    use serde_json::{Value, json};

    use super::{
        attach_mark_problem, condition_value, db_error_response, format_iso8601, mark_problem_code,
        mark_problem_warning, parse_condition, parse_json_strict, version_line, with_mark_warning,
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
        let top = parse_json_strict(r#"{"get":"a","get":"b"}"#).unwrap_err();
        assert!(top.contains("Duplicate key"), "{top}");
        let nested =
            parse_json_strict(r#"{"changes":[{"put":"k","value":"v","value":"w"}]}"#).unwrap_err();
        assert!(nested.contains("Duplicate key"), "{nested}");
        let escaped = parse_json_strict(r#"{"get":"a","\u0067et":"b"}"#).unwrap_err();
        assert!(escaped.contains("Duplicate key"), "{escaped}");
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
            mark_problem_warning(MarkProblem::Missing),
            "warning: confirmation mark was missing; a new mark was written"
        );
        assert_eq!(
            mark_problem_warning(MarkProblem::Damaged),
            "warning: confirmation mark was damaged; the mark was rewritten"
        );
        assert_eq!(
            mark_problem_warning(MarkProblem::Unreadable(io::ErrorKind::PermissionDenied)),
            "warning: confirmation mark could not be read (PermissionDenied); the mark was rewritten"
        );
        assert_eq!(with_mark_warning("OK".to_owned(), None), "OK");
        assert_eq!(
            with_mark_warning("OK".to_owned(), Some(MarkProblem::Missing)),
            "OK\nwarning: confirmation mark was missing; a new mark was written"
        );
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
}
