use std::process::ExitCode;

use crashdb_bench::cli;
use crashdb_bench::engine::Result;

fn run() -> Result<()> {
    let dir = std::env::current_dir()?
        .join("target")
        .join(format!("bench-data-{}", std::process::id()));
    let (config, target) = cli::parse(std::env::args_os().skip(1), dir)?;
    cli::execute(&config, target.as_deref())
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
