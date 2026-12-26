use std::collections::HashSet;
use std::fmt;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use crashdb::db::{Condition, Database, DbError, Transaction};
use crashdb::disk::RealFs;
use crashdb::format::Settings;
use crashdb::history::{HistoryAnswer, HistoryError};
use crashdb::mark::MarkProblem;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};

const USAGE: &str = r#"crashdb-cli — command-line interface for crashdb

Usage:
  crashdb-cli --help | -h
  crashdb-cli --version | -V
  crashdb-cli create [--require-goal <bool>] [--history-len <n>] <dir>
  crashdb-cli <dir> check
  crashdb-cli check <dir>
  crashdb-cli <dir> settings [--require-goal <bool>] [--history-len <n>]
  crashdb-cli settings [--require-goal <bool>] [--history-len <n>] <dir>
  crashdb-cli <dir> [--file <path>] [<json request>]
  crashdb-cli <dir> [--file <path>] -    (read the request from stdin)
  crashdb-cli <dir>                      (read the request from stdin)
  crashdb-cli --file <path> <dir>        (read the request from a file)

Options:
  --help, -h             Show this help and exit 0.
  --version, -V          Show the version and exit 0.
  --require-goal <bool>  true/yes/1 or false/no/0 (default: true).
  --history-len <n>      Number of transactions kept in history (default: 100000; 0 disables queries).
  --file <path>          Read the JSON request from a file ('-' reads stdin).
  --                     End option parsing; the following arguments are operands.

Flags may appear before or after operands. Use `--` before a directory whose
name looks like a command or option (for example `crashdb-cli -- create check`).

Requests (JSON, see docs/decisions/0012-agent-request-format.md):
  Write:   {"goal": "...", "changes": [{"put": "k", "value": "v", "if_value": "x"}, {"delete": "k2", "if_absent": true}]}
  Read:    {"get": "key"}
  Scan:    {"scan": {"from": "a", "to": "b"}}
  History: {"history": "key"}

Fields:
  Write: goal (optional string unless the database requires it), changes (non-empty array).
    Each change has exactly one of put (string) or delete (string).
    put requires value (string). Optional condition: if_value (string) or if_absent: true.
  Read: get (string key).
  Scan: from (optional string, inclusive, default empty), to (optional string, exclusive).
  History: history (string key).

Exit status: 0 when the response has "ok": true, a text command succeeds, or help
or version is requested; 1 for every "ok": false response, usage error or failed
text command. JSON responses and text command output go to stdout; diagnostics,
warnings and usage errors go to stderr.
"#;

struct CliOutput {
    stdout: String,
    stderr: String,
    success: bool,
}

impl CliOutput {
    fn ok(stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: String::new(),
            success: true,
        }
    }

    fn fail(stderr: impl Into<String>) -> Self {
        Self {
            stdout: String::new(),
            stderr: stderr.into(),
            success: false,
        }
    }

    fn refused(stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: String::new(),
            success: false,
        }
    }

    fn with_stderr(mut self, stderr: String) -> Self {
        self.stderr = stderr;
        self
    }
}

enum Command {
    Help,
    Version,
    Create {
        dir: String,
        changes: SettingsChanges,
    },
    Check {
        dir: String,
    },
    Settings {
        dir: String,
        changes: SettingsChanges,
    },
    Request {
        dir: String,
        input: RequestInput,
    },
}

enum RequestInput {
    Inline(String),
    Stdin,
    File(String),
}

