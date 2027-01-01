use std::error::Error;
use std::path::Path;

use crashdb::db::{Database, Transaction};
use crashdb::disk::{DiskFile, RealFs};
use crashdb::format::Settings;
use crashdb::shared::SharedDatabase;
use heed::types::Bytes;
use heed::{Env, EnvOpenOptions};
use rusqlite::{Connection, OptionalExtension};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub type Pair = (Vec<u8>, Vec<u8>);

const VALUE_LEN: usize = 100;
const LMDB_MAP_BYTES: usize = 1 << 30;
const GOAL: &str = "bench";
const LMDB_META_NEEDS_SYNC: bool = cfg!(target_os = "macos");

#[cfg(target_os = "macos")]
const LMDB_FULL_SETTINGS: &str = "map_size=1 GiB, default flags plus `force_sync` after every commit, because on macOS LMDB writes its meta page with `O_DSYNC` only";
#[cfg(not(target_os = "macos"))]
const LMDB_FULL_SETTINGS: &str =
    "map_size=1 GiB, default flags, which are fully durable on this system, so no extra sync";

#[cfg(target_os = "macos")]
const LMDB_SHIPPED_SETTINGS: &str = "map_size=1 GiB, default flags; on macOS weaker than the others: a power loss may drop the last commit";
#[cfg(not(target_os = "macos"))]
const LMDB_SHIPPED_SETTINGS: &str =
    "map_size=1 GiB, default flags, the same configuration as `LMDB, full sync`";

pub(crate) struct DirGuard<'a> {
    path: &'a Path,
    active: bool,
}

impl<'a> DirGuard<'a> {
    pub(crate) fn new(path: &'a Path) -> Self {
        Self { path, active: true }
    }

    pub(crate) fn remove(mut self) -> Result<()> {
        self.active = false;
        if self.path.exists() {
            std::fs::remove_dir_all(self.path)?;
        }
        Ok(())
    }
}

impl Drop for DirGuard<'_> {
    fn drop(&mut self) {
        if self.active
            && self.path.exists()
            && let Err(err) = std::fs::remove_dir_all(self.path)
        {
            eprintln!(
                "crashdb-bench: failed to remove {}: {err}",
                self.path.display()
            );
        }
    }
}

pub fn key(number: u64) -> Vec<u8> {
    format!("key/{number:012}").into_bytes()
}

