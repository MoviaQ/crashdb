use std::collections::HashSet;
use std::fmt;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use crashdb::db::{Condition, Database, DbError, Options, Transaction};
use crashdb::disk::RealFs;
use crashdb::format::Settings;
use crashdb::history::{HistoryAnswer, HistoryError};
use crashdb::mark::MarkProblem;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};

mod args;

use args::{CliOutput, Command, RequestInput, SettingsChanges, USAGE, parse_command};

fn version_line() -> String {
    format!("crashdb {}", crashdb::VERSION)
}

fn main() -> ExitCode {
    let args = match collect_args() {
        Ok(args) => args,
        Err(message) => return finish(&CliOutput::fail(message)),
    };
    finish(&run(&args))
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

fn finish(output: &CliOutput) -> ExitCode {
    let stdout_result = if output.stdout.is_empty() {
        Ok(())
    } else {
        write_stdout(&output.stdout)
    };
    let (code, stderr) = complete_output(stdout_result, output.success, &output.stderr);
    if let Some(text) = stderr {
        write_stderr(&text);
    }
    ExitCode::from(code)
}

fn complete_output(result: io::Result<()>, success: bool, stderr: &str) -> (u8, Option<String>) {
    match result {
        Ok(()) => (
            u8::from(!success),
            (!stderr.is_empty()).then(|| stderr.to_owned()),
        ),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => (u8::from(!success), None),
        Err(err) => (
            1,
            Some(append_stderr(
                format!("failed to write output: {err}"),
                stderr,
            )),
        ),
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

fn run(args: &[String]) -> CliOutput {
    let command = match parse_command(args) {
        Ok(command) => command,
        Err(message) => return CliOutput::fail(message),
    };
    match command {
        Command::Help => CliOutput::ok(USAGE),
        Command::Version => CliOutput::ok(version_line()),
        Command::Create { dir, changes } => cmd_create(&dir, &changes),
        Command::Check { dir } => cmd_check(&dir),
        Command::Settings { dir, changes } => cmd_settings(&dir, &changes),
        Command::Request { dir, input } => cmd_request(&dir, &input),
    }
}

fn cmd_create(dir: &str, changes: &SettingsChanges) -> CliOutput {
    if let Err(err) = std::fs::create_dir_all(dir) {
        return CliOutput::fail(format!("create: failed to create directory {dir}: {err}"));
    }
    let settings = changes.apply(Settings::default());
    let disk = match RealFs::new(dir) {
        Ok(disk) => disk,
        Err(e) => return CliOutput::fail(format!("create: {e}")),
    };
    match Database::create(&disk, settings) {
        Ok(_db) => CliOutput::ok(format!("Database created at {dir}")),
        Err(e) => CliOutput::fail(format!("create: {e}")),
    }
}

fn warning_line(problem: Option<MarkProblem>, repaired: bool) -> String {
    problem.map_or_default(|problem| mark_problem_warning(problem, repaired))
}

fn open_for_text_command(
    dir: &str,
    command: &str,
) -> Result<Database<crashdb::disk::RealFile>, CliOutput> {
    let disk = RealFs::new(dir).map_err(|e| CliOutput::fail(format!("{command}: {e}")))?;
    Database::open_with_report(&disk, Options::default()).map_err(|(e, problem)| {
        CliOutput::fail(append_stderr(
            format!("{command}: {e}"),
            &warning_line(problem, false),
        ))
    })
}

fn append_stderr(first: String, second: &str) -> String {
    if second.is_empty() {
        first
    } else if first.is_empty() {
        second.to_owned()
    } else {
        format!("{first}\n{second}")
    }
}

fn cmd_check(dir: &str) -> CliOutput {
    let mut db = match open_for_text_command(dir, "check") {
        Ok(db) => db,
        Err(output) => return output,
    };
    let warning = warning_line(db.mark_problem(), true);
    match db.check() {
        Ok(()) => CliOutput::ok("OK").with_stderr(warning),
        Err(e) => CliOutput::fail(append_stderr(format!("check: {e}"), &warning)),
    }
}

fn cmd_settings(dir: &str, changes: &SettingsChanges) -> CliOutput {
    let mut db = match open_for_text_command(dir, "settings") {
        Ok(db) => db,
        Err(output) => return output,
    };
    let warning = warning_line(db.mark_problem(), true);
    let current = db.superblock().settings;
    let result = if changes.changed() {
        let new_settings = changes.apply(current);
        match db.set_settings(new_settings) {
            Ok(()) => Ok(format!(
                "Settings updated: require_goal={}, history_len={}",
                new_settings.require_goal, new_settings.history_len
            )),
            Err(e) => Err(format!("settings: {e}")),
        }
    } else {
        Ok(format!(
            "Current settings: require_goal={}, history_len={}",
            current.require_goal, current.history_len
        ))
    };
    match result {
        Ok(text) => CliOutput::ok(text).with_stderr(warning),
        Err(text) => CliOutput::fail(append_stderr(text, &warning)),
    }
}

fn mark_problem_code(problem: MarkProblem) -> String {
    match problem {
        MarkProblem::Missing => "missing".to_owned(),
        MarkProblem::Damaged => "damaged".to_owned(),
        MarkProblem::Unreadable(kind) => format!("unreadable: {kind:?}"),
    }
}

fn mark_problem_warning(problem: MarkProblem, repaired: bool) -> String {
    match (problem, repaired) {
        (MarkProblem::Missing, true) => {
            "warning: confirmation mark was missing; a new mark was written".to_owned()
        }
        (MarkProblem::Damaged, true) => {
            "warning: confirmation mark was damaged; the mark was rewritten".to_owned()
        }
        (MarkProblem::Unreadable(kind), true) => format!(
            "warning: confirmation mark could not be read ({kind:?}); the mark was rewritten"
        ),
        (MarkProblem::Missing, false) => {
            "warning: confirmation mark was missing (open failed before repair completed)"
                .to_owned()
        }
        (MarkProblem::Damaged, false) => {
            "warning: confirmation mark was damaged (open failed before repair completed)"
                .to_owned()
        }
        (MarkProblem::Unreadable(kind), false) => format!(
            "warning: confirmation mark could not be read ({kind:?}) (open failed before repair completed)"
        ),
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
                return Err(de::Error::custom(format!("{DUPLICATE_KEY_PREFIX}{key:?}")));
            }
            let StrictValue(value) = map.next_value()?;
            drop(object.insert(key, value));
        }
        Ok(StrictValue(Value::Object(object)))
    }
}

const DUPLICATE_KEY_PREFIX: &str = "Duplicate key: ";
const MAX_REQUEST_BYTES: u64 = 16 * 1024 * 1024;

fn parse_json_strict(text: &str) -> Result<Value, String> {
    serde_json::from_str::<StrictValue>(text)
        .map(|StrictValue(value)| value)
        .map_err(|err| {
            let message = err.to_string();
            if message.starts_with(DUPLICATE_KEY_PREFIX) {
                message
            } else {
                format!("Bad JSON: {message}")
            }
        })
}

fn cmd_request(dir: &str, input: &RequestInput) -> CliOutput {
    let request_str = match read_request(input) {
        Ok(text) => text,
        Err(message) => {
            return CliOutput::refused(error_response("invalid_request", &message).to_string());
        }
    };
    let request_value: Value = match parse_json_strict(&request_str) {
        Ok(value) => value,
        Err(message) => {
            return CliOutput::refused(error_response("invalid_request", &message).to_string());
        }
    };
    let request = match parse_request(&request_value) {
        Ok(request) => request,
        Err(response) => return CliOutput::refused(response.to_string()),
    };
    let disk = match RealFs::new(dir) {
        Ok(disk) => disk,
        Err(e) => {
            return CliOutput::refused(error_response("storage_error", &e.to_string()).to_string());
        }
    };
    let mut db = match Database::open_with_report(&disk, Options::default()) {
        Ok(db) => db,
        Err((e, problem)) => {
            return CliOutput::refused(
                attach_mark_problem(db_error_response(&e), problem).to_string(),
            );
        }
    };
    let response = attach_mark_problem(execute_request(&mut db, request), db.mark_problem());
    let warning = db
        .close()
        .err()
        .map_or_default(|err| format!("warning: closing the database failed: {err}"));
    let text = response.to_string();
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        CliOutput::ok(text).with_stderr(warning)
    } else {
        CliOutput::refused(text).with_stderr(warning)
    }
}