#[derive(Default)]
struct ParsedArgs {
    help: bool,
    positionals: Vec<String>,
    changes: SettingsChanges,
    file: Option<String>,
}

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
    let mut broken_pipe = false;
    if !output.stdout.is_empty() {
        match write_stdout(&output.stdout) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => broken_pipe = true,
            Err(err) => {
                write_stderr(&format!("failed to write output: {err}"));
                return ExitCode::from(1);
            }
        }
    }
    if !output.stderr.is_empty() {
        write_stderr(&output.stderr);
    }
    if broken_pipe {
        return ExitCode::SUCCESS;
    }
    if output.success {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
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

fn usage_error(message: &str) -> String {
    format!("{message}\n\n{USAGE}")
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

fn parse_command(args: &[String]) -> Result<Command, String> {
    let Some(first) = args.first() else {
        return Err(usage_error("missing command or directory argument"));
    };
    match first.as_str() {
        "--help" | "-h" => Ok(Command::Help),
        "--version" | "-V" => {
            if let Some(extra) = args.get(1) {
                return Err(usage_error(&format!(
                    "--version: unexpected argument: {extra}"
                )));
            }
            Ok(Command::Version)
        }
        "--file" => parse_leading_file(args),
        "--" => {
            let Some(dir) = args.get(1) else {
                return Err(usage_error("missing directory argument"));
            };
            let rest = args.get(2..).unwrap_or_default();
            parse_dir_command(dir, rest)
        }
        "create" => parse_create(args.get(1..).unwrap_or_default()),
        "check" => parse_check_command(args.get(1..).unwrap_or_default(), None),
        "settings" => parse_settings_command(args.get(1..).unwrap_or_default(), None),
        other if other.starts_with('-') && other != "-" => {
            Err(usage_error(&format!("unknown argument: {other}")))
        }
        dir => parse_dir_command(dir, args.get(1..).unwrap_or_default()),
    }
}

fn parse_leading_file(args: &[String]) -> Result<Command, String> {
    let Some(path) = args.get(1) else {
        return Err(usage_error("--file: missing path"));
    };
    let Some(dir) = args.get(2) else {
        return Err(usage_error("--file: missing directory argument"));
    };
    let rest = args.get(3..).unwrap_or_default();
    parse_request(dir, rest, Some(path))
}

fn parse_dir_command(dir: &str, rest: &[String]) -> Result<Command, String> {
    match first_positional(rest).as_deref() {
        Some("check") => parse_check_command(rest, Some(dir)),
        Some("settings") => parse_settings_command(rest, Some(dir)),
        _ => parse_request(dir, rest, None),
    }
}

fn first_positional(args: &[String]) -> Option<String> {
    let mut after_double_dash = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if after_double_dash {
            return Some(arg.clone());
        }
        match arg.as_str() {
            "--" => after_double_dash = true,
            "--file" | "--require-goal" | "--history-len" => {
                let _value = iter.next();
            }
            "--help" | "-h" => {}
            other if other.starts_with('-') && other != "-" => {}
            _ => return Some(arg.clone()),
        }
    }
    None
}

fn parse_tokens(
    args: &[String],
    context: &str,
    allow_settings: bool,
    allow_file: bool,
) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs::default();
    let mut after_double_dash = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if !after_double_dash {
            match arg.as_str() {
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                "--help" | "-h" => {
                    parsed.help = true;
                    continue;
                }
                "--require-goal" if allow_settings => {
                    let Some(value) = iter.next() else {
                        return Err(format!("{context}: --require-goal: missing value"));
                    };
                    parsed.changes.require_goal =
                        Some(parse_bool(value).map_err(|e| format!("{context}: {e}"))?);
                    continue;
                }
                "--history-len" if allow_settings => {
                    let Some(value) = iter.next() else {
                        return Err(format!("{context}: --history-len: missing value"));
                    };
                    parsed.changes.history_len = Some(value.parse().map_err(|e| {
                        format!("{context}: --history-len: invalid number: {value}: {e}")
                    })?);
                    continue;
                }
                "--file" if allow_file => {
                    let Some(path) = iter.next() else {
                        return Err(format!("{context}: --file: missing path"));
                    };
                    parsed.file = Some(path.clone());
                    continue;
                }
                other if other.starts_with('-') && other != "-" => {
                    return Err(format!("{context}: unknown argument: {other}"));
                }
                _ => {}
            }
        }
        parsed.positionals.push(arg.clone());
    }
    Ok(parsed)
}

