use std::process::ExitCode;

use crashdb::db::{Condition, Database, DbError, Transaction};
use crashdb::disk::RealFs;
use crashdb::format::Settings;
use crashdb::history::HistoryAnswer;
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
"#;

fn version_line() -> String {
    format!("crashdb {}", crashdb::VERSION)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(response) => {
            println!("{response}");
            ExitCode::FAILURE
        }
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
    Ok("OK".to_owned())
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
    if changed {
        db.set_settings(new_settings)
            .map_err(|e| format!("settings: {e}"))?;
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

#[expect(
    clippy::indexing_slicing,
    clippy::collapsible_if,
    reason = "JSON unescape: bounds are checked"
)]
fn unescape_json_key(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut result = String::new();
    let mut i = 0_usize;
    while i < chars.len() {
        if chars[i] == '\\' && i.saturating_add(1) < chars.len() {
            let next = chars[i.saturating_add(1)];
            match next {
                '"' => {
                    result.push('"');
                    i = i.saturating_add(2);
                }
                '\\' => {
                    result.push('\\');
                    i = i.saturating_add(2);
                }
                '/' => {
                    result.push('/');
                    i = i.saturating_add(2);
                }
                'b' => {
                    result.push('\u{0008}');
                    i = i.saturating_add(2);
                }
                'f' => {
                    result.push('\u{000C}');
                    i = i.saturating_add(2);
                }
                'n' => {
                    result.push('\n');
                    i = i.saturating_add(2);
                }
                'r' => {
                    result.push('\r');
                    i = i.saturating_add(2);
                }
                't' => {
                    result.push('\t');
                    i = i.saturating_add(2);
                }
                'u' => {
                    if i.saturating_add(5) < chars.len() {
                        let hex: String = chars[i.saturating_add(2)..i.saturating_add(6)]
                            .iter()
                            .collect();
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(c) = char::from_u32(code) {
                                result.push(c);
                                i = i.saturating_add(6);
                                continue;
                            }
                        }
                    }
                    result.push(next);
                    i = i.saturating_add(2);
                }
                _ => {
                    result.push(next);
                    i = i.saturating_add(2);
                }
            }
        } else {
            result.push(chars[i]);
            i = i.saturating_add(1);
        }
    }
    result
}

#[expect(
    clippy::indexing_slicing,
    clippy::collapsible_if,
    reason = "JSON scanner: bounds are checked in the loop"
)]
fn check_duplicate_keys(json_str: &str) -> Result<(), String> {
    let chars: Vec<char> = json_str.chars().collect();
    let mut stack: Vec<std::collections::HashSet<String>> = Vec::new();
    let mut i = 0_usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                let start = i;
                i = i.saturating_add(1);
                while i < chars.len() {
                    if chars[i] == '\\' {
                        i = i.saturating_add(2);
                        continue;
                    }
                    if chars[i] == '"' {
                        break;
                    }
                    i = i.saturating_add(1);
                }
                if i >= chars.len() {
                    return Err("Unterminated string".to_owned());
                }
                let raw_key: String = chars[start.saturating_add(1)..i].iter().collect();
                let key = unescape_json_key(&raw_key);
                i = i.saturating_add(1);
                while i < chars.len() && chars[i].is_whitespace() {
                    i = i.saturating_add(1);
                }
                if i < chars.len() && chars[i] == ':' {
                    if let Some(top) = stack.last_mut() {
                        if !top.insert(key.clone()) {
                            return Err(format!("Duplicate key: {key:?}"));
                        }
                    }
                }
            }
            '{' => {
                stack.push(std::collections::HashSet::new());
                i = i.saturating_add(1);
            }
            '}' => {
                drop(stack.pop());
                i = i.saturating_add(1);
            }
            _ => {
                i = i.saturating_add(1);
            }
        }
    }
    Ok(())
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
    if let Err(dup_err) = check_duplicate_keys(request_str) {
        return Err(json!({
            "ok": false,
            "error": "invalid_request",
            "message": dup_err
        })
        .to_string());
    }
    let request: Value = match serde_json::from_str(request_str) {
        Ok(v) => v,
        Err(e) => {
            return Err(json!({
                "ok": false,
                "error": "invalid_request",
                "message": format!("Bad JSON: {e}")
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
    let response = handle_request(&mut db, &request);
    Ok(response.to_string())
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
    for item in iterator {
        match item {
            Ok((key, value)) => {
                let Ok(key_str) = String::from_utf8(key) else {
                    return error_response("not_text", "Stored key is not valid UTF-8");
                };
                let Ok(value_str) = String::from_utf8(value) else {
                    return error_response("not_text", "Stored value is not valid UTF-8");
                };
                items.push(json!({"key": key_str, "value": value_str}));
            }
            Err(e) => return db_error_response(&e.into()),
        }
    }
    json!({"ok": true, "items": items})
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
            return Ok(None);
        };
        let Some(b) = v.as_bool() else {
            return Err(error_response(
                "invalid_request",
                "if_absent must be a boolean",
            ));
        };
        if b {
            Ok(Some(Condition::Absent))
        } else {
            Ok(None)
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
                Some(v) => match String::from_utf8(v.clone()) {
                    Ok(s) => Value::String(s),
                    Err(_) => {
                        return error_response("not_text", "Expected value is not valid UTF-8");
                    }
                },
                None => Value::Null,
            };
            let actual_str = match actual.as_ref() {
                Some(v) => match String::from_utf8(v.clone()) {
                    Ok(s) => Value::String(s),
                    Err(_) => {
                        return error_response("not_text", "Actual value is not valid UTF-8");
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

fn format_iso8601(unix_secs: u64) -> String {
    let days = unix_secs / 86_400;
    let rem = unix_secs % 86_400;
    let hours = rem / 3_600;
    let minutes = (rem % 3_600) / 60;
    let seconds = rem % 60;
    let (year, month, day) = unix_days_to_ymd(days);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}Z")
}

fn unix_days_to_ymd(days: u64) -> (u64, u64, u64) {
    let mut remaining = days;
    let mut year = 1970_u64;
    loop {
        let days_in_year = if is_leap_year(year) { 366 } else { 365 };
        if remaining < days_in_year {
            break;
        }
        remaining = remaining.saturating_sub(days_in_year);
        year = year.saturating_add(1);
    }
    let days_in_months: [u64; 12] = if is_leap_year(year) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };
    let mut month = 1_u64;
    for days_in_month in days_in_months {
        if remaining < days_in_month {
            break;
        }
        remaining = remaining.saturating_sub(days_in_month);
        month = month.saturating_add(1);
    }
    let day = remaining.saturating_add(1);
    (year, month, day)
}

fn is_leap_year(year: u64) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

#[cfg(test)]
mod tests {
    use super::version_line;

    #[test]
    fn lists_program_name_and_version() {
        assert_eq!(
            version_line(),
            format!("crashdb {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
