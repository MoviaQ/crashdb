use crate::disk::{Disk, DiskFile, validate_file_name};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Read};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard};

pub const MAX_FILE_LEN: usize = 64 * 1024 * 1024;

const SECTOR_SIZE: usize = 512;

const BACKGROUND_SYNC_WAIT: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Crash,
    Error(ErrorKind),
}

#[derive(Debug, Clone)]
pub struct SimDisk {
    state: Arc<Mutex<State>>,
    session: u64,
}

impl SimDisk {
    pub fn new(seed: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                rng: Rng(seed),
                files: BTreeMap::new(),
                ghosts: BTreeSet::new(),
                faults: BTreeMap::new(),
                operations: 0,
                session: 0,
                next_lock_token: 1,
                crashed: false,
            })),
            session: 0,
        }
    }

    pub fn operations(&self) -> io::Result<u64> {
        Ok(self.lock()?.operations)
    }

    pub fn inject(&self, operation: u64, fault: Fault) -> io::Result<()> {
        let mut state = self.lock()?;
        if operation <= state.operations {
            return Err(invalid(format!("operation {operation} already happened")));
        }
        if state.faults.contains_key(&operation) {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!("operation {operation} already has a fault"),
            ));
        }
        let _none = state.faults.insert(operation, fault);
        Ok(())
    }

    pub fn crash(&self) -> io::Result<()> {
        self.lock_running()?.lose_power();
        Ok(())
    }

    pub fn is_crashed(&self) -> io::Result<bool> {
        Ok(self.is_dead(&*self.lock()?))
    }

    pub fn restart(&self) -> io::Result<Self> {
        let mut state = self.lock()?;
        if !state.crashed {
            return Err(invalid("disk has not crashed".to_owned()));
        }
        state.crashed = false;
        state.session = state.session.wrapping_add(1);
        Ok(Self {
            state: Arc::clone(&self.state),
            session: state.session,
        })
    }

    pub fn corrupt(&self, name: &str, range: Range<u64>) -> io::Result<()> {
        let mut state = self.lock()?;
        let State { files, rng, .. } = &mut *state;
        let file = find(files, name)?;
        if !file.pending.is_empty() || file.current != file.durable {
            return Err(invalid(format!("file {name:?} has changes not on disk")));
        }
        let bytes = usize::try_from(range.start)
            .ok()
            .zip(usize::try_from(range.end).ok())
            .and_then(|(start, end)| file.durable.get_mut(start..end))
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| invalid(format!("no data in range {range:?} of {name:?}")))?;
        for byte in bytes {
            let [mask, ..] = rng.next_u64().to_le_bytes();
            *byte ^= mask.max(1);
        }
        file.current.clone_from(&file.durable);
        Ok(())
    }

    fn lock(&self) -> io::Result<MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|err| io::Error::other(err.to_string()))
    }

    fn lock_running(&self) -> io::Result<MutexGuard<'_, State>> {
        let state = self.lock()?;
        if self.is_dead(&state) {
            return Err(power_loss());
        }
        Ok(state)
    }

    fn is_dead(&self, state: &State) -> bool {
        state.crashed || state.session != self.session
    }

    fn handle(&self, name: &str) -> SimFile {
        SimFile {
            disk: self.clone(),
            name: name.to_owned(),
            lock_token: None,
        }
    }
}

impl Disk for SimDisk {
    type File = SimFile;

    fn create(&self, name: &str) -> io::Result<Self::File> {
        let _path = validate_file_name(name)?;
        let mut state = self.lock_running()?;
        if let Some(fault) = state.next_operation() {
            let _new = state.ghosts.insert(name.to_owned());
            return Err(state.fail(fault));
        }
        if state.files.contains_key(name) {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!("file already exists: {name:?}"),
            ));
        }
        let _none = state.files.insert(name.to_owned(), FileState::default());
        state.ghosts.clear();
        Ok(self.handle(name))
    }

    fn open(&self, name: &str) -> io::Result<Self::File> {
        let _path = validate_file_name(name)?;
        let mut state = self.lock_running()?;
        state.pass_operation()?;
        let _file = find(&mut state.files, name)?;
        Ok(self.handle(name))
    }
}

