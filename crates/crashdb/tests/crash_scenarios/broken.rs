use crashdb::breakage::{self, Breakage};

use crate::TestResult;
use crate::corruption;
use crate::crash;
use crate::trace::CrashMoment;

struct Armed(Breakage);

impl Armed {
    fn new(value: Breakage) -> Self {
        breakage::arm(value);
        Self(value)
    }
}

impl Drop for Armed {
    fn drop(&mut self) {
        breakage::disarm(self.0);
    }
}

fn expect_crash_detection(
    variant: Breakage,
    moment: CrashMoment,
    seed: u64,
    expected: &str,
) -> TestResult {
    crash::run_single_scenario(seed, moment)?;
    let _armed = Armed::new(variant);
    match crash::run_single_scenario(seed, moment) {
        Err(err) if err.to_string().contains(expected) => {
            eprintln!("breakage report: {variant:?} detected at seed {seed}: {err}");
            Ok(())
        }
        Err(err) => Err(format!(
            "broken version {variant:?} failed before expected detection: {err}"
        )
        .into()),
        Ok(()) => Err(format!("broken version {variant:?} survived seed {seed}").into()),
    }
}

fn expect_checksum_detection() -> TestResult {
    if corruption::omitted_checksum_scenario()? {
        return Err("correct engine returned a corrupted value".into());
    }
    let _armed = Armed::new(Breakage::OmittedChecksum);
    corruption::checksum_encoding_scenario()?;
    if corruption::omitted_checksum_scenario()? {
        eprintln!("breakage report: OmittedChecksum detected at seed 16: corrupted value returned");
        return Ok(());
    }
    Err("broken version OmittedChecksum was not detected at seed 16".into())
}

pub(crate) fn run_suite() -> TestResult {
    expect_crash_detection(
        Breakage::NoCommitSync,
        CrashMoment::AfterAnswerBeforeMark,
        0,
        "tx id mismatch",
    )?;
    expect_crash_detection(
        Breakage::SuperblockBeforePages,
        CrashMoment::CheckpointWritingPages,
        0,
        "data file has",
    )?;
    expect_crash_detection(
        Breakage::EarlyJournalTruncate,
        CrashMoment::CheckpointBeforeOrDuringJournalTruncate,
        2,
        "confirmed data is lost",
    )?;
    expect_crash_detection(
        Breakage::EarlyOldPageReuse,
        CrashMoment::CheckpointWritingPages,
        0,
        "newer than the superblock",
    )?;
    expect_checksum_detection()
}