fn read_request(input: &RequestInput) -> Result<String, String> {
    match input {
        RequestInput::Inline(text) => Ok(text.clone()),
        RequestInput::File(path) => {
            let file = std::fs::File::open(path)
                .map_err(|e| format!("failed to read request file {path}: {e}"))?;
            read_bounded(file, MAX_REQUEST_BYTES, &format!("file {path}"))
        }
        RequestInput::Stdin => read_bounded(io::stdin(), MAX_REQUEST_BYTES, "from stdin"),
    }
}

fn read_bounded(reader: impl Read, max_bytes: u64, source: &str) -> Result<String, String> {
    let mut buf = Vec::new();
    let _bytes = reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read request {source}: {e}"))?;
    if u64::try_from(buf.len())
        .ok()
        .is_none_or(|len| len > max_bytes)
    {
        return Err(format!(
            "request {source} exceeds maximum size of {max_bytes} bytes"
        ));
    }
    String::from_utf8(buf).map_err(|e| format!("failed to read request {source}: {e}"))
}

enum ParsedRequest<'a> {
    Get { key: &'a str },
    Scan { from: &'a str, to: Option<&'a str> },
    History { key: &'a str },
    Write(Transaction),
}

fn parse_request(request: &Value) -> Result<ParsedRequest<'_>, Value> {
    let Some(obj) = request.as_object() else {
        return Err(error_response(
            "invalid_request",
            "Request must be a JSON object",
        ));
    };
    if let Some(key) = obj.get("get") {
        return parse_get_request(obj, key);
    }
    if let Some(scan) = obj.get("scan") {
        return parse_scan_request(obj, scan);
    }
    if let Some(key) = obj.get("history") {
        return parse_history_request(obj, key);
    }
    if obj.contains_key("changes") || obj.contains_key("goal") {
        return parse_write_request(obj);
    }
    Err(error_response(
        "invalid_request",
        "Unknown request type. Expected get, scan, history, or a write with changes.",
    ))
}

