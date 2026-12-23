//! Udawany dysk w pamięci: odcina prąd na wybranej operacji i powtarza to z ziarna.
//!
//! Podstawia się go za bramkę [`Disk`] w testach awarii. Każdy plik ma dwa
//! obrazy: to, co widzi program, i to, co na pewno leży na nośniku. Zmiany między
//! nimi czekają na `sync`. Awaria losuje ich los osobno dla każdego pliku.
//!
//! Zasady modelu:
//!
//! - Zmiana bez `sync` może zginąć, przetrwać w części albo w całości. Późniejsza
//!   może przetrwać bez wcześniejszej, ale nakładające się zapisy nie zamieniają
//!   się kolejnością.
//! - Część zapisu to jego początek, dowolny zestaw sektorów albo sama nowa
//!   długość pliku z zerami w środku.
//! - Udany `sync` pliku i udane `create` są trwałe w każdej awarii.
//! - Nieudany `sync` przesądza los zmian od razu. Następny udany `sync` ich nie
//!   ratuje, choć program dalej widzi je w pliku. Tak zachowuje się Linux.
//! - Nieudany zapis może zostawić swój początek, a nieudane `create` pusty plik,
//!   który pojawi się dopiero po awarii.
//!
//! Poza modelem (zielony test nic o tym nie mówi):
//!
//! - dysk, który kłamie o wykonaniu `sync`, i krótkie odczyty;
//! - ucięty zapis, który psuje utrwalone bajty obok siebie, np. w tym samym sektorze;
//! - śmieci lub stare dane w miejscu utraconego zapisu (tu są poprzednie bajty
//!   albo zera);
//! - powrót starej treści w odczycie po nieudanym `sync`, jeszcze przed awarią;
//! - plik widoczny od razu po nieudanym `create`.

use crate::disk::{Disk, DiskFile, validate_file_name};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Read};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard};

/// Największy plik na udawanym dysku. Chroni pamięć testu przed błędną długością.
pub const MAX_FILE_LEN: usize = 64 * 1024 * 1024;

const SECTOR_SIZE: usize = 512;

/// Usterka przypisana do numeru operacji przez [`SimDisk::inject`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Prąd znika w trakcie operacji.
    Crash,
    /// Operacja zwraca błąd podanego rodzaju, a dysk działa dalej.
    Error(ErrorKind),
}

/// Udawany dysk. Kopie wskazują na ten sam nośnik.
///
/// Po awarii operacje bramki przez tę wartość i jej pliki zwracają już tylko
/// błędy. Dalszą pracę umożliwia nowy dysk z [`Self::restart`]. Sterowanie testem
/// ([`Self::inject`], [`Self::operations`], [`Self::corrupt`]) działa przez każdą kopię.
#[derive(Debug, Clone)]
pub struct SimDisk {
    state: Arc<Mutex<State>>,
    session: u64,
}

impl SimDisk {
    /// Tworzy pusty dysk. Ziarno i kolejność operacji wyznaczają każdy wynik.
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

    /// Liczba wykonanych operacji bramki, także odczytów i operacji nieudanych.
    ///
    /// Restart jej nie zeruje. Niepoprawna nazwa lub rozmiar nie dochodzą do
    /// dysku, więc się nie liczą.
    pub fn operations(&self) -> io::Result<u64> {
        Ok(self.lock()?.operations)
    }

    /// Ustawia usterkę na operacji o danym numerze. Pierwsza operacja ma numer 1.
    ///
    /// Zwraca błąd, gdy ta operacja już była albo ma już usterkę. Usterka za
    /// ostatnią operacją scenariusza nie zadziała, więc test powinien sprawdzić
    /// [`Self::is_crashed`] albo [`Self::operations`].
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

    /// Odcina prąd pomiędzy operacjami.
    pub fn crash(&self) -> io::Result<()> {
        self.lock_running()?.lose_power();
        Ok(())
    }

    /// Czy ta wartość jest martwa po awarii.
    pub fn is_crashed(&self) -> io::Result<bool> {
        Ok(self.is_dead(&*self.lock()?))
    }

