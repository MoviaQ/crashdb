use crashdb::format::Settings;

pub(super) const USAGE: &str = r#"crashdb-cli — command-line interface for crashdb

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
  --help, -h             Show this help and exit 0 (takes precedence over --version and other arguments).
  --version, -V          Show the version and exit 0 (takes precedence over other arguments except --help).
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

pub(super) struct CliOutput {
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) success: bool,
}

impl CliOutput {
    pub(super) fn ok(stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: String::new(),
            success: true,
        }
    }

    pub(super) fn fail(stderr: impl Into<String>) -> Self {
        Self {
            stdout: String::new(),
            stderr: stderr.into(),
            success: false,
        }
    }

    pub(super) fn refused(stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: String::new(),
            success: false,
        }
    }

    pub(super) fn with_stderr(mut self, stderr: String) -> Self {
        self.stderr = stderr;
        self
    }
}

pub(super) enum Command {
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

pub(super) enum RequestInput {
    Inline(String),
    Stdin,
    File(String),
}

#[derive(Default)]
pub(super) struct SettingsChanges {
    require_goal: Option<bool>,
    history_len: Option<u64>,
}

impl SettingsChanges {
    pub(super) fn changed(&self) -> bool {
        self.require_goal.is_some() || self.history_len.is_some()
    }

    pub(super) fn apply(&self, mut settings: Settings) -> Settings {
        if let Some(require_goal) = self.require_goal {
            settings.require_goal = require_goal;
        }
        if let Some(history_len) = self.history_len {
            settings.history_len = history_len;
        }
        settings
    }
}

struct Flag {
    name: String,
    value: Option<String>,
}

#[derive(Default)]
struct RawArgs {
    leading_separator: bool,
    flags: Vec<Flag>,
    positionals: Vec<String>,
}

#[derive(Default)]
struct Options {
    changes: SettingsChanges,
    file: Option<String>,
}

fn usage_error(message: &str) -> String {
    format!("{message}\n\n{USAGE}")
}

fn parse_raw(args: &[String]) -> RawArgs {
    let mut raw = RawArgs::default();
    let mut options_ended = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if !options_ended {
            match arg.as_str() {
                "--" => {
                    options_ended = true;
                    if raw.positionals.is_empty() {
                        raw.leading_separator = true;
                    }
                    continue;
                }
                "--file" | "--require-goal" | "--history-len" => {
                    let value = iter.next().cloned();
                    raw.flags.push(Flag {
                        name: arg.clone(),
                        value,
                    });
                    continue;
                }
                other if other.starts_with('-') && other != "-" => {
                    raw.flags.push(Flag {
                        name: arg.clone(),
                        value: None,
                    });
                    continue;
                }
                _ => {}
            }
        }
        raw.positionals.push(arg.clone());
    }
    raw
}

fn no_positional_error(flags: &[Flag]) -> String {
    let mut missing_value = None;
    for flag in flags {
        let missing = match flag.name.as_str() {
            "--file" => "--file: missing path",
            "--require-goal" => "--require-goal: missing value",
            "--history-len" => "--history-len: missing value",
            other => return usage_error(&format!("unknown argument: {other}")),
        };
        if flag.value.is_none() && missing_value.is_none() {
            missing_value = Some(missing);
        }
    }
    usage_error(missing_value.unwrap_or("missing command or directory argument"))
}

pub(super) fn parse_command(args: &[String]) -> Result<Command, String> {
    let raw = parse_raw(args);
    if raw
        .flags
        .iter()
        .any(|flag| flag.name == "--help" || flag.name == "-h")
    {
        return Ok(Command::Help);
    }
    if raw
        .flags
        .iter()
        .any(|flag| flag.name == "--version" || flag.name == "-V")
    {
        return Ok(Command::Version);
    }
    let mut positionals = raw.positionals.into_iter();
    let Some(first) = positionals.next() else {
        return Err(no_positional_error(&raw.flags));
    };
    if raw.leading_separator {
        return parse_dir_command(first, positionals, raw.flags);
    }
    match first.as_str() {
        "create" => parse_create(positionals, raw.flags),
        "check" => parse_check_command(positionals, raw.flags),
        "settings" => parse_settings_command(positionals, raw.flags),
        dir => parse_dir_command(dir.to_owned(), positionals, raw.flags),
    }
}

