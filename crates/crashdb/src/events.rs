use std::fmt::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const HEADER: &str = r#"{"format":"crashdb-events","version":1}"#;

#[derive(Clone, Debug, Default)]
pub struct EventLog {
    lines: Arc<Mutex<Vec<String>>>,
}

impl EventLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn crash(&self) {
        self.add(&Event::new("crash"));
    }

    pub fn to_jsonl(&self) -> String {
        let mut text = format!("{HEADER}\n");
        for line in self.lines().iter() {
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    fn add(&self, event: &Event) {
        let mut lines = self.lines();
        let number = lines.len().saturating_add(1);
        lines.push(format!("{{\"n\":{number},{}}}", event.0));
    }

    fn lines(&self) -> MutexGuard<'_, Vec<String>> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Events(Option<EventLog>);

impl Events {
    pub(crate) fn new(log: Option<EventLog>) -> Self {
        Self(log)
    }

    pub(crate) fn emit(&self, event: impl FnOnce() -> Event) {
        if let Some(log) = &self.0 {
            log.add(&event());
        }
    }

    pub(crate) fn sync(&self, file: &str) {
        self.emit(|| Event::new("sync").text("file", file));
    }
}

pub(crate) struct Event(String);

impl Event {
    pub(crate) fn new(name: &str) -> Self {
        Self(format!("\"event\":{}", Quoted(name)))
    }

    pub(crate) fn text(self, name: &str, value: &str) -> Self {
        self.raw(name, format_args!("{}", Quoted(value)))
    }

    pub(crate) fn number(self, name: &str, value: impl Into<u128>) -> Self {
        self.raw(name, format_args!("{}", value.into()))
    }

    pub(crate) fn size(self, name: &str, value: usize) -> Self {
        self.raw(name, format_args!("{value}"))
    }

    pub(crate) fn bytes(self, name: &str, value: &[u8]) -> Self {
        self.raw(name, format_args!("{}", Bytes(value)))
    }

    pub(crate) fn optional_bytes(self, name: &str, value: Option<&[u8]>) -> Self {
        match value {
            Some(value) => self.bytes(name, value),
            None => self.raw(name, format_args!("null")),
        }
    }

    pub(crate) fn byte_list<'a>(
        self,
        name: &str,
        values: impl IntoIterator<Item = &'a [u8]>,
    ) -> Self {
        let items: Vec<String> = values
            .into_iter()
            .map(|value| Bytes(value).to_string())
            .collect();
        self.raw(name, format_args!("[{}]", items.join(",")))
    }

    fn raw(self, name: &str, value: fmt::Arguments<'_>) -> Self {
        Self(format!("{},{}:{value}", self.0, Quoted(name)))
    }
}

struct Quoted<'a>(&'a str);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for character in self.0.chars() {
            match character {
                '"' => f.write_str("\\\"")?,
                '\\' => f.write_str("\\\\")?,
                '\n' => f.write_str("\\n")?,
                control if control < ' ' => write!(f, "\\u{:04x}", u32::from(control))?,
                other => f.write_char(other)?,
            }
        }
        f.write_char('"')
    }
}

struct Bytes<'a>(&'a [u8]);

impl fmt::Display for Bytes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Ok(text) = std::str::from_utf8(self.0) {
            return Quoted(text).fmt(f);
        }
        f.write_str("{\"hex\":\"")?;
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        f.write_str("\"}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_json_requires() {
        assert_eq!(
            Quoted("a\"b\\c\nd\u{1}\tę ").to_string(),
            r#""a\"b\\c\nd\u0001\u0009ę ""#
        );
    }
}
