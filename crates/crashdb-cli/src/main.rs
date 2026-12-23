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
        Err(message) => {
            eprintln!("{message}");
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
            // First argument is the database directory
            let Some(second) = args.get(1) else {
                return Err("missing command or JSON request\n\n".to_owned() + USAGE);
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
    let request: Value =
        serde_json::from_str(request_str).map_err(|e| format!("invalid JSON: {e}\n\n{USAGE}"))?;
    let disk = RealFs::new(dir).map_err(|e| format!("{e}"))?;
    let mut db = Database::open(&disk).map_err(|e| e.to_string())?;
    let response = handle_request(&mut db, &request);
    let output = serde_json::to_string(&response)
        .map_err(|e| format!("failed to serialize response: {e}"))?;
    Ok(output)
}

fn handle_request(db: &mut Database<crashdb::disk::RealFile>, request: &Value) -> Value {
    let Some(obj) = request.as_object() else {
        return error_response("invalid_request", "Request must be a JSON object");
    };
    if let Some(get_key) = obj.get("get") {
        return handle_get(db, get_key);
    }
    if let Some(scan) = obj.get("scan") {
        return handle_scan(db, scan);
    }
    if let Some(history_key) = obj.get("history") {
        return handle_history(db, history_key);
    }
    if obj.contains_key("changes") || obj.contains_key("goal") {
        return handle_write(db, obj);
    }
    error_response(
        "invalid_request",
        "Unknown request type. Expected get, scan, history, or a write with changes.",
    )
}

fn handle_get(db: &mut Database<crashdb::disk::RealFile>, key: &Value) -> Value {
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

fn handle_scan(db: &mut Database<crashdb::disk::RealFile>, scan: &Value) -> Value {
    let Some(obj) = scan.as_object() else {
        return error_response("invalid_request", "scan: expected an object with from/to");
    };
    let from = obj.get("from").and_then(Value::as_str).unwrap_or("");
    let to = obj.get("to").and_then(Value::as_str);
    let mut items = Vec::new();
    let range: &[u8] = from.as_bytes();
    let scan_result = match to {
        Some(to_str) => db.scan(range..to_str.as_bytes()),
        None => db.scan(range..),
    };
    match scan_result {
        Ok(iterator) => {
            for item in iterator {
                match item {
                    Ok((key, value)) => {
                        let key_str = String::from_utf8_lossy(&key).to_string();
                        let value_str = String::from_utf8_lossy(&value).to_string();
                        items.push(json!({"key": key_str, "value": value_str}));
                    }
                    Err(e) => return db_error_response(&e.into()),
                }
            }
            json!({"ok": true, "items": items})
        }
        Err(e) => db_error_response(&e),
    }
}

fn handle_history(db: &mut Database<crashdb::disk::RealFile>, key: &Value) -> Value {
    let Some(key_str) = key.as_str() else {
        return error_response("invalid_request", "history: key must be a string");
    };
    match db.history(key_str.as_bytes()) {
        Ok(HistoryAnswer::Found(entry)) => {
            json!({
                "ok": true,
                "found": true,
                "tx": entry.tx_id,
                "time": entry.commit_time,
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

fn handle_write(
    db: &mut Database<crashdb::disk::RealFile>,
    obj: &serde_json::Map<String, Value>,
) -> Value {
    let goal = obj.get("goal").and_then(Value::as_str).unwrap_or("");
    let Some(changes) = obj.get("changes").and_then(Value::as_array) else {
        return error_response("invalid_request", "Write request must have a changes array");
    };
    let mut tx = Transaction::new(goal);
    let mut seen_keys = std::collections::HashSet::new();
    for change in changes {
        let Some(change_obj) = change.as_object() else {
            return error_response("invalid_request", "Each change must be an object");
        };
        let has_if_value = change_obj.contains_key("if_value");
        let has_if_absent = change_obj.contains_key("if_absent");
        if has_if_value && has_if_absent {
            return error_response(
                "invalid_request",
                "A change has at most one condition (if_value or if_absent)",
            );
        }
        let has_put = change_obj.contains_key("put");
        let has_delete = change_obj.contains_key("delete");
        if has_put == has_delete {
            return error_response(
                "invalid_request",
                "Each change must have exactly one of: put or delete",
            );
        }
        let key = if has_put {
            change_obj.get("put").and_then(Value::as_str)
        } else {
            change_obj.get("delete").and_then(Value::as_str)
        };
        let Some(key_str) = key else {
            return error_response("invalid_request", "Change key must be a string");
        };
        if !seen_keys.insert(key_str) {
            return error_response(
                "invalid_request",
                &format!("Key {key_str:?} appears more than once in the request"),
            );
        }
        let condition = if has_if_value {
            match change_obj.get("if_value").and_then(Value::as_str) {
                Some(v) => Some(Condition::Value(v.as_bytes().to_vec())),
                None => {
                    return error_response("invalid_request", "if_value must be a string");
                }
            }
        } else if has_if_absent {
            match change_obj.get("if_absent").and_then(Value::as_bool) {
                Some(true) => Some(Condition::Absent),
                _ => None,
            }
        } else {
            None
        };
        if has_put {
            let Some(value) = change_obj.get("value").and_then(Value::as_str) else {
                return error_response("invalid_request", "put: value must be a string");
            };
            match condition {
                Some(c) => tx.put_if(key_str.as_bytes().to_vec(), value.as_bytes().to_vec(), c),
                None => tx.put(key_str.as_bytes().to_vec(), value.as_bytes().to_vec()),
            }
        } else {
            match condition {
                Some(c) => tx.delete_if(key_str.as_bytes().to_vec(), c),
                None => tx.delete(key_str.as_bytes().to_vec()),
            }
        }
    }
    match db.commit(&tx) {
        Ok(tx_id) => json!({"ok": true, "tx": tx_id}),
        Err(e) => db_error_response(&e),
    }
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
            "expected": expected.as_ref().map(|v| String::from_utf8_lossy(v).to_string()),
            "actual": actual.as_ref().map(|v| String::from_utf8_lossy(v).to_string()),
            "message": message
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

fn error_response(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": code, "message": message})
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