fn parse_dir_command(
    dir: String,
    mut positionals: std::vec::IntoIter<String>,
    flags: Vec<Flag>,
) -> Result<Command, String> {
    let head = positionals.next();
    match head.as_deref() {
        Some("check") => parse_check(dir, positionals, flags),
        Some("settings") => parse_settings(dir, positionals, flags),
        _ => parse_request(dir, head, positionals, flags),
    }
}

fn parse_flags(
    flags: Vec<Flag>,
    context: &str,
    allow_settings: bool,
    allow_file: bool,
) -> Result<Options, String> {
    let mut options = Options::default();
    for flag in flags {
        match flag.name.as_str() {
            "--require-goal" if allow_settings => {
                let Some(value) = flag.value.as_deref() else {
                    return Err(format!("{context}: --require-goal: missing value"));
                };
                if options.changes.require_goal.is_some() {
                    return Err(format!("{context}: --require-goal: given more than once"));
                }
                options.changes.require_goal =
                    Some(parse_bool(value).map_err(|e| format!("{context}: {e}"))?);
            }
            "--history-len" if allow_settings => {
                let Some(value) = flag.value.as_deref() else {
                    return Err(format!("{context}: --history-len: missing value"));
                };
                if options.changes.history_len.is_some() {
                    return Err(format!("{context}: --history-len: given more than once"));
                }
                options.changes.history_len = Some(value.parse().map_err(|e| {
                    format!("{context}: --history-len: invalid number: {value}: {e}")
                })?);
            }
            "--file" if allow_file => {
                let Some(value) = flag.value else {
                    return Err(format!("{context}: --file: missing path"));
                };
                if options.file.is_some() {
                    return Err(format!("{context}: --file: given more than once"));
                }
                options.file = Some(value);
            }
            other => return Err(format!("{context}: unknown argument: {other}")),
        }
    }
    Ok(options)
}

fn parse_create(
    mut positionals: std::vec::IntoIter<String>,
    flags: Vec<Flag>,
) -> Result<Command, String> {
    let options = parse_flags(flags, "create", true, false)?;
    let Some(dir) = positionals.next() else {
        return Err(usage_error("create: missing directory argument"));
    };
    if let Some(extra) = positionals.next() {
        return Err(format!("create: unexpected argument: {extra}"));
    }
    Ok(Command::Create {
        dir,
        changes: options.changes,
    })
}

fn parse_check_command(
    mut positionals: std::vec::IntoIter<String>,
    flags: Vec<Flag>,
) -> Result<Command, String> {
    let _options = parse_flags(flags, "check", false, false)?;
    let Some(dir) = positionals.next() else {
        return Err(usage_error("check: missing directory argument"));
    };
    if let Some(extra) = positionals.next() {
        return Err(format!("check: unexpected argument: {extra}"));
    }
    Ok(Command::Check { dir })
}

fn parse_check(
    dir: String,
    mut positionals: std::vec::IntoIter<String>,
    flags: Vec<Flag>,
) -> Result<Command, String> {
    let _options = parse_flags(flags, "check", false, false)?;
    if let Some(extra) = positionals.next() {
        return Err(format!("check: unexpected argument: {extra}"));
    }
    Ok(Command::Check { dir })
}

fn parse_settings_command(
    mut positionals: std::vec::IntoIter<String>,
    flags: Vec<Flag>,
) -> Result<Command, String> {
    let options = parse_flags(flags, "settings", true, false)?;
    let Some(dir) = positionals.next() else {
        return Err(usage_error("settings: missing directory argument"));
    };
    if let Some(extra) = positionals.next() {
        return Err(format!("settings: unexpected argument: {extra}"));
    }
    Ok(Command::Settings {
        dir,
        changes: options.changes,
    })
}