#[derive(Debug)]
pub struct SimFile {
    disk: SimDisk,
    name: String,
    lock_token: Option<u64>,
}

impl Drop for SimFile {
    fn drop(&mut self) {
        let Ok(mut state) = self.disk.state.lock() else {
            return;
        };
        if self.disk.is_dead(&state) {
            return;
        }
        if let Some(file) = state.files.get_mut(&self.name) {
            if file.sync_due.is_some() {
                file.flush();
            }
            if file.lock_token == self.lock_token {
                file.lock_token = None;
            }
        }
    }
}

impl SimFile {
    fn change(&mut self, change: Change) -> io::Result<()> {
        let mut state = self.disk.lock_running()?;
        let fault = state.next_operation();
        let State { files, rng, .. } = &mut *state;
        let file = find(files, &self.name)?;
        let done = match fault {
            Some(Fault::Error(_)) => change.done_before_error(rng),
            Some(Fault::Crash) | None => Some(change),
        }
        .filter(|change| !change.is_empty_write());
        if let Some(change) = done {
            change.apply(&mut file.current);
            file.pending.push(change);
        }
        fault.map_or(Ok(()), |fault| Err(state.fail(fault)))
    }
}

impl DiskFile for SimFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut state = self.disk.lock_running()?;
        state.pass_operation()?;
        let file = find(&mut state.files, &self.name)?;
        let mut tail = usize::try_from(offset)
            .ok()
            .and_then(|start| file.current.get(start..))
            .unwrap_or_default();
        tail.read(buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.change(Change::Write {
            offset: checked_offset(offset, buf.len())?,
            data: buf.to_vec(),
        })
    }

    fn sync(&mut self) -> io::Result<()> {
        let mut state = self.disk.lock_running()?;
        let fault = state.next_operation();
        let State { files, rng, .. } = &mut *state;
        let file = find(files, &self.name)?;
        if let Some(fault) = fault {
            file.settle(rng);
            return Err(state.fail(fault));
        }
        file.check_background_sync()?;
        file.flush();
        Ok(())
    }

    fn sync_soon(&mut self) -> io::Result<()> {
        let mut state = self.disk.lock_running()?;
        let fault = state.next_operation();
        if let Some(Fault::Crash) = fault {
            return Err(state.fail(Fault::Crash));
        }
        let State {
            files,
            rng,
            operations,
            ..
        } = &mut *state;
        let file = find(files, &self.name)?;
        file.check_background_sync()?;
        if let Some(Fault::Error(kind)) = fault {
            file.settle(rng);
            file.sync_failed = Some(kind);
        } else if file.sync_due.is_none() {
            let wait = u64::try_from(rng.up_to(BACKGROUND_SYNC_WAIT)).unwrap_or(0);
            file.sync_due = Some(operations.saturating_add(wait).saturating_add(1));
        }
        Ok(())
    }

    fn check_sync(&self) -> io::Result<()> {
        let mut state = self.disk.lock_running()?;
        let file = find(&mut state.files, &self.name)?;
        file.check_background_sync()
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.change(Change::SetLen(checked_len(len)?))
    }

    fn len(&self) -> io::Result<u64> {
        let mut state = self.disk.lock_running()?;
        state.pass_operation()?;
        let file = find(&mut state.files, &self.name)?;
        u64::try_from(file.current.len()).map_err(io::Error::other)
    }

    fn try_lock(&mut self) -> io::Result<bool> {
        let mut state = self.disk.lock_running()?;
        state.pass_operation()?;
        let State {
            files,
            next_lock_token,
            ..
        } = &mut *state;
        let file = find(files, &self.name)?;
        if self.lock_token.is_some() {
            return Ok(true);
        }
        if file.lock_token.is_some() {
            return Ok(false);
        }
        let token = *next_lock_token;
        *next_lock_token = next_lock_token.wrapping_add(1);
        file.lock_token = Some(token);
        self.lock_token = Some(token);
        Ok(true)
    }
}

