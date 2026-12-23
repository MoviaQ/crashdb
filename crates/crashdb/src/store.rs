//! Plik danych `data.db`: tworzenie, otwieranie i checkpoint drzewa.
//!
//! Plik składa się z miejsc po [`PAGE_SIZE`] bajtów. Miejsca 0 i 1 zajmują
//! superblocki, a strona drzewa o numerze `N` leży w miejscu `N`. Superblock o
//! generacji nieparzystej leży w miejscu 0, a o parzystej w miejscu 1, więc nowy
//! zawsze zastępuje starszy z dwóch.
//!
//! Strona, do której prowadzi obowiązujący superblock, nigdy nie jest nadpisywana
//! (decyzja 0005). Wolne są wszystkie pozostałe, dlatego lista wolnych stron nie
//! jest zapisywana.
//!
//! Strony drzewa są czytane i zapisywane przez cache o stałej liczbie ramek
//! (CD-008). Zmiany od ostatniego checkpointu giną przy awarii, dopóki nie
//! powstanie dziennik (CD-011).

use std::error::Error;
use std::fmt;
use std::io::{self, ErrorKind};
use std::num::NonZeroUsize;
use std::ops::{Range, RangeBounds};

use crate::cache::CacheError;
use crate::disk::{Disk, DiskFile};
use crate::format::{
    CHECKSUM_SIZE, FormatError, PAGE_SIZE, Page, PageType, SUPERBLOCK_HEADER_SIZE, Settings,
    Superblock, WAL_ID_LEN, select_superblock,
};
use crate::tree::{Scan, Tree, TreeError};

/// Nazwa pliku danych w katalogu bazy.
pub const DATA_FILE: &str = "data.db";

/// Domyślna liczba ramek cache stron (1024 strony, czyli 4 MiB).
pub const DEFAULT_CACHE_FRAMES: usize = 1024;

const PAGE_LEN: u64 = 4096;
const _: () = assert!(PAGE_SIZE == 4096);

/// Numer pierwszej strony drzewa, zaraz za superblockami.
pub(crate) const FIRST_PAGE_ID: u64 = 2;

/// Liczba miejsc w pliku nowej bazy: superblocki i pusty liść.
const NEW_PAGE_COUNT: u64 = 3;

/// Dokąd sięga checkpoint i jaki dziennik obowiązuje po nim.
///
/// Podaje to właściciel dziennika. `wal_id` musi być za każdym razem nowy i losowy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogPosition {
    pub tx_id: u64,
    pub lsn: u64,
    pub wal_id: [u8; WAL_ID_LEN],
}

/// Błąd pliku danych.
#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Tree(TreeError),
    /// Nie ma poprawnego superblocku albo jego wersja jest nieznana.
    Superblock(FormatError),
    /// Najnowszy superblock leży w miejscu przeznaczonym dla drugiego.
    MisplacedSuperblock {
        generation: u64,
    },
    DamagedPage {
        page_id: u64,
        cause: FormatError,
    },
    /// Na miejscu strony leży strona o innym numerze.
    WrongPage {
        page_id: u64,
        found: u64,
    },
    /// Stronę nadpisał już nowszy checkpoint, którego superblock zginął.
    PageNewerThanSuperblock {
        page_id: u64,
        page: u64,
        superblock: u64,
    },
    PageOutOfRange {
        page_id: u64,
        page_count: u64,
    },
    /// Plik jest krótszy, niż mówi superblock.
    FileTooShort {
        len: u64,
        page_count: u64,
    },
    /// Tworzenie bazy zostało przerwane, więc bazy jeszcze nie ma.
    Unfinished,
    /// Baza jest już otwarta przez inny uchwyt lub proces.
    AlreadyOpen,
    AlreadyExists,
    GenerationsExhausted,
    /// Po błędzie zapisu superblocku nie wiadomo, która wersja leży na dysku.
    NeedsReopen,
    /// Cache stron musi mieć co najmniej jedną ramkę.
    InvalidCacheSize,
    /// Wszystkie ramki cache są w użyciu, więc nie da się wczytać kolejnej strony.
    CacheAllInUse,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "błąd dysku: {err}"),
            Self::Tree(err) => err.fmt(f),
            Self::Superblock(err) => write!(f, "nie da się odczytać superblocku: {err}"),
            Self::MisplacedSuperblock { generation } => {
                write!(f, "superblock generacji {generation} leży w złym miejscu")
            }
            Self::DamagedPage { page_id, cause } => {
                write!(f, "uszkodzona strona {page_id}: {cause}")
            }
            Self::WrongPage { page_id, found } => {
                write!(f, "w miejscu strony {page_id} leży strona {found}")
            }
            Self::PageNewerThanSuperblock {
                page_id,
                page,
                superblock,
            } => write!(
                f,
                "strona {page_id} ma generację {page}, nowszą niż superblock ({superblock})"
            ),
            Self::PageOutOfRange {
                page_id,
                page_count,
            } => write!(
                f,
                "drzewo prowadzi do strony {page_id}, a plik ma {page_count} miejsc"
            ),
            Self::FileTooShort { len, page_count } => write!(
                f,
                "plik danych ma {len} B, a powinien mieć {page_count} stron po {PAGE_SIZE} B"
            ),
            Self::Unfinished => write!(
                f,
                "tworzenie bazy zostało przerwane; utwórz ją ponownie, żeby je dokończyć"
            ),
            Self::AlreadyOpen => write!(f, "baza jest już otwarta"),
            Self::AlreadyExists => write!(f, "plik danych już istnieje"),
            Self::GenerationsExhausted => write!(f, "skończyły się numery generacji"),
            Self::NeedsReopen => write!(
                f,
                "poprzedni zapis superblocku się nie udał; otwórz bazę ponownie"
            ),
            Self::InvalidCacheSize => write!(f, "cache stron musi mieć co najmniej jedną ramkę"),
            Self::CacheAllInUse => write!(f, "wszystkie ramki cache są w użyciu"),
        }
    }
}