fn parse_settings(
    dir: String,
    mut positionals: std::vec::IntoIter<String>,
    flags: Vec<Flag>,
) -> Result<Command, String> {
    let options = parse_flags(flags, "settings", true, false)?;
    if let Some(extra) = positionals.next() {
        return Err(format!("settings: unexpected argument: {extra}"));
    }
    Ok(Command::Settings {
        dir,
        changes: options.changes,
    })
}

fn parse_request(
    dir: String,
    operand: Option<String>,
    mut positionals: std::vec::IntoIter<String>,
    flags: Vec<Flag>,
) -> Result<Command, String> {
    let options = parse_flags(flags, "request", false, true)?;
    if let Some(extra) = positionals.next() {
        return Err(format!("request: unexpected argument: {extra}"));
    }
    match (options.file, operand) {
        (Some(path), None) => Ok(request_with_input(dir, path_to_input(path))),
        (Some(_), Some(operand)) => Err(format!("request: unexpected argument: {operand}")),
        (None, None) => Ok(request_with_input(dir, RequestInput::Stdin)),
        (None, Some(operand)) if operand == "-" => Ok(request_with_input(dir, RequestInput::Stdin)),
        (None, Some(operand)) => Ok(request_with_input(dir, RequestInput::Inline(operand))),
    }
}

fn path_to_input(path: String) -> RequestInput {
    if path == "-" {
        RequestInput::Stdin
    } else {
        RequestInput::File(path)
    }
}

fn request_with_input(dir: String, input: RequestInput) -> Command {
    Command::Request { dir, input }
}