fn parse_create(args: &[String]) -> Result<Command, String> {
    let parsed = parse_tokens(args, "create", true, false)?;
    if parsed.help {
        return Ok(Command::Help);
    }
    let mut positionals = parsed.positionals.into_iter();
    let Some(dir) = positionals.next() else {
        return Err(usage_error("create: missing directory argument"));
    };
    if let Some(extra) = positionals.next() {
        return Err(format!("create: unexpected argument: {extra}"));
    }
    Ok(Command::Create {
        dir,
        changes: parsed.changes,
    })
}

fn parse_check_command(args: &[String], dir_first: Option<&str>) -> Result<Command, String> {
    let parsed = parse_tokens(args, "check", false, false)?;
    if parsed.help {
        return Ok(Command::Help);
    }
    let mut positionals = parsed.positionals.into_iter();
    if let Some(dir) = dir_first {
        match positionals.next() {
            Some(word) if word == "check" => {}
            Some(other) => return Err(format!("check: unexpected argument: {other}")),
            None => return Err("check: missing check operand".to_owned()),
        }
        if let Some(extra) = positionals.next() {
            return Err(format!("check: unexpected argument: {extra}"));
        }
        return Ok(Command::Check {
            dir: dir.to_owned(),
        });
    }
    let Some(dir) = positionals.next() else {
        return Err(usage_error("check: missing directory argument"));
    };
    if let Some(extra) = positionals.next() {
        return Err(format!("check: unexpected argument: {extra}"));
    }
    Ok(Command::Check { dir })
}

fn parse_settings_command(args: &[String], dir_first: Option<&str>) -> Result<Command, String> {
    let parsed = parse_tokens(args, "settings", true, false)?;
    if parsed.help {
        return Ok(Command::Help);
    }
    let mut positionals = parsed.positionals.into_iter();
    if let Some(dir) = dir_first {
        match positionals.next() {
            Some(word) if word == "settings" => {}
            Some(other) => return Err(format!("settings: unexpected argument: {other}")),
            None => return Err("settings: missing settings operand".to_owned()),
        }
        if let Some(extra) = positionals.next() {
            return Err(format!("settings: unexpected argument: {extra}"));
        }
        return Ok(Command::Settings {
            dir: dir.to_owned(),
            changes: parsed.changes,
        });
    }
    let Some(dir) = positionals.next() else {
        return Err(usage_error("settings: missing directory argument"));
    };
    if let Some(extra) = positionals.next() {
        return Err(format!("settings: unexpected argument: {extra}"));
    }
    Ok(Command::Settings {
        dir,
        changes: parsed.changes,
    })
}

fn parse_request(dir: &str, args: &[String], preset_file: Option<&str>) -> Result<Command, String> {
    let parsed = parse_tokens(args, "request", false, true)?;
    if parsed.help {
        return Ok(Command::Help);
    }
    let mut file = parsed.file;
    if let Some(preset) = preset_file {
        if file.is_some() {
            return Err("request: --file: given more than once".to_owned());
        }
        file = Some(preset.to_owned());
    }
    let mut positionals = parsed.positionals.into_iter();
    let operand = positionals.next();
    if let Some(extra) = positionals.next() {
        return Err(format!("request: unexpected argument: {extra}"));
    }
    match (file, operand) {
        (Some(path), None) => Ok(request_with_input(dir, path_to_input(path))),
        (Some(_), Some(operand)) => Err(format!("request: unexpected argument: {operand}")),
        (None, None) => Ok(Command::Request {
            dir: dir.to_owned(),
            input: RequestInput::Stdin,
        }),
        (None, Some(operand)) if operand == "-" => Ok(Command::Request {
            dir: dir.to_owned(),
            input: RequestInput::Stdin,
        }),
        (None, Some(operand)) => Ok(Command::Request {
            dir: dir.to_owned(),
            input: RequestInput::Inline(operand),
        }),
    }
}

