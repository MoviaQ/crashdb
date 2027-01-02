use std::error::Error;
use std::fmt;
use std::io::{self, ErrorKind};
use std::num::NonZeroUsize;
use std::ops::{Range, RangeBounds};

#[cfg(feature = "test-breakage")]
use crate::breakage::{self, Breakage};
use crate::cache::CacheError;
use crate::disk::{Disk, DiskFile};
use crate::events::{Event, Events};
use crate::format::{
    CHECKSUM_SIZE, FormatError, PAGE_SIZE, Page, PageType, SUPERBLOCK_HEADER_SIZE, Settings,
    Superblock, WAL_ID_LEN, select_superblock,
};
use crate::tree::{Scan, Tree, TreeError, page_keys};

pub const DATA_FILE: &str = "data.db";

pub const DEFAULT_CACHE_FRAMES: usize = 1024;

const PAGE_LEN: u64 = 4096;
const _: () = assert!(PAGE_SIZE == 4096);

pub(crate) const FIRST_PAGE_ID: u64 = 2;

const NEW_PAGE_COUNT: u64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogPosition {
    pub tx_id: u64,
    pub lsn: u64,
    pub wal_id: [u8; WAL_ID_LEN],
}

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Tree(TreeError),
    Superblock(FormatError),
    MisplacedSuperblock {
        generation: u64,
    },
    DamagedPage {
        page_id: u64,
        cause: FormatError,
    },
    WrongPage {
        page_id: u64,
        found: u64,
    },
    PageNewerThanSuperblock {
        page_id: u64,
        page: u64,
        superblock: u64,
    },
    PageOutOfRange {
        page_id: u64,
        page_count: u64,
    },
    PageCountTooSmall {
        page_count: u64,
    },
    FileTooShort {
        len: u64,
        page_count: u64,
    },
    Unfinished,
    AlreadyOpen,
    AlreadyExists,
    GenerationsExhausted,
    NeedsReopen,
    InvalidCacheSize,
    CacheAllInUse,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "disk error: {err}"),
            Self::Tree(err) => err.fmt(f),
            Self::Superblock(err) => write!(f, "cannot read superblock: {err}"),
            Self::MisplacedSuperblock { generation } => {
                write!(
                    f,
                    "superblock of generation {generation} lies in the wrong place"
                )
            }
            Self::DamagedPage { page_id, cause } => {
                write!(f, "damaged page {page_id}: {cause}")
            }
            Self::WrongPage { page_id, found } => {
                write!(f, "a page {found} lies in the place of page {page_id}")
            }
            Self::PageNewerThanSuperblock {
                page_id,
                page,
                superblock,
            } => write!(
                f,
                "page {page_id} has generation {page}, newer than the superblock ({superblock})"
            ),
            Self::PageOutOfRange {
                page_id,
                page_count,
            } => write!(
                f,
                "the tree leads to page {page_id}, but the file has {page_count} slots"
            ),
            Self::PageCountTooSmall { page_count } => write!(
                f,
                "the superblock has {page_count} pages, but a database needs at least {NEW_PAGE_COUNT}"
            ),
            Self::FileTooShort { len, page_count } => write!(
                f,
                "the data file has {len} B, but should have {page_count} pages of {PAGE_SIZE} B"
            ),
            Self::Unfinished => write!(
                f,
                "database creation was interrupted; create it again to finish"
            ),
            Self::AlreadyOpen => write!(f, "the database is already open"),
            Self::AlreadyExists => write!(f, "the data file already exists"),
            Self::GenerationsExhausted => write!(f, "generation numbers are exhausted"),
            Self::NeedsReopen => write!(
                f,
                "the previous superblock write failed; open the database again"
            ),
            Self::InvalidCacheSize => write!(f, "the page cache must have at least one frame"),
            Self::CacheAllInUse => write!(f, "all cache frames are in use"),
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

#[derive(Debug)]
pub struct Store<F> {
    file: F,
    superblock: Superblock,
    tree: Tree,
    superblock_is_durable: bool,
    needs_reopen: bool,
    events: Events,
}

