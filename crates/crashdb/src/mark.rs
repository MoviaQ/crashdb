use std::io::{self, ErrorKind};

#[cfg(feature = "test-breakage")]
use crate::breakage::{self, Breakage};
use crate::checksum::crc32c;
use crate::disk::{Disk, DiskFile};
use crate::events::{Event, Events};

pub const MARK_FILE: &str = "data.mark";

pub const SLOT_OFFSETS: [u64; 2] = [0, 4096];

const MAGIC: [u8; 4] = *b"CRMK";
const VERSION: u32 = 1;
const SLOT_LEN: usize = 20;
const SLOT_BYTES: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkProblem {
    Missing,
    Damaged,
    Unreadable(ErrorKind),
}

#[derive(Debug)]
pub(crate) struct Mark<F> {
    file: F,
    next_slot: usize,
    events: Events,
    repair_both: bool,
}

#[derive(Debug)]
pub(crate) struct Loaded<F> {
    pub(crate) mark: Option<Mark<F>>,
    pub(crate) confirmed_through: u64,
    pub(crate) problem: Option<MarkProblem>,
}

impl<F: DiskFile> Mark<F> {
    pub(crate) fn create<D: Disk<File = F>>(
        disk: &D,
        confirmed_through: u64,
        events: Events,
    ) -> io::Result<Self> {
        let mut mark = Self {
            file: disk.create(MARK_FILE)?,
            next_slot: 0,
            events,
            repair_both: false,
        };
        for _slot in SLOT_OFFSETS {
            mark.write(confirmed_through)?;
        }
        mark.events.sync(MARK_FILE);
        mark.file.sync()?;
        Ok(mark)
    }

    pub(crate) fn load<D: Disk<File = F>>(disk: &D, events: Events) -> io::Result<Loaded<F>> {
        let file = match disk.open(MARK_FILE) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(Loaded {
                    mark: None,
                    confirmed_through: 0,
                    problem: Some(MarkProblem::Missing),
                });
            }
            Err(err) => return Err(err),
        };
        let len = file.len()?;
        let [first_offset, second_offset] = SLOT_OFFSETS;
        let first = read_slot(&file, first_offset, len);
        let second = read_slot(&file, second_offset, len);
        let (first, second, unreadable) = match (first, second) {
            (Ok(first), Ok(second)) => (first, second, None),
            (Err(err), Ok(second @ Some(_))) => (None, second, Some(err.kind())),
            (Ok(first @ Some(_)), Err(err)) => (first, None, Some(err.kind())),
            (Err(err), _) | (_, Err(err)) => return Err(err),
        };
        let damaged = (first.is_none() || second.is_none()).then_some(MarkProblem::Damaged);
        Ok(Loaded {
            mark: Some(Mark {
                file,
                next_slot: usize::from(first > second),
                events,
                repair_both: first.is_none() && second.is_none(),
            }),
            confirmed_through: first.max(second).unwrap_or(0),
            problem: unreadable.map(MarkProblem::Unreadable).or(damaged),
        })
    }

    pub(crate) fn advance(&mut self, confirmed_through: u64) -> io::Result<()> {
        self.write_current(confirmed_through)?;
        self.events.emit(|| {
            Event::new("sync")
                .text("file", MARK_FILE)
                .text("when", "background")
        });
        self.file.sync_soon()
    }

    pub(crate) fn check_sync(&self) -> io::Result<()> {
        self.file.check_sync()
    }

    pub(crate) fn secure(&mut self, confirmed_through: u64) -> io::Result<()> {
        self.write_current(confirmed_through)?;
        self.events.sync(MARK_FILE);
        self.file.sync()
    }

    fn write_current(&mut self, confirmed_through: u64) -> io::Result<()> {
        self.write(confirmed_through)?;
        if std::mem::take(&mut self.repair_both) {
            self.write(confirmed_through)?;
        }
        Ok(())
    }

    fn write(&mut self, confirmed_through: u64) -> io::Result<()> {
        let [first, second] = SLOT_OFFSETS;
        let offset = if self.next_slot == 0 { first } else { second };
        self.events.emit(|| {
            Event::new("mark_write")
                .text("file", MARK_FILE)
                .number("confirmed_through", confirmed_through)
        });
        self.file.write_at(offset, &encode(confirmed_through))?;
        self.next_slot ^= 1;
        Ok(())
    }
}

fn read_slot(file: &impl DiskFile, offset: u64, len: u64) -> io::Result<Option<u64>> {
    if offset.saturating_add(SLOT_BYTES) > len {
        return Ok(None);
    }
    let mut bytes = [0; SLOT_LEN];
    file.read_exact_at(offset, &mut bytes)?;
    Ok(decode(&bytes))
}

fn encode(confirmed_through: u64) -> [u8; SLOT_LEN] {
    let mut bytes = [0; SLOT_LEN];
    let fields = MAGIC
        .into_iter()
        .chain(VERSION.to_le_bytes())
        .chain(confirmed_through.to_le_bytes());
    for (target, byte) in bytes.iter_mut().zip(fields) {
        *target = byte;
    }
    #[cfg(feature = "test-breakage")]
    let omit = breakage::armed(Breakage::OmittedChecksum);
    #[cfg(not(feature = "test-breakage"))]
    let omit = false;
    if !omit {
        let (content, checksum) = bytes.split_at_mut(SLOT_LEN - 4);
        checksum.copy_from_slice(&crc32c(content).to_le_bytes());
    }
    bytes
}

