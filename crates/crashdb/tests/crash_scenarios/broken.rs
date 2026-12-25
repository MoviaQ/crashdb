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

fn expect_crash_detection(variant: Breakage, moment: CrashMoment) -> TestResult {
    crash::run_single_scenario(0, moment)?;
    let _armed = Armed::new(variant);
    for seed in 0..64 {
        if let Err(err) = crash::run_single_scenario(seed, moment) {
            eprintln!("breakage report: {variant:?} detected at seed {seed}: {err}");
            return Ok(());
        }
    }
    Err(format!("broken version {variant:?} survived seeds 0..=63").into())
}

fn expect_checksum_detection() -> TestResult {
    corruption::omitted_checksum_scenario()?;
    let _armed = Armed::new(Breakage::OmittedChecksum);
    if let Err(err) = corruption::omitted_checksum_scenario() {
        eprintln!("breakage report: OmittedChecksum detected at seed 16: {err}");
        return Ok(());
    }
    Err("broken version OmittedChecksum was not detected at seed 16".into())
}

pub(crate) fn run_suite() -> TestResult {
    expect_crash_detection(Breakage::NoCommitSync, CrashMoment::AfterAnswerBeforeMark)?;
    expect_crash_detection(
        Breakage::SuperblockBeforePages,
        CrashMoment::CheckpointWritingPages,
    )?;
    expect_crash_detection(
        Breakage::EarlyJournalTruncate,
        CrashMoment::CheckpointBeforeOrDuringJournalTruncate,
    )?;
    expect_crash_detection(
        Breakage::EarlyOldPageReuse,
        CrashMoment::CheckpointWritingPages,
    )?;
    expect_checksum_detection()
}