fn path_to_input(path: String) -> RequestInput {
    if path == "-" {
        RequestInput::Stdin
    } else {
        RequestInput::File(path)
    }
}

fn request_with_input(dir: &str, input: RequestInput) -> Command {
    Command::Request {
        dir: dir.to_owned(),
        input,
    }
}

fn parse_bool(s: &str) -> Result<bool, String> {
    match s {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!(
            "invalid boolean: {s} (expected true/false, yes/no, or 1/0)"
        )),
    }
}

#[derive(Default)]
struct SettingsChanges {
    require_goal: Option<bool>,
    history_len: Option<u64>,
}

impl SettingsChanges {
    fn changed(&self) -> bool {
        self.require_goal.is_some() || self.history_len.is_some()
    }

    fn apply(&self, mut settings: Settings) -> Settings {
        if let Some(require_goal) = self.require_goal {
            settings.require_goal = require_goal;
        }
        if let Some(history_len) = self.history_len {
            settings.history_len = history_len;
        }
        settings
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

fn warning_line(problem: Option<MarkProblem>) -> String {
    problem.map_or_default(mark_problem_warning)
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
    let disk = match RealFs::new(dir) {
        Ok(disk) => disk,
        Err(e) => return CliOutput::fail(format!("check: {e}")),
    };
    let mut db = match Database::open(&disk) {
        Ok(db) => db,
        Err(e) => return CliOutput::fail(format!("check: {e}")),
    };
    let warning = warning_line(db.mark_problem());
    match db.check() {
        Ok(()) => CliOutput::ok("OK").with_stderr(warning),
        Err(e) => CliOutput::fail(append_stderr(format!("check: {e}"), &warning)),
    }
}

fn cmd_settings(dir: &str, changes: &SettingsChanges) -> CliOutput {
    let disk = match RealFs::new(dir) {
        Ok(disk) => disk,
        Err(e) => return CliOutput::fail(format!("settings: {e}")),
    };
    let mut db = match Database::open(&disk) {
        Ok(db) => db,
        Err(e) => return CliOutput::fail(format!("settings: {e}")),
    };
    let warning = warning_line(db.mark_problem());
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

fn cmd_request(dir: &str, input: &RequestInput) -> CliOutput {
    let request_str = match read_request(input) {
        Ok(text) => text,
        Err(message) => {
            return CliOutput::refused(error_response("invalid_request", &message).to_string());
        }
    };
    let request: Value = match parse_json_strict(&request_str) {
        Ok(value) => value,
        Err(message) => {
            return CliOutput::refused(
                json!({
                    "ok": false,
                    "error": "invalid_request",
                    "message": message
                })
                .to_string(),
            );
        }
    };
    let disk = match RealFs::new(dir) {
        Ok(disk) => disk,
        Err(e) => {
            return CliOutput::refused(
                json!({
                    "ok": false,
                    "error": "storage_error",
                    "message": e.to_string()
                })
                .to_string(),
            );
        }
    };
    let mut db = match Database::open(&disk) {
        Ok(db) => db,
        Err(e) => return CliOutput::refused(db_error_response(&e).to_string()),
    };
    let response = attach_mark_problem(handle_request(&mut db, &request), db.mark_problem());
    let text = response.to_string();
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        CliOutput::ok(text)
    } else {
        CliOutput::refused(text)
    }
}

fn read_request(input: &RequestInput) -> Result<String, String> {
    match input {
        RequestInput::Inline(text) => Ok(text.clone()),
        RequestInput::File(path) => std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read request file {path}: {e}")),
        RequestInput::Stdin => {
            let mut text = String::new();
            let _bytes = io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| format!("failed to read request from stdin: {e}"))?;
            Ok(text)
        }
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