impl Error for StoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Tree(err) => Some(err),
            Self::Superblock(err) | Self::DamagedPage { cause: err, .. } => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<TreeError> for StoreError {
    fn from(err: TreeError) -> Self {
        Self::Tree(err)
    }
}

impl From<CacheError<StoreError>> for StoreError {
    fn from(err: CacheError<StoreError>) -> Self {
        match err {
            CacheError::AllInUse => Self::CacheAllInUse,
            CacheError::Write(err) => err,
        }
    }
}

/// Otwarty plik danych razem z drzewem.
#[derive(Debug)]
pub struct Store<F> {
    file: F,
    /// Obowiązujący superblock, trwały na dysku.
    superblock: Superblock,
    tree: Tree,
    needs_reopen: bool,
}

impl<F: DiskFile> Store<F> {
    /// Tworzy pustą bazę albo kończy tworzenie przerwane awarią.
    ///
    /// Baza istnieje dopiero od zapisu drugiego superblocku. Wcześniej
    /// [`Self::open`] zgłasza [`StoreError::Unfinished`]. Drzewo korzysta z cache
    /// o [`DEFAULT_CACHE_FRAMES`] ramkach.
    pub fn create<D: Disk<File = F>>(
        disk: &D,
        settings: Settings,
        log: LogPosition,
    ) -> Result<Self, StoreError> {
        Self::create_with_cache(disk, settings, log, DEFAULT_CACHE_FRAMES)
    }

    /// Tworzy pustą bazę z cache o podanej liczbie ramek.
    pub fn create_with_cache<D: Disk<File = F>>(
        disk: &D,
        settings: Settings,
        log: LogPosition,
        cache_frames: usize,
    ) -> Result<Self, StoreError> {
        let Some(cache_frames) = NonZeroUsize::new(cache_frames) else {
            return Err(StoreError::InvalidCacheSize);
        };
        let mut file = match disk.create(DATA_FILE) {
            Ok(mut file) => {
                lock_file(&mut file)?;
                file
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                let mut file = disk.open(DATA_FILE)?;
                lock_file(&mut file)?;
                if !Head::read(&file)?.is_unfinished() {
                    return Err(StoreError::AlreadyExists);
                }
                // Drugi superblock mógł zostać zapisany w części. Bez wyczyszczenia go
                // awaria w połowie nowego pierwszego zostawiłaby dwa uszkodzone.
                file.write_at(page_offset(1)?, &[0; PAGE_SIZE])?;
                file.sync()?;
                file
            }
            Err(err) => return Err(err.into()),
        };

        let root = new_root();
        file.write_at(page_offset(FIRST_PAGE_ID)?, &root.encode())?;
        let first = first_superblock(settings, log);
        write_superblock(&mut file, &first)?;
        let superblock = second_superblock(first);
        write_superblock(&mut file, &superblock)?;
        Ok(Self {
            file,
            superblock,
            tree: Tree::new(FIRST_PAGE_ID, cache_frames),
            needs_reopen: false,
        })
    }