impl<F: DiskFile> Store<F> {
    pub fn create<D: Disk<File = F>>(
        disk: &D,
        settings: Settings,
        log: LogPosition,
    ) -> Result<Self, StoreError> {
        Self::create_with_cache(disk, settings, log, DEFAULT_CACHE_FRAMES)
    }

    pub fn create_with_cache<D: Disk<File = F>>(
        disk: &D,
        settings: Settings,
        log: LogPosition,
        cache_frames: usize,
    ) -> Result<Self, StoreError> {
        Self::create_recorded(disk, settings, log, cache_frames, Events::default())
    }

    pub(crate) fn create_recorded<D: Disk<File = F>>(
        disk: &D,
        settings: Settings,
        log: LogPosition,
        cache_frames: usize,
        events: Events,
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
                events.emit(|| {
                    Event::new("page_clear")
                        .text("file", DATA_FILE)
                        .number("page", 1_u8)
                });
                file.write_at(page_offset(1)?, &[0; PAGE_SIZE])?;
                events.sync(DATA_FILE);
                file.sync()?;
                file
            }
            Err(err) => return Err(err.into()),
        };

        let root = new_root();
        report_page(&events, &root);
        file.write_at(page_offset(FIRST_PAGE_ID)?, &root.encode())?;
        let first = first_superblock(settings, log);
        write_superblock(&mut file, &first, &events)?;
        let superblock = second_superblock(first);
        write_superblock(&mut file, &superblock, &events)?;
        let generation = superblock.generation;
        Ok(Self {
            file,
            superblock,
            tree: Tree::new(FIRST_PAGE_ID, generation, cache_frames, events.clone()),
            superblock_is_durable: true,
            needs_reopen: false,
            events,
        })
    }

    pub fn open<D: Disk<File = F>>(disk: &D) -> Result<Self, StoreError> {
        Self::open_with_cache(disk, DEFAULT_CACHE_FRAMES)
    }

    pub fn open_with_cache<D: Disk<File = F>>(
        disk: &D,
        cache_frames: usize,
    ) -> Result<Self, StoreError> {
        let mut store = Self::open_unwalked(disk, cache_frames, Events::default())?;
        store.secure()?;
        Ok(store)
    }

    pub(crate) fn open_unwalked<D: Disk<File = F>>(
        disk: &D,
        cache_frames: usize,
        events: Events,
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
        if superblock.page_count < NEW_PAGE_COUNT {
            return Err(StoreError::PageCountTooSmall {
                page_count: superblock.page_count,
            });
        }
        if !(FIRST_PAGE_ID..superblock.page_count).contains(&superblock.root_page_id) {
            return Err(StoreError::PageOutOfRange {
                page_id: superblock.root_page_id,
                page_count: superblock.page_count,
            });
        }
        if head.len < page_offset(superblock.page_count)? {
            return Err(StoreError::FileTooShort {
                len: head.len,
                page_count: superblock.page_count,
            });
        }
        let tree = Tree::open(
            superblock.root_page_id,
            superblock.generation,
            superblock.page_count,
            cache_frames,
            events.clone(),
        );
        Ok(Self {
            file,
            superblock,
            tree,
            superblock_is_durable: false,
            needs_reopen: false,
            events,
        })
    }

    fn secure(&mut self) -> Result<(), StoreError> {
        self.tree.walk(&self.file)?;
        self.make_superblock_durable()
    }

    pub(crate) fn make_superblock_durable(&mut self) -> Result<(), StoreError> {
        if !self.superblock_is_durable {
            write_superblock(&mut self.file, &self.superblock, &self.events)?;
            self.superblock_is_durable = true;
        }
        Ok(())
    }

    pub fn checkpoint(&mut self, log: LogPosition) -> Result<(), StoreError> {
        self.checkpoint_with_settings(log, self.superblock.settings)
    }

    pub fn checkpoint_with_settings(
        &mut self,
        log: LogPosition,
        settings: Settings,
    ) -> Result<(), StoreError> {
        self.checkpoint_with_settings_dropping(log, settings, None)
    }

    pub(crate) fn checkpoint_with_settings_dropping(
        &mut self,
        log: LogPosition,
        settings: Settings,
        drop_range: Option<(&[u8], &[u8])>,
    ) -> Result<(), StoreError> {
        if self.needs_reopen {
            return Err(StoreError::NeedsReopen);
        }
        let generation = self
            .superblock
            .generation
            .checked_add(1)
            .ok_or(StoreError::GenerationsExhausted)?;
        self.secure()?;
        let old_page_count = self.superblock.page_count;
        let rebuilt =
            self.tree
                .rebuild_in_range(&mut self.file, generation, old_page_count, drop_range)?;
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
            settings,
            log.wal_id,
        );
        #[cfg(feature = "test-breakage")]
        let superblock_first = breakage::armed(Breakage::SuperblockBeforePages);
        #[cfg(not(feature = "test-breakage"))]
        let superblock_first = false;
        if superblock_first {
            self.needs_reopen = true;
            if let Err(err) = write_superblock(&mut self.file, &superblock, &self.events) {
                self.tree.discard_uncommitted();
                return Err(err);
            }
        }
        if let Err(err) = self.tree.flush_pages(&mut self.file) {
            self.tree.discard_uncommitted();
            return Err(err);
        }
        self.events.sync(DATA_FILE);
        if let Err(err) = self.file.sync() {
            self.tree.discard_uncommitted();
            return Err(err.into());
        }
        if !superblock_first {
            self.needs_reopen = true;
            if let Err(err) = write_superblock(&mut self.file, &superblock, &self.events) {
                self.tree.discard_uncommitted();
                return Err(err);
            }
        }
        self.needs_reopen = false;

        self.superblock = superblock;
        self.tree.install(rebuilt);
        Ok(())
    }

    pub fn superblock(&self) -> &Superblock {
        &self.superblock
    }

    pub fn set_settings(&mut self, settings: Settings) {
        self.superblock.settings = settings;
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.tree.get(&mut self.file, key)
    }

    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), TreeError> {
        self.tree.insert(key, value)
    }

    pub(crate) fn insert_owned(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<(), TreeError> {
        self.tree.insert_owned(key, value)
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<(), TreeError> {
        self.tree.delete(key)
    }

    pub(crate) fn delete_owned(&mut self, key: Vec<u8>) -> Result<(), TreeError> {
        self.tree.delete_owned(key)
    }

    pub fn scan<'a>(
        &'a mut self,
        range: impl RangeBounds<&'a [u8]>,
    ) -> Result<Scan<'a, F>, StoreError> {
        self.tree.scan(&mut self.file, range)
    }

    pub fn check(&mut self) -> Result<(), StoreError> {
        let generation = self.superblock.generation;
        self.tree.check(&mut self.file, generation)
    }
}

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
                &[CHECKPOINT_FIELDS, HISTORY_AND_WAL_FIELDS, CHECKSUM],
            )
            && is_cut_write(&self.first_page, &new_root().encode(), &[])
    }
}

