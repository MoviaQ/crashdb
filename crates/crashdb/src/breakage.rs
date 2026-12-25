use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakage {
    NoCommitSync,
    SuperblockBeforePages,
    EarlyJournalTruncate,
    EarlyOldPageReuse,
    OmittedChecksum,
}

impl Breakage {
    const fn bit(self) -> u8 {
        match self {
            Self::NoCommitSync => 1,
            Self::SuperblockBeforePages => 1 << 1,
            Self::EarlyJournalTruncate => 1 << 2,
            Self::EarlyOldPageReuse => 1 << 3,
            Self::OmittedChecksum => 1 << 4,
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

    const ALL: [Breakage; 5] = [
        Breakage::NoCommitSync,
        Breakage::SuperblockBeforePages,
        Breakage::EarlyJournalTruncate,
        Breakage::EarlyOldPageReuse,
        Breakage::OmittedChecksum,
    ];

    #[test]
    fn bits_are_independent() {
        assert_eq!(ALL.map(|value| value.bit()), [1, 2, 4, 8, 16]);
    }
}