    /// Otwiera bazę i sprawdza całe drzewo. Zwraca błąd, gdy coś jest uszkodzone.
    ///
    /// Drzewo korzysta z cache o [`DEFAULT_CACHE_FRAMES`] ramkach.
    pub fn open<D: Disk<File = F>>(disk: &D) -> Result<Self, StoreError> {
        Self::open_with_cache(disk, DEFAULT_CACHE_FRAMES)
    }

    /// Otwiera bazę z cache o podanej liczbie ramek.
    pub fn open_with_cache<D: Disk<File = F>>(
        disk: &D,
        cache_frames: usize,
    ) -> Result<Self, StoreError> {
        let Some(cache_frames) = NonZeroUsize::new(cache_frames) else {
            return Err(StoreError::InvalidCacheSize);
        };
        let mut file = disk.open(DATA_FILE)?;
        lock_file(&mut file)?;
        let head = Head::read(&file)?;
        if head.is_unfinished() {
            return Err(StoreError::Unfinished);
        }
        let superblock =
            select_superblock(&head.slot_a, &head.slot_b).map_err(StoreError::Superblock)?;
        let slot = match superblock_slot(superblock.generation) {
            0 => &head.slot_a,
            _ => &head.slot_b,
        };
        if *slot != superblock.encode() {
            return Err(StoreError::MisplacedSuperblock {
                generation: superblock.generation,
            });
        }
        if head.len < page_offset(superblock.page_count)? {
            return Err(StoreError::FileTooShort {
                len: head.len,
                page_count: superblock.page_count,
            });
        }
        let tree = Tree::open(
            &mut file,
            superblock.root_page_id,
            superblock.generation,
            superblock.page_count,
            cache_frames,
        )?;

        // Poprzedni program mógł zginąć przed `sync` albo dostać z niego błąd. Wtedy
        // ten superblock widać w pliku, choć nie ma go na nośniku, a następny
        // checkpoint zniszczyłby jedyny trwały. Zapisujemy go więc jeszcze raz.
        write_superblock(&mut file, &superblock)?;
        Ok(Self {
            file,
            superblock,
            tree,
            needs_reopen: false,
        })
    }

    /// Utrwala wszystkie zmiany: strony, `sync`, superblock, `sync`.
    ///
    /// Awaria w dowolnym momencie zostawia całą starą albo całą nową wersję. Po
    /// błędzie zmiany nadal są w pamięci. Gdy zawiódł zapis stron, checkpoint można
    /// powtórzyć, a gdy zapis superblocku, trzeba otworzyć bazę ponownie.
    pub fn checkpoint(&mut self, log: LogPosition) -> Result<(), StoreError> {
        if self.needs_reopen {
            return Err(StoreError::NeedsReopen);
        }
        let generation = self
            .superblock
            .generation
            .checked_add(1)
            .ok_or(StoreError::GenerationsExhausted)?;
        let old_page_count = self.superblock.page_count;
        // Strony obowiązującej wersji są w drzewie, więc nie trafią do wolnych.
        let free_ids: Vec<u64> = (FIRST_PAGE_ID..old_page_count)
            .filter(|id| !self.tree.has_page(*id))
            .collect();
        let rebuilt = self.tree.rebuild(
            &mut self.file,
            generation,
            free_ids.into_iter().chain(old_page_count..u64::MAX),
        )?;
        if let Err(err) = self.tree.flush_pages(&mut self.file) {
            self.tree.discard_uncommitted();
            return Err(err);
        }
        if let Err(err) = self.file.sync() {
            self.tree.discard_uncommitted();
            return Err(err.into());
        }

        let max_added = rebuilt.added.iter().copied().max();
        let page_count = max_added.map_or(old_page_count, |id| {
            old_page_count.max(id.saturating_add(1))
        });
        let superblock = Superblock::new(
            generation,
            rebuilt.root,
            page_count,
            log.tx_id,
            log.lsn,
            self.superblock.settings,
            log.wal_id,
        );
        self.needs_reopen = true;
        if let Err(err) = write_superblock(&mut self.file, &superblock) {
            self.tree.discard_uncommitted();
            return Err(err);
        }
        self.needs_reopen = false;

        self.superblock = superblock;
        self.tree.install(rebuilt);
        Ok(())
    }