fn execute_request(
    db: &mut Database<crashdb::disk::RealFile>,
    request: ParsedRequest<'_>,
) -> Value {
    match request {
        ParsedRequest::Get { key } => execute_get(db, key),
        ParsedRequest::Scan { from, to } => execute_scan(db, from, to),
        ParsedRequest::History { key } => execute_history(db, key),
        ParsedRequest::Write(tx) => match db.commit(&tx) {
            Ok(tx_id) => json!({"ok": true, "tx": tx_id}),
            Err(e) => db_error_response(&e),
        },
    }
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

fn parse_get_request<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &'a Value,
) -> Result<ParsedRequest<'a>, Value> {
    validate_fields(obj, &["get"])?;
    let Some(key_str) = key.as_str() else {
        return Err(error_response(
            "invalid_request",
            "get: key must be a string",
        ));
    };
    Ok(ParsedRequest::Get { key: key_str })
}

fn execute_get(db: &mut Database<crashdb::disk::RealFile>, key_str: &str) -> Value {
    match db.get(key_str.as_bytes()) {
        Ok(Some(value)) => match String::from_utf8(value) {
            Ok(s) => json!({"ok": true, "value": s}),
            Err(_) => error_response("not_text", "Stored value is not valid UTF-8"),
        },
        Ok(None) => json!({"ok": true, "value": null}),
        Err(e) => db_error_response(&e),
    }
}

fn parse_scan_request<'a>(
    obj: &'a serde_json::Map<String, Value>,
    scan: &'a Value,
) -> Result<ParsedRequest<'a>, Value> {
    validate_fields(obj, &["scan"])?;
    let Some(scan_obj) = scan.as_object() else {
        return Err(error_response(
            "invalid_request",
            "scan: expected an object",
        ));
    };
    validate_fields(scan_obj, &["from", "to"])?;
    let from = match scan_obj.get("from") {
        Some(v) => v
            .as_str()
            .ok_or_else(|| error_response("invalid_request", "scan.from must be a string"))?,
        None => "",
    };
    let to = match scan_obj.get("to") {
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| error_response("invalid_request", "scan.to must be a string"))?,
        ),
        None => None,
    };
    Ok(ParsedRequest::Scan { from, to })
}

fn execute_scan(db: &mut Database<crashdb::disk::RealFile>, from: &str, to: Option<&str>) -> Value {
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
                if crashdb::history::is_header_key(&key) {
                    continue;
                }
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

fn parse_history_request<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &'a Value,
) -> Result<ParsedRequest<'a>, Value> {
    validate_fields(obj, &["history"])?;
    let Some(key_str) = key.as_str() else {
        return Err(error_response(
            "invalid_request",
            "history: key must be a string",
        ));
    };
    Ok(ParsedRequest::History { key: key_str })
}

fn execute_history(db: &mut Database<crashdb::disk::RealFile>, key_str: &str) -> Value {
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

fn parse_write_request<'a>(
    obj: &'a serde_json::Map<String, Value>,
) -> Result<ParsedRequest<'a>, Value> {
    validate_fields(obj, &["goal", "changes"])?;
    let goal = match obj.get("goal") {
        Some(v) => v
            .as_str()
            .ok_or_else(|| error_response("invalid_request", "goal must be a string"))?,
        None => "",
    };
    let Some(changes) = obj.get("changes").and_then(Value::as_array) else {
        return Err(error_response(
            "invalid_request",
            "Write request must have a changes array",
        ));
    };
    if changes.is_empty() {
        return Err(error_response(
            "invalid_request",
            "Write request must have at least one change",
        ));
    }
    let mut tx = Transaction::new(goal);
    let mut seen_keys: HashSet<&'a str> = HashSet::new();
    for change in changes {
        parse_change(change, &mut seen_keys, &mut tx)?;
    }
    Ok(ParsedRequest::Write(tx))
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
        DbError::History(HistoryError::InvalidUtf8) => {
            error_response("not_text", "Stored history goal is not valid UTF-8")
        }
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
mod tests;
