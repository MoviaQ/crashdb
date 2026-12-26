use std::path::PathBuf;
use std::process::{Command, ExitCode};

use crashdb_bench::config::Config;
use crashdb_bench::engine::Result;
use crashdb_bench::{measure, report};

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

fn run() -> Result<()> {
    let mut quick = false;
    let mut target = None;
    for argument in std::env::args_os().skip(1) {
        if argument == "--quick" {
            quick = true;
        } else if target.is_none() {
            target = Some(PathBuf::from(argument));
        } else {
            return Err("usage: crashdb-bench [--quick] [report.md]".into());
        }
    }
    let dir = std::env::current_dir()?
        .join("target")
        .join(format!("bench-data-{}", std::process::id()));
    let config = if quick {
        Config::quick(dir)
    } else {
        Config::full(dir)
    };
    let results = measure::all(&config)?;
    let text = report::render(&config, &results, &machine())?;
    std::fs::remove_dir_all(&config.dir)?;
    match target {
        Some(path) => std::fs::write(path, text)?,
        None => print!("{text}"),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("crashdb-bench: {err}");
            ExitCode::FAILURE
        }
    }
}