    /// Superblock ostatniego checkpointu.
    pub fn superblock(&self) -> &Superblock {
        &self.superblock
    }

    /// Zwraca wartość klucza albo `None`, gdy klucza nie ma.
    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.tree.get(&mut self.file, key)
    }

    /// Wstawia klucz albo nadpisuje jego wartość. Na dysk trafi w checkpoincie.
    ///
    /// Gdy zwraca błąd, baza pozostaje niezmieniona.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), TreeError> {
        self.tree.insert(key, value)
    }

    /// Usuwa klucz. Na dysku zniknie w checkpoincie.
    ///
    /// Gdy klucza nie ma, nic się nie zmienia. Gdy zwraca błąd, też nie.
    pub fn delete(&mut self, key: &[u8]) -> Result<(), TreeError> {
        self.tree.delete(key)
    }

    /// Zwraca wpisy z zakresu w kolejności kluczy: kopię klucza i wartość.
    ///
    /// Gdy początek zakresu leży za końcem, wynik jest pusty.
    pub fn scan<'a>(
        &'a mut self,
        range: impl RangeBounds<&'a [u8]>,
    ) -> Result<Scan<'a, F>, StoreError> {
        self.tree.scan(&mut self.file, range)
    }

    /// Sprawdza budowę drzewa z ostatniego checkpointu.
    pub fn check(&mut self) -> Result<(), StoreError> {
        self.tree.check(&mut self.file)
    }
}

/// Początek pliku: oba superblocki, krótsze, gdy plik się wcześniej kończy.
struct Head {
    len: u64,
    slot_a: Vec<u8>,
    slot_b: Vec<u8>,
    first_page: Vec<u8>,
}

impl Head {
    fn read(file: &impl DiskFile) -> Result<Self, StoreError> {
        let len = file.len()?;
        let slot = |place: u64| -> Result<Vec<u8>, StoreError> {
            let start = page_offset(place)?;
            let available = len.saturating_sub(start).min(PAGE_LEN);
            let mut bytes = vec![0; usize::try_from(available).map_err(io::Error::other)?];
            file.read_exact_at(start, &mut bytes)?;
            Ok(bytes)
        };
        Ok(Self {
            len,
            slot_a: slot(0)?,
            slot_b: slot(1)?,
            first_page: slot(FIRST_PAGE_ID)?,
        })
    }

    /// Czy plik wygląda na ślad po przerwanym [`Store::create`].
    ///
    /// Drugi superblock powstaje tam na końcu, gdy pierwszy jest już trwały.
    /// Pierwszy checkpoint wydłuża plik albo podnosi generację pierwszego
    /// superblocku, więc bazy w użyciu tu nie ma.
    fn is_unfinished(&self) -> bool {
        let superblocks_are_cut = match Superblock::decode(&self.slot_a) {
            Ok(first) => {
                let second = second_superblock(first).encode();
                self.slot_b != second && is_cut_write(&self.slot_b, &second, &[])
            }
            Err(FormatError::UnsupportedVersion { .. }) => false,
            Err(_) => self.slot_b.iter().all(|byte| *byte == 0),
        };
        self.len <= NEW_PAGE_COUNT.saturating_mul(PAGE_LEN)
            && superblocks_are_cut
            && is_cut_write(
                &self.slot_a,
                &first_superblock(Settings::default(), NO_LOG).encode(),
                &[CALLER_FIELDS, CHECKSUM],
            )
            && is_cut_write(&self.first_page, &new_root().encode(), &[])
    }
}

/// Pola superblocku, które podaje wywołujący [`Store::create`]: `checkpoint_tx_id`,
/// `checkpoint_lsn`, ustawienia i `wal_id`.
const CALLER_FIELDS: Range<usize> = 32..SUPERBLOCK_HEADER_SIZE;
const CHECKSUM: Range<usize> = PAGE_SIZE - CHECKSUM_SIZE..PAGE_SIZE;

const NO_LOG: LogPosition = LogPosition {
    tx_id: 0,
    lsn: 0,
    wal_id: [0; WAL_ID_LEN],
};