pub fn value(seed: u64) -> Vec<u8> {
    seed.to_le_bytes()
        .into_iter()
        .cycle()
        .take(VALUE_LEN)
        .collect()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Scanned {
    pub entries: u64,
    pub bytes: usize,
}

impl Scanned {
    fn add(&mut self, key: &[u8], value: &[u8]) {
        self.entries = self.entries.saturating_add(1);
        self.bytes = self
            .bytes
            .saturating_add(key.len().saturating_add(value.len()));
    }
}

pub trait GroupWriter: Sync {
    fn commit(&self, pair: Pair) -> Result<()>;
}

pub trait Engine {
    fn write(&mut self, batch: &[Pair]) -> Result<()>;
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>>;
    fn scan(&mut self) -> Result<Scanned>;

    fn close(self: Box<Self>) -> Result<()> {
        Ok(())
    }

    fn group_writer(&self) -> Option<&dyn GroupWriter> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Crashdb,
    CrashdbUngrouped,
    CrashdbNoHistory,
    Sqlite,
    Lmdb,
    LmdbAsShipped,
}

impl Kind {
    pub const ALL: [Self; 6] = [
        Self::Crashdb,
        Self::CrashdbUngrouped,
        Self::CrashdbNoHistory,
        Self::Sqlite,
        Self::Lmdb,
        Self::LmdbAsShipped,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Crashdb => "crashdb",
            Self::CrashdbUngrouped => "crashdb, no grouping",
            Self::CrashdbNoHistory => "crashdb, history off",
            Self::Sqlite => "SQLite",
            Self::Lmdb => "LMDB, full sync",
            Self::LmdbAsShipped => "LMDB as shipped",
        }
    }

    pub fn settings(self) -> &'static str {
        match self {
            Self::Crashdb => {
                "default settings: goal required, history of 100000 transactions, 4 MiB page cache, checkpoint after 4 MiB of journal, `fsync` of the journal once per group of commits waiting at the same time"
            }
            Self::CrashdbUngrouped => {
                "as `crashdb`, but threads queue their transactions to one writer, so every commit has its own `fsync`, as before group commit"
            }
            Self::CrashdbNoHistory => "as above with history length 0",
            Self::Sqlite => {
                "journal_mode=WAL, synchronous=FULL, fullfsync=1, checkpoint_fullfsync=1, cache_size=-4096 (4 MiB), default autocheckpoint, `WITHOUT ROWID` table, prepared statements"
            }
            Self::Lmdb => LMDB_FULL_SETTINGS,
            Self::LmdbAsShipped => LMDB_SHIPPED_SETTINGS,
        }
    }

    pub fn create(self, dir: &Path) -> Result<Box<dyn Engine>> {
        Ok(match self {
            Self::Crashdb => grouped(Database::create(&RealFs::new(dir)?, Settings::default())?),
            Self::CrashdbUngrouped => {
                Box::new(Database::create(&RealFs::new(dir)?, Settings::default())?)
            }
            Self::CrashdbNoHistory => grouped(Database::create(
                &RealFs::new(dir)?,
                Settings {
                    history_len: 0,
                    ..Settings::default()
                },
            )?),
            Self::Sqlite => {
                let sqlite = Sqlite::open(dir)?;
                sqlite.0.execute_batch(
                    "CREATE TABLE kv(k BLOB PRIMARY KEY, v BLOB NOT NULL) WITHOUT ROWID",
                )?;
                Box::new(sqlite)
            }
            Self::Lmdb => Box::new(Lmdb::open(dir, LMDB_META_NEEDS_SYNC)?),
            Self::LmdbAsShipped => Box::new(Lmdb::open(dir, false)?),
        })
    }

    pub fn open(self, dir: &Path) -> Result<Box<dyn Engine>> {
        Ok(match self {
            Self::Crashdb | Self::CrashdbNoHistory => grouped(Database::open(&RealFs::new(dir)?)?),
            Self::CrashdbUngrouped => Box::new(Database::open(&RealFs::new(dir)?)?),
            Self::Sqlite => Box::new(Sqlite::open(dir)?),
            Self::Lmdb => Box::new(Lmdb::open(dir, LMDB_META_NEEDS_SYNC)?),
            Self::LmdbAsShipped => Box::new(Lmdb::open(dir, false)?),
        })
    }
}

impl<F: DiskFile> Engine for Database<F> {
    fn write(&mut self, batch: &[Pair]) -> Result<()> {
        let mut transaction = Transaction::new(GOAL);
        for pair in batch {
            one_put(&mut transaction, pair);
        }
        let _tx_id = self.commit(&transaction)?;
        Ok(())
    }

    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Ok(Database::get(self, key)?)
    }

    fn scan(&mut self) -> Result<Scanned> {
        let mut scanned = Scanned::default();
        let mut scan = Database::scan(self, b"key/".as_slice()..b"key0".as_slice())?;
        while let Some(item) = scan.next_entry() {
            let entry = item?;
            scanned.add(entry.key, entry.value);
        }
        Ok(scanned)
    }

    fn close(self: Box<Self>) -> Result<()> {
        Ok(Database::close(*self)?)
    }
}

fn grouped<F: DiskFile + Send + 'static>(database: Database<F>) -> Box<dyn Engine> {
    Box::new(SharedDatabase::new(database))
}

fn one_put(transaction: &mut Transaction, (key, value): &Pair) {
    transaction.put(key.as_slice(), value.as_slice());
}

impl<F: DiskFile + Send> GroupWriter for SharedDatabase<F> {
    fn commit(&self, pair: Pair) -> Result<()> {
        let mut transaction = Transaction::new(GOAL);
        one_put(&mut transaction, &pair);
        let _tx_id = SharedDatabase::commit(self, transaction)?;
        Ok(())
    }
}