#[derive(Debug)]
struct State {
    rng: Rng,
    files: BTreeMap<String, FileState>,
    ghosts: BTreeSet<String>,
    faults: BTreeMap<u64, Fault>,
    operations: u64,
    session: u64,
    next_lock_token: u64,
    crashed: bool,
}

impl State {
    fn next_operation(&mut self) -> Option<Fault> {
        self.operations = self.operations.saturating_add(1);
        for file in self.files.values_mut() {
            if file.sync_due == Some(self.operations) {
                file.flush();
            }
        }
        self.faults.remove(&self.operations)
    }

    fn pass_operation(&mut self) -> io::Result<()> {
        match self.next_operation() {
            Some(fault) => Err(self.fail(fault)),
            None => Ok(()),
        }
    }

    fn fail(&mut self, fault: Fault) -> io::Error {
        match fault {
            Fault::Error(kind) => io::Error::new(
                kind,
                format!("simulated error at operation {}", self.operations),
            ),
            Fault::Crash => {
                self.lose_power();
                power_loss()
            }
        }
    }

    fn lose_power(&mut self) {
        self.crashed = true;
        for file in self.files.values_mut() {
            file.settle(&mut self.rng);
            file.current.clone_from(&file.durable);
            file.lock_token = None;
            file.sync_due = None;
            file.sync_failed = None;
        }
        for name in std::mem::take(&mut self.ghosts) {
            if self.rng.coin() {
                let _file = self.files.entry(name).or_default();
            }
        }
    }
}

#[derive(Debug, Default)]
struct FileState {
    current: Vec<u8>,
    durable: Vec<u8>,
    pending: Vec<Change>,
    lock_token: Option<u64>,
    sync_due: Option<u64>,
    sync_failed: Option<ErrorKind>,
}

impl FileState {
    fn flush(&mut self) {
        for change in self.pending.drain(..) {
            change.apply(&mut self.durable);
        }
        self.sync_due = None;
    }

    fn check_background_sync(&mut self) -> io::Result<()> {
        match self.sync_failed.take() {
            Some(kind) => Err(io::Error::new(kind, "simulated background sync failure")),
            None => Ok(()),
        }
    }

    fn settle(&mut self, rng: &mut Rng) {
        let pending = std::mem::take(&mut self.pending);
        match rng.up_to(3) {
            0 => {}
            1 => {
                for change in &pending {
                    change.apply(&mut self.durable);
                }
            }
            2 => {
                let whole = rng.up_to(pending.len());
                for change in pending.iter().take(whole) {
                    change.apply(&mut self.durable);
                }
                if let Some(change) = pending.get(whole) {
                    change.apply_part(&mut self.durable, rng);
                }
            }
            _ => {
                for change in &pending {
                    match rng.up_to(2) {
                        0 => {}
                        1 => change.apply(&mut self.durable),
                        _ => change.apply_part(&mut self.durable, rng),
                    }
                }
            }
        }
    }
}

#[derive(Debug)]
enum Change {
    Write { offset: usize, data: Vec<u8> },
    SetLen(usize),
}

impl Change {
    fn apply(&self, image: &mut Vec<u8>) {
        match self {
            Self::Write { offset, data } => write_into(image, *offset, data),
            Self::SetLen(len) => image.resize(*len, 0),
        }
    }

    fn apply_part(&self, image: &mut Vec<u8>, rng: &mut Rng) {
        match self {
            Self::Write { offset, data } if rng.coin() => {
                let (beginning, _lost) = data.split_at(rng.up_to(data.len()));
                write_into(image, *offset, beginning);
            }
            Self::Write { offset, data } => {
                let to_boundary = offset
                    .next_multiple_of(SECTOR_SIZE)
                    .saturating_sub(*offset)
                    .min(data.len());
                let (head, tail) = data.split_at(to_boundary);
                let head = Some(head).filter(|head| !head.is_empty());
                let mut position = *offset;
                for sector in head.into_iter().chain(tail.chunks(SECTOR_SIZE)) {
                    if rng.coin() {
                        write_into(image, position, sector);
                    }
                    position = position.saturating_add(sector.len());
                }
                if rng.coin() {
                    image.resize(image.len().max(position), 0);
                }
            }
            Self::SetLen(len) => {
                let reached = rng.up_to(image.len().abs_diff(*len));
                image.resize(image.len().min(*len).saturating_add(reached), 0);
            }
        }
    }