/// Czy bajty to `expected` zapisane w całości, w części albo wcale. Zakresy
/// `unknown` mogą zawierać cokolwiek.
///
/// Cudzego pliku nie wolno uznać za niedokończoną bazę, bo zostałby nadpisany.
fn is_cut_write(bytes: &[u8], expected: &[u8; PAGE_SIZE], unknown: &[Range<usize>]) -> bool {
    bytes
        .iter()
        .zip(expected)
        .enumerate()
        .all(|(position, (byte, expected))| {
            *byte == 0 || byte == expected || unknown.iter().any(|range| range.contains(&position))
        })
}

/// Strona główna nowej bazy: pusty liść.
fn new_root() -> Page {
    Page::new(PageType::Leaf, FIRST_PAGE_ID, 0, 1)
}

/// Superblock, od którego zaczyna się tworzenie bazy.
fn first_superblock(settings: Settings, log: LogPosition) -> Superblock {
    Superblock::new(
        1,
        FIRST_PAGE_ID,
        NEW_PAGE_COUNT,
        log.tx_id,
        log.lsn,
        settings,
        log.wal_id,
    )
}

/// Superblock, którego zapis kończy tworzenie bazy.
fn second_superblock(first: Superblock) -> Superblock {
    Superblock {
        generation: 2,
        ..first
    }
}

fn lock_file(file: &mut impl DiskFile) -> Result<(), StoreError> {
    if !file.try_lock()? {
        return Err(StoreError::AlreadyOpen);
    }
    Ok(())
}

fn write_superblock(file: &mut impl DiskFile, superblock: &Superblock) -> Result<(), StoreError> {
    let slot = superblock_slot(superblock.generation);
    file.write_at(page_offset(slot)?, &superblock.encode())?;
    file.sync()?;
    Ok(())
}

fn superblock_slot(generation: u64) -> u64 {
    u64::from(generation.is_multiple_of(2))
}

/// Pozycja miejsca w pliku.
pub(crate) fn page_offset(place: u64) -> Result<u64, StoreError> {
    place
        .checked_mul(PAGE_LEN)
        .ok_or(StoreError::PageOutOfRange {
            page_id: place,
            page_count: u64::MAX / PAGE_LEN,
        })
}

/// Czyta stronę z pliku i sprawdza jej numer.
pub(crate) fn read_page(file: &impl DiskFile, page_id: u64) -> Result<Page, StoreError> {
    let mut bytes = [0; PAGE_SIZE];
    file.read_exact_at(page_offset(page_id)?, &mut bytes)?;
    let page = Page::decode(&bytes).map_err(|cause| StoreError::DamagedPage { page_id, cause })?;
    if page.page_id != page_id {
        return Err(StoreError::WrongPage {
            page_id,
            found: page.page_id,
        });
    }
    Ok(page)
}

/// Zapisuje stronę pod jej numerem.
pub(crate) fn write_page(file: &mut impl DiskFile, page: &Page) -> Result<(), StoreError> {
    let mut bytes = [0; PAGE_SIZE];
    page.encode_into(&mut bytes);
    file.write_at(page_offset(page.page_id)?, &bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimDisk;

    #[test]
    fn cache_errors_have_clear_messages_and_mapping() {
        assert_eq!(
            StoreError::InvalidCacheSize.to_string(),
            "cache stron musi mieć co najmniej jedną ramkę"
        );
        assert_eq!(
            StoreError::CacheAllInUse.to_string(),
            "wszystkie ramki cache są w użyciu"
        );
        assert!(matches!(
            StoreError::from(CacheError::<StoreError>::AllInUse),
            StoreError::CacheAllInUse
        ));
        assert!(matches!(
            StoreError::from(CacheError::Write(StoreError::InvalidCacheSize)),
            StoreError::InvalidCacheSize
        ));
    }

    #[test]
    fn check_reports_a_damaged_page_from_disk() {
        let disk = SimDisk::new(1);
        let mut store = Store::create(&disk, Settings::default(), NO_LOG).unwrap();
        disk.corrupt(
            DATA_FILE,
            page_offset(FIRST_PAGE_ID).unwrap()
                ..page_offset(FIRST_PAGE_ID).unwrap().saturating_add(1),
        )
        .unwrap();
        assert!(matches!(
            store.check(),
            Err(StoreError::DamagedPage {
                page_id: FIRST_PAGE_ID,
                ..
            })
        ));
    }
}
