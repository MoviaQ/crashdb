mod corruption;
mod crash;
mod model;
mod trace;
mod verify;

use std::error::Error;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(crate) fn env_u64(name: &str) -> TestResult<Option<u64>> {
    match std::env::var(name) {
        Ok(value) => {
            Ok(Some(value.trim().parse::<u64>().map_err(|err| {
                format!("invalid {name}={value:?}: {err}")
            })?))
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

pub(crate) fn format_seeds(seeds: &[u64]) -> String {
    match (seeds.first(), seeds.last()) {
        (Some(first), Some(_)) if seeds.len() == 1 => format!("seed {first}"),
        (Some(first), Some(last)) => format!("seeds {first}..={last}"),
        _ => "no seeds".to_owned(),
    }
}

#[test]
fn random_crash_scenarios() -> TestResult {
    crash::run_suite()
}

#[test]
fn random_corruption_scenarios() -> TestResult {
    corruption::run_suite()
}

#[test]
fn corruption_of_newer_superblock_after_journal_truncate_refuses_to_start() -> TestResult {
    corruption::newer_superblock_after_journal_truncate_refuses_to_start()
}

#[test]
fn corruption_of_both_superblocks_refuses_to_start() -> TestResult {
    corruption::both_superblocks_refuse_to_start()
}

#[test]
fn corruption_of_tree_page_refuses_to_start() -> TestResult {
    corruption::tree_page_refuses_to_start()
}

#[test]
fn corruption_of_confirmed_wal_record_refuses_to_start() -> TestResult {
    corruption::confirmed_wal_record_refuses_to_start()
}

#[test]
fn corruption_detected_via_later_begin_confirmed_through() -> TestResult {
    corruption::detected_via_later_begin_confirmed_through()
}

#[test]
fn corruption_of_mark_starts_with_warning_and_repairs_mark() -> TestResult {
    corruption::mark_starts_with_warning_and_repairs_mark()
}