const CHECKPOINT_FIELDS: Range<usize> = 32..48;
const HISTORY_AND_WAL_FIELDS: Range<usize> = 56..SUPERBLOCK_HEADER_SIZE;
const CHECKSUM: Range<usize> = PAGE_SIZE - CHECKSUM_SIZE..PAGE_SIZE;

const NO_LOG: LogPosition = LogPosition {
    tx_id: 0,
    lsn: 0,
    wal_id: [0; WAL_ID_LEN],
};

fn is_cut_write(bytes: &[u8], expected: &[u8; PAGE_SIZE], unknown: &[Range<usize>]) -> bool {
    bytes
        .iter()
        .zip(expected)
        .enumerate()
        .all(|(position, (byte, expected))| {
            *byte == 0 || byte == expected || unknown.iter().any(|range| range.contains(&position))
        })
}

fn new_root() -> Page {
    Page::new(PageType::Leaf, FIRST_PAGE_ID, 0, 1)
}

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

fn write_superblock(
    file: &mut impl DiskFile,
    superblock: &Superblock,
    events: &Events,
) -> Result<(), StoreError> {
    let slot = superblock_slot(superblock.generation);
    events.emit(|| {
        Event::new("superblock_write")
            .text("file", DATA_FILE)
            .number("slot", slot)
            .number("generation", superblock.generation)
            .number("root", superblock.root_page_id)
    });
    file.write_at(page_offset(slot)?, &superblock.encode())?;
    events.sync(DATA_FILE);
    file.sync()?;
    Ok(())
}

