use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakage {
    NoCommitSync,
    SuperblockBeforePages,
    EarlyJournalTruncate,
    EarlyOldPageReuse,
    OmittedChecksum,
    AnswerBeforeGroupSync,
    ConditionsIgnoreGroup,
}

impl Breakage {
    const fn bit(self) -> u8 {
        match self {
            Self::NoCommitSync => 1,
            Self::SuperblockBeforePages => 1 << 1,
            Self::EarlyJournalTruncate => 1 << 2,
            Self::EarlyOldPageReuse => 1 << 3,
            Self::OmittedChecksum => 1 << 4,
            Self::AnswerBeforeGroupSync => 1 << 5,
            Self::ConditionsIgnoreGroup => 1 << 6,
        }
    }
}

static ARMED: AtomicU8 = AtomicU8::new(0);

pub fn arm(value: Breakage) {
    let _previous = ARMED.fetch_or(value.bit(), Ordering::SeqCst);
}

pub fn disarm(value: Breakage) {
    let _previous = ARMED.fetch_and(!value.bit(), Ordering::SeqCst);
}

pub fn armed(value: Breakage) -> bool {
    ARMED.load(Ordering::SeqCst) & value.bit() != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Breakage; 7] = [
        Breakage::NoCommitSync,
        Breakage::SuperblockBeforePages,
        Breakage::EarlyJournalTruncate,
        Breakage::EarlyOldPageReuse,
        Breakage::OmittedChecksum,
        Breakage::AnswerBeforeGroupSync,
        Breakage::ConditionsIgnoreGroup,
    ];

    #[test]
    fn bits_are_independent() {
        assert_eq!(ALL.map(Breakage::bit), [1, 2, 4, 8, 16, 32, 64]);
    }
}
