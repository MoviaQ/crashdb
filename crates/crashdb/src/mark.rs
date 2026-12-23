use std::io::{self, ErrorKind};

use crate::checksum::crc32c;
use crate::disk::{Disk, DiskFile};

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
}

#[derive(Debug)]
pub(crate) struct Mark<F> {
    file: F,
    next_slot: usize,
}

#[derive(Debug)]
pub(crate) struct Loaded<F> {
    pub(crate) mark: Option<Mark<F>>,
    pub(crate) confirmed_through: u64,
    pub(crate) problem: Option<MarkProblem>,
}

impl<F: DiskFile> Mark<F> {
    pub(crate) fn create<D: Disk<File = F>>(disk: &D, confirmed_through: u64) -> io::Result<Self> {
        let mut mark = Self {
            file: disk.create(MARK_FILE)?,
            next_slot: 0,
        };
        for _slot in SLOT_OFFSETS {
            mark.write(confirmed_through)?;
        }
        mark.file.sync()?;
        Ok(mark)
    }

    pub(crate) fn load<D: Disk<File = F>>(disk: &D) -> io::Result<Loaded<F>> {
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
        let mut slots = [None; SLOT_OFFSETS.len()];
        for (slot, offset) in slots.iter_mut().zip(SLOT_OFFSETS) {
            let mut bytes = [0; SLOT_LEN];
            if offset.saturating_add(SLOT_BYTES) <= len {
                file.read_exact_at(offset, &mut bytes)?;
                *slot = decode(&bytes);
            }
        }
        let [first, second] = slots;
        Ok(Loaded {
            mark: Some(Mark {
                file,
                next_slot: usize::from(first > second),
            }),
            confirmed_through: first.max(second).unwrap_or(0),
            problem: slots.contains(&None).then_some(MarkProblem::Damaged),
        })
    }

    pub(crate) fn advance(&mut self, confirmed_through: u64) -> io::Result<()> {
        self.write(confirmed_through)?;
        self.file.sync_soon()
    }

    pub(crate) fn secure(&mut self, confirmed_through: u64) -> io::Result<()> {
        self.write(confirmed_through)?;
        self.file.sync()
    }

    fn write(&mut self, confirmed_through: u64) -> io::Result<()> {
        let [first, second] = SLOT_OFFSETS;
        let offset = if self.next_slot == 0 { first } else { second };
        self.file.write_at(offset, &encode(confirmed_through))?;
        self.next_slot ^= 1;
        Ok(())
    }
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
    let (content, checksum) = bytes.split_at_mut(SLOT_LEN - 4);
    checksum.copy_from_slice(&crc32c(content).to_le_bytes());
    bytes
}

fn decode(bytes: &[u8; SLOT_LEN]) -> Option<u64> {
    let value = bytes.get(8..16)?.try_into().ok()?;
    let confirmed_through = u64::from_le_bytes(value);
    (*bytes == encode(confirmed_through)).then_some(confirmed_through)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{SimDisk, SimFile};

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
        Mark::load(disk).unwrap().mark.unwrap()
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
                Mark::load(&disk).unwrap().confirmed_through,
                3,
                "seed {seed}"
            );
        }
    }
}