impl<F: DiskFile + Send> Engine for SharedDatabase<F> {
    fn write(&mut self, batch: &[Pair]) -> Result<()> {
        Engine::write(self.database_mut()?, batch)
    }

    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Engine::get(self.database_mut()?, key)
    }

    fn scan(&mut self) -> Result<Scanned> {
        Engine::scan(self.database_mut()?)
    }

    fn close(self: Box<Self>) -> Result<()> {
        Ok(self.into_inner()?.close()?)
    }

    fn group_writer(&self) -> Option<&dyn GroupWriter> {
        Some(self)
    }
}

struct Sqlite(Connection);

impl Sqlite {
    fn open(dir: &Path) -> Result<Self> {
        let connection = Connection::open(dir.join("sqlite.db"))?;
        let mode: String = connection.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        connection.execute_batch(
            "PRAGMA synchronous=FULL;
             PRAGMA fullfsync=1;
             PRAGMA checkpoint_fullfsync=1;
             PRAGMA cache_size=-4096;",
        )?;
        for (pragma, wanted) in [("synchronous", 2), ("fullfsync", 1)] {
            let actual: i64 =
                connection.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))?;
            if actual != wanted {
                return Err(format!("SQLite {pragma} is {actual}, wanted {wanted}").into());
            }
        }
        if mode != "wal" {
            return Err(format!("SQLite journal_mode is {mode}, wanted wal").into());
        }
        Ok(Self(connection))
    }
}

impl Engine for Sqlite {
    fn write(&mut self, batch: &[Pair]) -> Result<()> {
        let transaction = self.0.transaction()?;
        {
            let mut insert =
                transaction.prepare_cached("INSERT OR REPLACE INTO kv(k, v) VALUES (?1, ?2)")?;
            for (key, value) in batch {
                let _rows = insert.execute((key, value))?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut select = self.0.prepare_cached("SELECT v FROM kv WHERE k = ?1")?;
        Ok(select.query_row([key], |row| row.get(0)).optional()?)
    }

    fn scan(&mut self) -> Result<Scanned> {
        let mut select = self.0.prepare_cached("SELECT k, v FROM kv ORDER BY k")?;
        let mut rows = select.query([])?;
        let mut scanned = Scanned::default();
        while let Some(row) = rows.next()? {
            scanned.add(row.get_ref(0)?.as_blob()?, row.get_ref(1)?.as_blob()?);
        }
        Ok(scanned)
    }
}

struct Lmdb {
    env: Env,
    table: heed::Database<Bytes, Bytes>,
    force_sync: bool,
}

impl Lmdb {
    fn open(dir: &Path, force_sync: bool) -> Result<Self> {
        let mut options = EnvOpenOptions::new();
        let _options = options.map_size(LMDB_MAP_BYTES);
        #[expect(
            unsafe_code,
            reason = "LMDB maps the file into memory; the benchmark directory is private to this process"
        )]
        // SAFETY: nothing else opens or changes the files while this process measures them
        let env = unsafe { options.open(dir) }?;
        let mut transaction = env.write_txn()?;
        let table = env.create_database(&mut transaction, None)?;
        transaction.commit()?;
        Ok(Self {
            env,
            table,
            force_sync,
        })
    }
}

impl Engine for Lmdb {
    fn write(&mut self, batch: &[Pair]) -> Result<()> {
        let mut transaction = self.env.write_txn()?;
        for (key, value) in batch {
            self.table.put(&mut transaction, key, value)?;
        }
        transaction.commit()?;
        if self.force_sync {
            self.env.force_sync()?;
        }
        Ok(())
    }

    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let transaction = self.env.read_txn()?;
        Ok(self.table.get(&transaction, key)?.map(<[u8]>::to_vec))
    }

    fn scan(&mut self) -> Result<Scanned> {
        let transaction = self.env.read_txn()?;
        let mut scanned = Scanned::default();
        for item in self.table.iter(&transaction)? {
            let (key, value) = item?;
            scanned.add(key, value);
        }
        Ok(scanned)
    }
}