    fn is_empty_write(&self) -> bool {
        matches!(self, Self::Write { data, .. } if data.is_empty())
    }

    fn done_before_error(self, rng: &mut Rng) -> Option<Self> {
        match self {
            Self::Write { offset, mut data } => {
                data.truncate(rng.up_to(data.len()));
                Some(Self::Write { offset, data })
            }
            Self::SetLen(_) => None,
        }
    }
}

fn write_into(image: &mut Vec<u8>, offset: usize, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let end = offset.saturating_add(bytes.len());
    image.resize(image.len().max(end), 0);
    for (stored, byte) in image.iter_mut().skip(offset).zip(bytes) {
        *stored = *byte;
    }
}

#[derive(Debug)]
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "usize fits in u64 (checked by an assertion), and the result does not exceed max"
    )]
    fn up_to(&mut self, max: usize) -> usize {
        const { assert!(usize::BITS <= u64::BITS) };
        let drawn = self.next_u64();
        let choices = (max as u64).checked_add(1);
        choices
            .and_then(|choices| drawn.checked_rem(choices))
            .unwrap_or(drawn) as usize
    }

    fn coin(&mut self) -> bool {
        self.up_to(1) == 1
    }
}

fn find<'a>(
    files: &'a mut BTreeMap<String, FileState>,
    name: &str,
) -> io::Result<&'a mut FileState> {
    files
        .get_mut(name)
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, format!("no such file: {name:?}")))
}

fn checked_offset(offset: u64, len: usize) -> io::Result<usize> {
    usize::try_from(offset)
        .ok()
        .filter(|start| {
            start
                .checked_add(len)
                .is_some_and(|end| end <= MAX_FILE_LEN)
        })
        .ok_or_else(|| too_large(&format!("{len} bytes at offset {offset} exceed")))
}

fn checked_len(len: u64) -> io::Result<usize> {
    usize::try_from(len)
        .ok()
        .filter(|len| *len <= MAX_FILE_LEN)
        .ok_or_else(|| too_large(&format!("file length {len} exceeds")))
}

fn too_large(what: &str) -> io::Error {
    io::Error::new(
        ErrorKind::FileTooLarge,
        format!("{what} the simulated file limit"),
    )
}

fn invalid(message: String) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, message)
}

fn power_loss() -> io::Error {
    io::Error::other("simulated power loss")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_file_names() {
        let disk = SimDisk::new(7);
        for bad in [
            "",
            ".",
            "..",
            "sub/data.db",
            "/tmp/data.db",
            "data.db/",
            "data.db/.",
            "a\0b",
        ] {
            assert_eq!(
                disk.create(bad).unwrap_err().kind(),
                ErrorKind::InvalidInput,
                "create accepted {bad:?}"
            );
            assert_eq!(
                disk.open(bad).unwrap_err().kind(),
                ErrorKind::InvalidInput,
                "open accepted {bad:?}"
            );
        }
        assert_eq!(disk.operations().unwrap(), 0);
    }

    #[test]
    fn rng_matches_the_reference_splitmix64_sequence() {
        let mut rng = Rng(1_234_567);
        let drawn: Vec<u64> = (0..5).map(|_| rng.next_u64()).collect();
        assert_eq!(
            drawn,
            [
                6_457_827_717_110_365_317,
                3_203_168_211_198_807_973,
                9_817_491_932_198_370_423,
                4_593_380_528_125_082_431,
                16_408_922_859_458_223_821,
            ]
        );
    }

    #[test]
    fn up_to_draws_every_value_including_the_ends() {
        let mut rng = Rng(0);
        let drawn: BTreeSet<usize> = (0..100).map(|_| rng.up_to(3)).collect();
        assert_eq!(drawn, BTreeSet::from([0, 1, 2, 3]));
        assert_eq!(rng.up_to(0), 0);

        assert_eq!(Rng(3_558_559_446_808_474_027).up_to(usize::MAX), usize::MAX);
    }
}