fn decode(bytes: &[u8; SLOT_LEN]) -> Option<u64> {
    let value = bytes.get(8..16)?.try_into().ok()?;
    let confirmed_through = u64::from_le_bytes(value);
    let expected = encode(confirmed_through);
    #[cfg(feature = "test-breakage")]
    let omit = breakage::armed(Breakage::OmittedChecksum);
    #[cfg(not(feature = "test-breakage"))]
    let omit = false;
    let matches = if omit {
        bytes.get(..(SLOT_LEN - 4))? == expected.get(..(SLOT_LEN - 4))?
    } else {
        *bytes == expected
    };
    matches.then_some(confirmed_through)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{Fault, SimDisk, SimFile};

    fn values(disk: &SimDisk) -> [Option<u64>; 2] {
        let file = disk.open(MARK_FILE).unwrap();
        SLOT_OFFSETS.map(|offset| {
            let mut bytes = [0; SLOT_LEN];
            file.read_exact_at(offset, &mut bytes).unwrap();
            decode(&bytes)
        })
    }

    fn holding(disk: &SimDisk, slots: [u64; 2]) -> Mark<SimFile> {
        let mut file = disk.create(MARK_FILE).unwrap();
        for (offset, value) in SLOT_OFFSETS.into_iter().zip(slots) {
            file.write_at(offset, &encode(value)).unwrap();
        }
        file.sync().unwrap();
        Mark::load(disk, Events::default()).unwrap().mark.unwrap()
    }

    #[test]
    fn one_invalid_slot_is_reported_as_damaged() {
        for (offset, left) in SLOT_OFFSETS.into_iter().zip([4, 3]) {
            let disk = SimDisk::new(1);
            drop(holding(&disk, [3, 4]));
            let mut file = disk.open(MARK_FILE).unwrap();
            file.write_at(offset, &[0; SLOT_LEN]).unwrap();
            file.sync().unwrap();
            let loaded = Mark::load(&disk, Events::default()).unwrap();
            assert_eq!(loaded.problem, Some(MarkProblem::Damaged));
            assert_eq!(loaded.confirmed_through, left);
        }
    }

    #[test]
    fn one_unreadable_slot_does_not_block_and_keeps_its_cause() {
        for failing in 0..2 {
            let disk = SimDisk::new(1);
            drop(holding(&disk, [3, 4]));
            let first_read = disk.operations().unwrap().saturating_add(3);
            disk.inject(
                first_read.saturating_add(failing),
                Fault::Error(ErrorKind::PermissionDenied),
            )
            .unwrap();
            let loaded = Mark::load(&disk, Events::default()).unwrap();
            assert_eq!(
                loaded.problem,
                Some(MarkProblem::Unreadable(ErrorKind::PermissionDenied))
            );
            assert_eq!(loaded.confirmed_through, if failing == 0 { 4 } else { 3 });
        }
    }

    #[test]
    fn a_mark_with_no_readable_slot_is_an_error() {
        let disk = SimDisk::new(1);
        drop(holding(&disk, [3, 4]));
        let first_read = disk.operations().unwrap().saturating_add(3);
        for read in [first_read, first_read.saturating_add(1)] {
            disk.inject(read, Fault::Error(ErrorKind::PermissionDenied))
                .unwrap();
        }
        assert_eq!(
            Mark::load(&disk, Events::default()).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn mixed_unreadable_and_invalid_slot_returns_the_disk_error() {
        for (invalid_slot, failing_slot) in [(0, 1), (1, 0)] {
            let disk = SimDisk::new(1);
            drop(holding(&disk, [3, 4]));
            let mut file = disk.open(MARK_FILE).unwrap();
            file.write_at(SLOT_OFFSETS[invalid_slot], &[0; SLOT_LEN])
                .unwrap();
            file.sync().unwrap();
            let first_read = disk.operations().unwrap().saturating_add(3);
            disk.inject(
                first_read.saturating_add(failing_slot),
                Fault::Error(ErrorKind::PermissionDenied),
            )
            .unwrap();
            assert_eq!(
                Mark::load(&disk, Events::default()).unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
        }
    }

    #[test]
    fn two_invalid_slots_open_as_damaged_with_zero() {
        let disk = SimDisk::new(1);
        drop(holding(&disk, [3, 4]));
        let mut file = disk.open(MARK_FILE).unwrap();
        for offset in SLOT_OFFSETS {
            file.write_at(offset, &[0; SLOT_LEN]).unwrap();
        }
        file.sync().unwrap();
        let loaded = Mark::load(&disk, Events::default()).unwrap();
        assert_eq!(loaded.problem, Some(MarkProblem::Damaged));
        assert_eq!(loaded.confirmed_through, 0);
    }

    #[test]
    fn a_new_value_replaces_the_older_slot() {
        for (slots, expected) in [
            ([3, 4], [Some(5), Some(4)]),
            ([4, 3], [Some(4), Some(5)]),
            ([4, 4], [Some(5), Some(4)]),
        ] {
            let disk = SimDisk::new(1);
            holding(&disk, slots).advance(5).unwrap();
            assert_eq!(values(&disk), expected, "{slots:?}");
        }
    }

    #[test]
    fn a_secured_value_survives_an_immediate_crash() {
        for seed in 0..100 {
            let disk = SimDisk::new(seed);
            holding(&disk, [1, 2]).secure(3).unwrap();
            disk.crash().unwrap();
            let disk = disk.restart().unwrap();
            assert_eq!(
                Mark::load(&disk, Events::default())
                    .unwrap()
                    .confirmed_through,
                3,
                "seed {seed}"
            );
        }
    }
}
