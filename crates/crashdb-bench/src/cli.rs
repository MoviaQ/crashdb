use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::engine::{DirGuard, Result};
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
    let cleanup = DirGuard::new(&config.dir);
    let results = measure::all(config)?;
    let text = report::render(config, &results, &machine())?;
    cleanup.remove()?;
    match target {
        Some(path) => std::fs::write(path, text)?,
        None => print!("{text}"),
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn parse_cpu_field(text: &str, keys: &[&str]) -> Option<String> {
    for wanted in keys {
        for line in text.lines() {
            if let Some((key, value)) = line.split_once(':')
                && key.trim() == *wanted
            {
                let value = value.trim();
                if !value.is_empty() && value != "unknown" {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn detect_cpu_with(
    cpuinfo: Option<&str>,
    lscpu: Option<&str>,
    uname_p: &str,
    uname_m: &str,
) -> String {
    if let Some(model) = cpuinfo
        .and_then(|text| parse_cpu_field(text, &["model name", "Model", "Hardware", "Processor"]))
    {
        return model;
    }
    if let Some(model) = lscpu.and_then(|text| parse_cpu_field(text, &["Model name"])) {
        return model;
    }
    let processor = uname_p.trim();
    if !processor.is_empty() && processor != "unknown" && !processor.starts_with("not detected") {
        return processor.to_owned();
    }
    uname_m.trim().to_owned()
}

#[cfg(any(target_os = "linux", test))]
fn output_ok(program: &str, arguments: &[&str]) -> Option<String> {
    Command::new(program)
        .args(arguments)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn detect_cpu() -> String {
    #[cfg(target_os = "macos")]
    {
        output("sysctl", &["-n", "machdep.cpu.brand_string"])
    }
    #[cfg(target_os = "linux")]
    {
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").ok();
        let lscpu = output_ok("lscpu", &[]);
        let uname_p = output("uname", &["-p"]);
        let uname_m = output("uname", &["-m"]);
        detect_cpu_with(cpuinfo.as_deref(), lscpu.as_deref(), &uname_p, &uname_m)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        output("uname", &["-p"])
    }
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
    let cpu = detect_cpu();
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

    #[test]
    fn parse_cpu_field_prefers_model_name_and_skips_blank_or_unknown() {
        let x86 = "processor\t: 0\nmodel name\t: Intel Xeon E5\n";
        assert_eq!(
            parse_cpu_field(x86, &["model name", "Model", "Hardware", "Processor"]),
            Some("Intel Xeon E5".to_owned())
        );

        let arm = "Processor\t: AArch64\nModel\t: Raspberry Pi 5\n";
        assert_eq!(
            parse_cpu_field(arm, &["model name", "Model", "Hardware", "Processor"]),
            Some("Raspberry Pi 5".to_owned())
        );

        let unknown = "model name\t: unknown\nHardware\t:   \n";
        assert_eq!(
            parse_cpu_field(unknown, &["model name", "Model", "Hardware", "Processor"]),
            None
        );

        let lscpu = "Architecture: x86_64\nModel name: AMD EPYC 7763\n";
        assert_eq!(
            parse_cpu_field(lscpu, &["Model name"]),
            Some("AMD EPYC 7763".to_owned())
        );
    }

    #[test]
    fn detect_cpu_with_falls_back_from_cpuinfo_to_lscpu_then_uname() {
        assert_eq!(
            detect_cpu_with(
                Some("model name : Intel Core\n"),
                Some("Model name: AMD\n"),
                "x86_64",
                "x86_64",
            ),
            "Intel Core"
        );
        assert_eq!(
            detect_cpu_with(
                Some("processor : 0\n"),
                Some("Model name: AMD EPYC\n"),
                "unknown",
                "x86_64",
            ),
            "AMD EPYC"
        );
        assert_eq!(detect_cpu_with(None, None, "armv7l", "aarch64"), "armv7l");
        assert_eq!(detect_cpu_with(None, None, "unknown", "aarch64"), "aarch64");
        assert_eq!(
            detect_cpu_with(None, None, "not detected (uname: fail)", "x86_64"),
            "x86_64"
        );
    }

    #[test]
    fn output_ok_returns_trimmed_stdout_only_on_success() {
        assert_eq!(output_ok("echo", &["found"]), Some("found".to_owned()));
        assert_eq!(output_ok("false", &[]), None);
        assert_eq!(output_ok("no-such-program-here", &[]), None);
    }

    #[test]
    fn detect_cpu_returns_a_non_empty_name() {
        let cpu = detect_cpu();
        assert_ne!(cpu.trim(), "");
        assert_ne!(cpu, "xyzzy");
    }

    #[test]
    fn dir_guard_removes_directory_on_drop_and_remove() {
        let base = std::env::temp_dir().join(format!("crashdb-bench-guard-{}", std::process::id()));
        let dropped = base.join("dropped");
        std::fs::create_dir_all(&dropped).unwrap();
        {
            let _guard = DirGuard::new(&dropped);
        }
        assert!(!dropped.exists());

        let removed = base.join("removed");
        std::fs::create_dir_all(&removed).unwrap();
        DirGuard::new(&removed).remove().unwrap();
        assert!(!removed.exists());

        let file = base.join("not-a-dir");
        std::fs::write(&file, b"file").unwrap();
        let err = DirGuard::new(&file).remove().unwrap_err();
        assert!(file.exists(), "{err}");

        std::fs::remove_dir_all(&base).unwrap();
    }
}