pub(super) fn parse_bool(s: &str) -> Result<bool, String> {
    match s {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!(
            "invalid boolean: {s} (expected true/false, yes/no, or 1/0)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, String> {
        let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        parse_command(&owned)
    }

    #[test]
    fn rejects_duplicate_file_flags_in_both_orders() {
        for args in [
            vec!["db", "--file", "a.json", "--file", "b.json"],
            vec!["--file", "a.json", "db", "--file", "b.json"],
        ] {
            let error = parse(&args).err().unwrap();
            assert_eq!(error, "request: --file: given more than once");
        }
    }

    #[test]
    fn rejects_duplicate_settings_flags() {
        let error = parse(&[
            "settings",
            "--require-goal",
            "true",
            "--require-goal",
            "false",
            "db",
        ])
        .err()
        .unwrap();
        assert_eq!(error, "settings: --require-goal: given more than once");
        let error = parse(&["create", "--history-len", "1", "--history-len", "2", "db"])
            .err()
            .unwrap();
        assert_eq!(error, "create: --history-len: given more than once");
    }

    #[test]
    fn parses_dispatch_forms_without_external_process() {
        assert!(matches!(
            parse(&["db", "check"]).unwrap(),
            Command::Check { ref dir } if dir == "db"
        ));
        assert!(matches!(
            parse(&["check", "db"]).unwrap(),
            Command::Check { ref dir } if dir == "db"
        ));
        assert!(matches!(
            parse(&["--", "create", "check"]).unwrap(),
            Command::Check { ref dir } if dir == "create"
        ));
        assert!(matches!(
            parse(&["db", "--require-goal", "no", "settings"]).unwrap(),
            Command::Settings { ref dir, ref changes }
                if dir == "db" && changes.require_goal == Some(false)
        ));
        assert!(matches!(
            parse(&["settings", "db", "--history-len", "5"]).unwrap(),
            Command::Settings { ref dir, ref changes }
                if dir == "db" && changes.history_len == Some(5)
        ));
        assert!(matches!(
            parse(&["create", "--", "--weird"]).unwrap(),
            Command::Create { ref dir, .. } if dir == "--weird"
        ));
        assert!(matches!(
            parse(&["--", "settings", "-"]).unwrap(),
            Command::Request { ref dir, input: RequestInput::Stdin } if dir == "settings"
        ));
    }

    #[test]
    fn double_dash_forces_command_named_directory_after_file_flag() {
        assert!(matches!(
            parse(&["--file", "req.json", "--", "check"]).unwrap(),
            Command::Request { ref dir, input: RequestInput::File(ref path) }
                if dir == "check" && path == "req.json"
        ));
        assert!(matches!(
            parse(&["--file", "req.json", "--", "create"]).unwrap(),
            Command::Request { ref dir, input: RequestInput::File(ref path) }
                if dir == "create" && path == "req.json"
        ));
    }

    #[test]
    fn rejects_options_not_allowed_for_a_command() {
        for args in [
            vec!["db", "--require-goal", "false", r#"{"get":"k"}"#],
            vec!["db", "--history-len", "5", r#"{"get":"k"}"#],
            vec!["db", "check", "--require-goal", "false"],
            vec!["db", "settings", "--file", "req.json"],
            vec!["create", "--file", "req.json", "db"],
        ] {
            let error = parse(&args).err().unwrap();
            assert!(error.contains("unknown argument"), "{args:?}: {error}");
        }
    }

    #[test]
    fn parses_help_and_version_forms() {
        assert!(matches!(parse(&["--help"]).unwrap(), Command::Help));
        assert!(matches!(
            parse(&["create", "--help"]).unwrap(),
            Command::Help
        ));
        assert!(matches!(
            parse(&["--help", "--version"]).unwrap(),
            Command::Help
        ));
        assert!(matches!(
            parse(&["--version", "--help"]).unwrap(),
            Command::Help
        ));
        assert!(matches!(
            parse(&["check", "db", "-h"]).unwrap(),
            Command::Help
        ));
        assert!(matches!(parse(&["--version"]).unwrap(), Command::Version));
        assert!(matches!(parse(&["-V"]).unwrap(), Command::Version));
        assert!(matches!(
            parse(&["check", "db", "--version"]).unwrap(),
            Command::Version
        ));
        assert!(matches!(
            parse(&["check", "db", "-V"]).unwrap(),
            Command::Version
        ));
        assert!(matches!(
            parse(&["--version", "extra"]).unwrap(),
            Command::Version
        ));
        assert!(matches!(parse(&["-V", "extra"]).unwrap(), Command::Version));
        assert!(matches!(
            parse(&["--", "--version"]).unwrap(),
            Command::Request { ref dir, input: RequestInput::Stdin } if dir == "--version"
        ));
        assert!(matches!(
            parse(&["--", "--help"]).unwrap(),
            Command::Request { ref dir, input: RequestInput::Stdin } if dir == "--help"
        ));
    }

    #[test]
    fn reports_accurate_errors_for_flags_without_positionals() {
        assert!(
            parse(&[])
                .err()
                .unwrap()
                .starts_with("missing command or directory argument")
        );
        assert!(
            parse(&["--file", "req.json"])
                .err()
                .unwrap()
                .starts_with("missing command or directory argument")
        );
        assert!(
            parse(&["--require-goal", "false"])
                .err()
                .unwrap()
                .starts_with("missing command or directory argument")
        );
        assert!(
            parse(&["--history-len", "5"])
                .err()
                .unwrap()
                .starts_with("missing command or directory argument")
        );
        assert!(
            parse(&["--file", "req.json", "--nope"])
                .err()
                .unwrap()
                .starts_with("unknown argument: --nope")
        );
        assert!(
            parse(&["--unknown"])
                .err()
                .unwrap()
                .starts_with("unknown argument: --unknown")
        );
        assert!(
            parse(&["--file"])
                .err()
                .unwrap()
                .starts_with("--file: missing path")
        );
        assert!(
            parse(&["--require-goal"])
                .err()
                .unwrap()
                .starts_with("--require-goal: missing value")
        );
        assert!(
            parse(&["--history-len"])
                .err()
                .unwrap()
                .starts_with("--history-len: missing value")
        );
    }
}
