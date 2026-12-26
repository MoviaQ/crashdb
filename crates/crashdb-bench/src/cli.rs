use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::engine::Result;
use crate::{measure, report};

pub const USAGE: &str = "usage: crashdb-bench [--quick] [report.md]";

pub fn parse(
    arguments: impl IntoIterator<Item = OsString>,
    dir: PathBuf,
) -> Result<(Config, Option<PathBuf>)> {
    let mut quick = false;
    let mut target = None;
    for argument in arguments {
        if argument == "--quick" {
            quick = true;
        } else if target.is_none() && !argument.to_string_lossy().starts_with('-') {
            target = Some(PathBuf::from(argument));
        } else {
            return Err(USAGE.into());
        }
    }
    let config = if quick {
        Config::quick(dir)
    } else {
        Config::full(dir)
    };
    Ok((config, target))
}

pub fn execute(config: &Config, target: Option<&Path>) -> Result<()> {
    let results = measure::all(config)?;
    let text = report::render(config, &results, &machine())?;
    std::fs::remove_dir_all(&config.dir)?;
    match target {
        Some(path) => std::fs::write(path, text)?,
        None => print!("{text}"),
    }
    Ok(())
}

fn output(program: &str, arguments: &[&str]) -> String {
    match Command::new(program).args(arguments).output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        Ok(output) => format!("not detected ({program}: {})", output.status),
        Err(err) => format!("not detected ({program}: {err})"),
    }
}

fn machine() -> String {
    let cpu = if cfg!(target_os = "macos") {
        output("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        output("uname", &["-p"])
    };
    format!(
        "- date: {}\n- system: {}\n- processor: {cpu}\n- commit: {}\n- SQLite {} (bundled), {}",
        output("date", &["+%Y-%m-%d"]),
        output("uname", &["-srm"]),
        output("git", &["describe", "--always", "--dirty"]),
        rusqlite::version(),
        heed::lmdb_version().string,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_trimmed_text_or_the_reason_it_is_missing() {
        assert_eq!(output("echo", &["found"]), "found");
        assert!(output("false", &[]).starts_with("not detected (false: exit status"));
        assert!(output("no-such-program-here", &[]).starts_with("not detected (no-such-program"));
    }

    #[test]
    fn machine_names_the_system_and_both_libraries() {
        let text = machine();
        for part in [
            "- system: ",
            "- processor: ",
            "- commit: ",
            "SQLite 3",
            "LMDB",
        ] {
            assert!(text.contains(part), "{text}");
        }
    }
}