    /// Włącza dysk po awarii. Stare wartości i pliki pozostają martwe.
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

    /// Zmienia każdy bajt z zakresu w danych leżących już na nośniku.
    ///
    /// Odmawia, gdy zakres jest pusty lub wykracza poza plik albo gdy plik ma
    /// zmiany, których na nośniku nie ma.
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
        // Utrwalenie katalogu utrwala też brak plików po nieudanych `create`.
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

/// Uchwyt pliku na udawanym dysku.
#[derive(Debug)]
pub struct SimFile {
    disk: SimDisk,
    name: String,
    lock_token: Option<u64>,
}

impl Drop for SimFile {
    fn drop(&mut self) {
        let Some(token) = self.lock_token else {
            return;
        };
        let Ok(mut state) = self.disk.state.lock() else {
            return;
        };
        if let Some(file) = state.files.get_mut(&self.name)
            && file.lock_token == Some(token)
        {
            file.lock_token = None;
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
        for change in file.pending.drain(..) {
            change.apply(&mut file.durable);
        }
        Ok(())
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
    /// Nazwy z nieudanych `create`: plik może się pojawić po awarii.
    ghosts: BTreeSet<String>,
    faults: BTreeMap<u64, Fault>,
    operations: u64,
    /// Numer uruchomienia; uchwyty z wcześniejszych są martwe.
    session: u64,
    next_lock_token: u64,
    crashed: bool,
}

impl State {
    fn next_operation(&mut self) -> Option<Fault> {
        self.operations = self.operations.saturating_add(1);
        self.faults.remove(&self.operations)
    }

    /// Odlicza operację, która sama niczego nie zmienia. Błąd nie zostawia więc śladu,
    /// a awaria rozstrzyga tylko los wcześniejszych zmian.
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
    /// To, co widzi program.
    current: Vec<u8>,
    /// To, co przetrwa każdą awarię.
    durable: Vec<u8>,
    /// Zmiany od ostatniego `sync`, w kolejności wykonania.
    pending: Vec<Change>,
    /// Identyfikator uchwytu trzymającego wyłączną blokadę pliku.
    lock_token: Option<u64>,
}

impl FileState {
    /// Losuje, które oczekujące zmiany trafiły na nośnik.
    fn settle(&mut self, rng: &mut Rng) {
        let pending = std::mem::take(&mut self.pending);
        // Przy niezależnym losie każdej zmiany skrajne wyniki prawie by się nie
        // zdarzały, więc mają osobne przypadki.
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
                // Zapis może zacząć się w środku sektora; dalej idą już całe sektory.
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

    /// Zapis zera bajtów niczego nie zmienia, nawet długości pliku.
    fn is_empty_write(&self) -> bool {
        matches!(self, Self::Write { data, .. } if data.is_empty())
    }

    /// Co zostaje, gdy operacja zwróci błąd: początek zapisu, a z `set_len` nic.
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

/// Zapisuje bajty od `offset` i w razie potrzeby wydłuża obraz zerami.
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

/// `SplitMix64`: ten sam ciąg na każdym systemie, bez zewnętrznej biblioteki.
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

    /// Liczba od 0 do `max` włącznie.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "usize mieści się w u64 (sprawdza to asercja), a wynik nie przekracza max"
    )]
    fn up_to(&mut self, max: usize) -> usize {
        const { assert!(usize::BITS <= u64::BITS) };
        let drawn = self.next_u64();
        // Gdy `max + 1` nie mieści się w u64, dobra jest każda wylosowana liczba.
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

/// Początek zapisu `len` bajtów, o ile jego koniec mieści się w [`MAX_FILE_LEN`].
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

/// Długość pliku, o ile mieści się w [`MAX_FILE_LEN`].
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

        // Z tego ziarna generator losuje największą liczbę u64.
        assert_eq!(Rng(3_558_559_446_808_474_027).up_to(usize::MAX), usize::MAX);
    }
}