fn superblock_slot(generation: u64) -> u64 {
    u64::from(generation.is_multiple_of(2))
}

pub(crate) fn page_offset(place: u64) -> Result<u64, StoreError> {
    place
        .checked_mul(PAGE_LEN)
        .ok_or(StoreError::PageOutOfRange {
            page_id: place,
            page_count: u64::MAX / PAGE_LEN,
        })
}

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

pub(crate) fn write_page(
    file: &mut impl DiskFile,
    page: &Page,
    events: &Events,
) -> Result<(), StoreError> {
    let mut bytes = [0; PAGE_SIZE];
    page.encode_into(&mut bytes);
    report_page(events, page);
    file.write_at(page_offset(page.page_id)?, &bytes)?;
    Ok(())
}

fn report_page(events: &Events, page: &Page) {
    events.emit(|| {
        let event = Event::new("page_write")
            .text("file", DATA_FILE)
            .number("page", page.page_id)
            .text(
                "kind",
                match page.page_type {
                    PageType::Leaf => "leaf",
                    PageType::Internal => "internal",
                },
            );
        match page_keys(page) {
            Ok(keys) => event.byte_list("keys", keys.iter().map(Vec::as_slice)),
            Err(err) => event.text("unreadable", &err.to_string()),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimDisk;

    #[test]
    fn cache_errors_have_clear_messages_and_mapping() {
        assert_eq!(
            StoreError::InvalidCacheSize.to_string(),
            "the page cache must have at least one frame"
        );
        assert_eq!(
            StoreError::CacheAllInUse.to_string(),
            "all cache frames are in use"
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
        assert_eq!(store.get(b"x").unwrap(), None);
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

    #[test]
    fn check_reports_a_cached_page_newer_than_the_superblock() {
        let disk = SimDisk::new(1);
        let mut store = Store::create(&disk, Settings::default(), NO_LOG).unwrap();
        assert_eq!(store.get(b"x").unwrap(), None);
        let generation = store.superblock().generation;
        let mut file = disk.open(DATA_FILE).unwrap();
        let newer = Page::new(PageType::Leaf, FIRST_PAGE_ID, 0, generation + 1);
        file.write_at(page_offset(FIRST_PAGE_ID).unwrap(), &newer.encode())
            .unwrap();
        assert!(matches!(
            store.check(),
            Err(StoreError::PageNewerThanSuperblock {
                page_id: FIRST_PAGE_ID,
                page,
                superblock
            }) if page == generation + 1 && superblock == generation
        ));
    }

    #[test]
    fn read_after_check_rejects_a_page_newer_than_the_superblock() {
        let disk = SimDisk::new(1);
        let mut store = Store::create(&disk, Settings::default(), NO_LOG).unwrap();
        store.insert(b"a", b"ORIGINAL").unwrap();
        store.checkpoint(NO_LOG).unwrap();
        drop(store);

        let template_disk = SimDisk::new(2);
        let mut template = Store::create(&template_disk, Settings::default(), NO_LOG).unwrap();
        template.insert(b"a", b"WRONG").unwrap();
        template.checkpoint(NO_LOG).unwrap();
        let template_root = template.superblock().root_page_id;
        let template_page =
            read_page(&template_disk.open(DATA_FILE).unwrap(), template_root).unwrap();
        drop(template);

        let mut store =
            Store::open_unwalked(&disk, DEFAULT_CACHE_FRAMES, Events::default()).unwrap();
        store.check().unwrap();
        let root = store.superblock().root_page_id;
        let generation = store.superblock().generation;
        let mut wrong = template_page;
        wrong.page_id = root;
        wrong.generation = generation + 1;
        let mut file = disk.open(DATA_FILE).unwrap();
        file.write_at(page_offset(root).unwrap(), &wrong.encode())
            .unwrap();
        assert!(matches!(
            store.get(b"a"),
            Err(StoreError::PageNewerThanSuperblock {
                page_id,
                page,
                superblock
            }) if page_id == root && page == generation + 1 && superblock == generation
        ));
    }
}
