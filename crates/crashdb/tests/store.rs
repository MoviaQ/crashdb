use std::collections::BTreeMap;
use std::error::Error;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use crashdb::disk::{Disk, DiskFile, RealFs};
use crashdb::format::{FormatError, Page, PageType, Settings, Superblock};
use crashdb::sim::{Fault, SimDisk, SimFile};
use crashdb::store::{DATA_FILE, LogPosition, Store, StoreError};

type Model = BTreeMap<Vec<u8>, Vec<u8>>;
type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PAGE: u64 = 4096;
const MAX_SCAN_ENTRIES: usize = 200_000;

fn log(tx_id: u64) -> LogPosition {
    LogPosition {
        tx_id,
        lsn: tx_id.wrapping_mul(10),
        wal_id: [tx_id.to_le_bytes()[0]; 16],
    }
}

fn create(disk: &SimDisk) -> Result<Store<SimFile>, StoreError> {
    Store::create(disk, Settings::default(), log(0))
}

fn contents_limited<F: DiskFile>(store: &mut Store<F>, limit: usize) -> TestResult<Model> {
    store.check()?;
    let mut all = Model::new();
    for entry in store.scan(..)? {
        let (key, value) = entry?;
        if let Some((last, _)) = all.last_key_value()
            && last >= &key
        {
            return Err(format!("scan order violation: {last:?} followed by {key:?}").into());
        }
        if all.len() >= limit {
            return Err(format!("scan exceeded limit of {limit} entries").into());
        }
        all.extend([(key, value)]);
    }
    Ok(all)
}

fn contents<F: DiskFile>(store: &mut Store<F>) -> TestResult<Model> {
    contents_limited(store, MAX_SCAN_ENTRIES)
}

#[test]
fn contents_limited_rejects_exceeding_cap() {
    let disk = SimDisk::new(1);
    let mut store = create(&disk).unwrap();
    for key in [b"a", b"b", b"c"] {
        store.insert(key, b"v").unwrap();
    }
    let err = contents_limited(&mut store, 2).unwrap_err();
    assert!(err.to_string().contains("exceeded limit of 2"));
    assert_eq!(contents_limited(&mut store, 3).unwrap().len(), 3);
}

fn change<F: DiskFile>(
    store: &mut Store<F>,
    model: &mut Model,
    round: u64,
    count: u64,
) -> TestResult {
    for i in 0..count {
        let number = i.wrapping_mul(37).wrapping_add(round.wrapping_mul(11)) % 200;
        let key = format!("key/{number:03}").into_bytes();
        let value = format!("{round}/{i}/").repeat(12).into_bytes();
        store.insert(&key, &value)?;
        model.extend([(key, value)]);
    }
    Ok(())
}

fn append_and_trim<F: DiskFile>(
    store: &mut Store<F>,
    model: &mut Model,
    next: &mut u64,
    added: u64,
    kept: usize,
) -> TestResult {
    for _ in 0..added {
        let key = format!("history/{next:012}").into_bytes();
        let value = vec![7; 200];
        store.insert(&key, &value)?;
        model.extend([(key, value)]);
        *next = next.saturating_add(1);
    }
    while model.len() > kept {
        if let Some((key, _)) = model.pop_first() {
            store.delete(&key)?;
        }
    }
    Ok(())
}

struct Steps {
    next: u64,
    last: u64,
}

impl Steps {
    fn new() -> Self {
        Self { next: 0, last: 0 }
    }

    fn measured(&mut self, operations: u64) {
        assert!(operations > 0);
        self.last = operations;
    }
}

impl Iterator for Steps {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        let step = self.next;
        self.next = step.saturating_add(1);
        (step <= self.last).then_some(step)
    }
}

fn run_step<T>(
    disk: &SimDisk,
    steps: &mut Steps,
    step: u64,
    fault: Fault,
    action: impl FnOnce() -> T,
) -> io::Result<T> {
    let first = disk.operations()?;
    if step > 0 {
        disk.inject(first.saturating_add(step), fault)?;
    }
    let result = action();
    if step == 0 {
        steps.measured(disk.operations()?.saturating_sub(first));
    }
    Ok(result)
}

fn restarted(disk: &SimDisk) -> io::Result<SimDisk> {
    if !disk.is_crashed()? {
        disk.crash()?;
    }
    disk.restart()
}

fn prepared(seed: u64) -> TestResult<(SimDisk, Store<SimFile>, Model)> {
    prepared_with_cache(seed, crashdb::store::DEFAULT_CACHE_FRAMES)
}

fn prepared_with_cache(
    seed: u64,
    cache_frames: usize,
) -> TestResult<(SimDisk, Store<SimFile>, Model)> {
    let disk = SimDisk::new(seed);
    let mut store = Store::create_with_cache(&disk, Settings::default(), log(0), cache_frames)?;
    let mut model = Model::new();
    change(&mut store, &mut model, 1, 150)?;
    store.checkpoint(log(1))?;
    change(&mut store, &mut model, 2, 20)?;
    store.checkpoint(log(2))?;
    Ok((disk, store, model))
}

#[test]
fn changes_survive_reopening_only_after_a_checkpoint() {
    let (disk, mut store, model) = prepared(1).unwrap();
    let before = *store.superblock();
    assert_eq!((before.checkpoint_tx_id, before.checkpoint_lsn), (2, 20));
    assert_eq!(before.wal_id, [2; 16]);
    store.insert(b"without checkpoint", b"x").unwrap();
    drop(store);

    let mut store = Store::open(&disk).unwrap();
    assert_eq!(*store.superblock(), before);
    assert_eq!(contents(&mut store).unwrap(), model);
    assert_eq!(store.get(b"without checkpoint").unwrap(), None);
}

#[test]
fn settings_are_kept() {
    let disk = SimDisk::new(1);
    let settings = Settings {
        require_goal: false,
        history_len: 7,
    };
    let mut store = Store::create(&disk, settings, log(0)).unwrap();
    store.checkpoint(log(1)).unwrap();
    drop(store);
    assert_eq!(Store::open(&disk).unwrap().superblock().settings, settings);
}

#[test]
fn checkpoint_without_changes_writes_only_the_superblock() {
    let (disk, mut store, model) = prepared(1).unwrap();
    let before = *store.superblock();
    let operations = disk.operations().unwrap();
    store.checkpoint(log(3)).unwrap();
    assert_eq!(disk.operations().unwrap() - operations, 3);
    let after = *store.superblock();
    assert_eq!(after.root_page_id, before.root_page_id);
    assert_eq!(after.generation, before.generation + 1);
    drop(store);
    assert_eq!(contents(&mut Store::open(&disk).unwrap()).unwrap(), model);
}

fn fault_during_checkpoint(fault: Fault) -> TestResult<(u32, u32)> {
    let (mut kept_old, mut kept_new) = (0_u32, 0_u32);
    for seed in 0..40 {
        let mut steps = Steps::new();
        while let Some(step) = steps.next() {
            let (disk, mut store, old) = prepared(seed)?;
            let mut new = old.clone();
            change(&mut store, &mut new, 3, 40)?;
            let result = run_step(&disk, &mut steps, step, fault, || store.checkpoint(log(3)))?;
            let finished = result.is_ok();
            assert_eq!(finished, step == 0, "seed {seed}, operation {step}");
            if finished || !matches!(fault, Fault::Crash) {
                assert_eq!(contents(&mut store)?, new);
            }

            let disk = restarted(&disk)?;
            drop(store);
            let mut store = Store::open(&disk)?;
            let found = contents(&mut store)?;
            if found == new {
                assert_eq!(store.superblock().checkpoint_tx_id, 3);
                kept_new = kept_new.saturating_add(1);
            } else {
                assert_eq!(found, old, "seed {seed}, operation {step}");
                assert!(!finished, "completed checkpoint was lost");
                assert_eq!(store.superblock().checkpoint_tx_id, 2);
                kept_old = kept_old.saturating_add(1);
            }

            let mut model = found;
            change(&mut store, &mut model, 4, 60)?;
            store.checkpoint(log(4))?;
            assert_eq!(contents(&mut Store::open(&restarted(&disk)?)?)?, model);
        }
    }
    Ok((kept_old, kept_new))
}

#[test]
fn crash_during_a_checkpoint_leaves_the_whole_old_or_new_version() {
    let (old, new) = fault_during_checkpoint(Fault::Crash).unwrap();
    assert!(old > 40 && new > 40, "old: {old}, new: {new}");
}

#[test]
fn disk_error_during_a_checkpoint_leaves_the_whole_old_or_new_version() {
    let (old, new) = fault_during_checkpoint(Fault::Error(ErrorKind::StorageFull)).unwrap();
    assert!(old > 40 && new > 40, "old: {old}, new: {new}");
}

fn tiny_cache_fault_during_checkpoint(fault: Fault, cache_frames: usize) -> TestResult<u32> {
    let mut tried = 0_u32;
    for seed in 0..10 {
        let mut steps = Steps::new();
        while let Some(step) = steps.next() {
            let (disk, mut store, old) = prepared_with_cache(seed, cache_frames)?;
            let mut new = old.clone();
            change(&mut store, &mut new, 3, 40)?;
            let result = run_step(&disk, &mut steps, step, fault, || store.checkpoint(log(3)))?;
            let finished = result.is_ok();
            assert_eq!(
                finished,
                step == 0,
                "frames {cache_frames}, seed {seed}, operation {step}"
            );
            if finished || !matches!(fault, Fault::Crash) {
                assert_eq!(contents(&mut store)?, new);
            }
            let disk = restarted(&disk)?;
            let mut reopened = Store::open_with_cache(&disk, cache_frames)?;
            let found = contents(&mut reopened)?;
            if found == new {
                assert_eq!(reopened.superblock().checkpoint_tx_id, 3);
            } else {
                assert_eq!(
                    found, old,
                    "frames {cache_frames}, seed {seed}, operation {step}"
                );
                assert!(!finished, "completed checkpoint was lost");
                assert_eq!(reopened.superblock().checkpoint_tx_id, 2);
            }
            tried = tried.saturating_add(1);
        }
    }
    Ok(tried)
}

#[test]
fn tiny_cache_crash_during_a_checkpoint_leaves_the_whole_old_or_new_version() {
    assert!(tiny_cache_fault_during_checkpoint(Fault::Crash, 1).unwrap() > 100);
    assert!(tiny_cache_fault_during_checkpoint(Fault::Crash, 2).unwrap() > 100);
    assert!(
        tiny_cache_fault_during_checkpoint(Fault::Error(ErrorKind::StorageFull), 1).unwrap() > 100
    );
}

fn retry_after_an_error(seed: u64) -> TestResult<(u32, u32)> {
    let (mut retried, mut refused) = (0_u32, 0_u32);
    let mut steps = Steps::new();
    while let Some(step) = steps.next() {
        let (disk, mut store, mut model) = prepared(seed)?;
        change(&mut store, &mut model, 3, 40)?;
        let fault = Fault::Error(ErrorKind::Other);
        let result = run_step(&disk, &mut steps, step, fault, || store.checkpoint(log(3)))?;
        assert_eq!(result.is_ok(), step == 0);
        change(&mut store, &mut model, 4, 5)?;
        match store.checkpoint(log(4)) {
            Ok(()) => {
                retried = retried.saturating_add(1);
                assert_eq!(contents(&mut Store::open(&restarted(&disk)?)?)?, model);
            }
            Err(StoreError::NeedsReopen) => refused = refused.saturating_add(1),
            Err(err) => return Err(err.into()),
        }
    }
    Ok((retried, refused))
}

#[test]
fn failed_checkpoint_can_be_repeated_unless_the_superblock_is_in_doubt() {
    for seed in 0..40 {
        let (retried, refused) = retry_after_an_error(seed).unwrap();
        assert!(retried > 2);
        assert_eq!(refused, 2);
    }
}

fn checkpoint_operations(seed: u64) -> TestResult<u64> {
    let (disk, mut store, mut model) = prepared(seed)?;
    change(&mut store, &mut model, 3, 1)?;
    let before = disk.operations()?;
    store.checkpoint(log(3))?;
    Ok(disk.operations()?.saturating_sub(before))
}

fn reopen_after_doubt(seed: u64, fault_step: u64) -> TestResult {
    let mut steps = Steps::new();
    while let Some(step) = steps.next() {
        let (disk, mut store, mut model) = prepared(seed)?;
        change(&mut store, &mut model, 3, 1)?;
        let first = disk.operations()?;
        disk.inject(
            first.saturating_add(fault_step),
            Fault::Error(ErrorKind::Other),
        )?;
        assert_eq!(
            store.checkpoint(log(3)).map_err(|err| err.to_string()),
            Err(format!(
                "disk error: simulated error at operation {}",
                disk.operations()?
            ))
        );

        drop(store);
        let mut store = Store::open(&disk)?;
        let old = contents(&mut store)?;
        let mut new = old.clone();
        change(&mut store, &mut new, 4, 40)?;
        let finished = run_step(&disk, &mut steps, step, Fault::Crash, || {
            store.checkpoint(log(4))
        })?
        .is_ok();
        let found = contents(&mut Store::open(&restarted(&disk)?)?)?;
        assert!(
            found == new || (found == old && !finished),
            "seed {seed}, fault step {fault_step}, operation {step}"
        );
    }
    Ok(())
}

#[test]
fn reopening_makes_a_doubtful_superblock_durable() {
    for seed in 0..60 {
        let operations = checkpoint_operations(seed).unwrap();
        for fault_step in 1..=operations {
            reopen_after_doubt(seed, fault_step).unwrap();
        }
    }
}

#[test]
fn crash_during_opening_changes_nothing() {
    for seed in 0..20 {
        let mut steps = Steps::new();
        while let Some(step) = steps.next() {
            let (disk, store, model) = prepared(seed).unwrap();
            drop(store);
            let opened = run_step(&disk, &mut steps, step, Fault::Crash, || Store::open(&disk));
            assert_eq!(opened.unwrap().is_ok(), step == 0);
            let mut store = Store::open(&restarted(&disk).unwrap()).unwrap();
            assert_eq!(contents(&mut store).unwrap(), model);
        }
    }
}

fn fault_during_creation(fault: Fault, crash: bool) -> TestResult<(u32, u32)> {
    let (mut absent, mut empty) = (0_u32, 0_u32);
    for seed in 0..100 {
        let mut steps = Steps::new();
        while let Some(step) = steps.next() {
            let mut disk = SimDisk::new(seed);
            let created = run_step(&disk, &mut steps, step, fault, || create(&disk))?;
            assert_eq!(created.is_ok(), step == 0);
            drop(created);
            if crash {
                disk = restarted(&disk)?;
            }
            let opened = match Store::open(&disk) {
                Ok(store) => {
                    empty = empty.saturating_add(1);
                    Ok(store)
                }
                Err(err)
                    if matches!(&err, StoreError::Unfinished)
                        || matches!(&err, StoreError::Io(err) if err.kind() == ErrorKind::NotFound) =>
                {
                    assert!(step > 0, "created database was lost");
                    absent = absent.saturating_add(1);
                    create(&disk)
                }
                Err(err) => return Err(format!("seed {seed}, operation {step}: {err}").into()),
            };
            assert_eq!(contents(&mut opened?)?, Model::new());
            let disk = restarted(&disk)?;
            assert_eq!(Store::open(&disk)?.superblock().generation, 2);
            assert!(matches!(create(&disk), Err(StoreError::AlreadyExists)));
        }
    }
    Ok((absent, empty))
}

#[test]
fn interrupted_creation_leaves_an_empty_database_or_none() {
    let error = Fault::Error(ErrorKind::Other);
    for (fault, crash) in [(Fault::Crash, true), (error, true), (error, false)] {
        let (absent, empty) = fault_during_creation(fault, crash).unwrap();
        assert!(absent > 100 && empty > 100, "{absent} {empty}");
    }
}

fn create_operations(seed: u64) -> TestResult<u64> {
    let disk = SimDisk::new(seed);
    let _store = create(&disk)?;
    Ok(disk.operations()?)
}

fn interrupt_creation_twice(seed: u64, first_step: u64, fault: Fault) -> TestResult<bool> {
    let mut steps = Steps::new();
    while let Some(step) = steps.next() {
        let disk = SimDisk::new(seed);
        disk.inject(first_step, fault)?;
        if create(&disk).is_ok() {
            return Ok(false);
        }
        let disk = restarted(&disk)?;
        let settings = Settings {
            require_goal: false,
            history_len: u64::MAX,
        };
        let retry = |disk: &SimDisk| Store::create(disk, settings, log(u64::MAX));
        let second = run_step(&disk, &mut steps, step, fault, || retry(&disk))?;
        drop(second);
        let disk = restarted(&disk)?;
        match retry(&disk) {
            Ok(store) => assert_eq!(store.superblock().settings, settings),
            Err(StoreError::AlreadyExists) => {}
            Err(err) => return Err(err.into()),
        }
        let mut store = Store::open(&restarted(&disk)?)
            .map_err(|err| format!("seed {seed}, operations {first_step} and {step}: {err}"))?;
        assert_eq!(store.superblock().generation, 2);
        assert_eq!(contents(&mut store)?, Model::new());
    }
    Ok(true)
}

#[test]
fn creation_interrupted_twice_can_still_be_finished() {
    for fault in [Fault::Crash, Fault::Error(ErrorKind::Other)] {
        for seed in 0..20 {
            let operations = create_operations(seed).unwrap();
            for first_step in 1..=operations {
                assert!(interrupt_creation_twice(seed, first_step, fault).unwrap());
            }
            assert!(!interrupt_creation_twice(seed, operations.saturating_add(1), fault).unwrap());
        }
    }
}

#[test]
fn half_written_second_superblock_means_unfinished_creation() {
    let first = Superblock::new(1, 2, 3, 9, 99, Settings::default(), [7; 16]);
    let second = Superblock {
        generation: 2,
        ..first
    };
    let page = Page::new(PageType::Leaf, 2, 0, 1).encode();
    let file_with = |slot_b: &[u8]| {
        let disk = SimDisk::new(1);
        let mut file = disk.create(DATA_FILE).unwrap();
        file.write_at(0, &first.encode()).unwrap();
        file.write_at(PAGE, slot_b).unwrap();
        file.write_at(2 * PAGE, &page).unwrap();
        disk
    };
    let disk = file_with(&second.encode()[..50]);
    assert!(matches!(Store::open(&disk), Err(StoreError::Unfinished)));
    assert_eq!(create(&disk).unwrap().superblock().generation, 2);

    let mut damaged = second.encode();
    damaged[40] ^= 0xFF;
    let disk = file_with(&damaged);
    assert!(matches!(create(&disk), Err(StoreError::AlreadyExists)));
    assert_eq!(Store::open(&disk).unwrap().superblock().generation, 1);
    let mut slot_b = [0; 4096];
    let file = disk.open(DATA_FILE).unwrap();
    file.read_exact_at(PAGE, &mut slot_b).unwrap();
    assert_eq!(slot_b, damaged);
}

#[test]
fn foreign_bytes_in_a_creation_superblock_are_not_an_interrupted_creation() {
    let page = Page::new(PageType::Leaf, 2, 0, 1).encode();
    let first = Superblock::new(1, 2, 3, 0, 0, Settings::default(), [0; 16]).encode();
    for (place, value) in [(48, 0xFF), (49, 1), (55, 0x80)] {
        let mut slot_a = first;
        slot_a[place] = value;
        let disk = SimDisk::new(1);
        let mut file = disk.create(DATA_FILE).unwrap();
        file.write_at(0, &slot_a).unwrap();
        file.write_at(2 * PAGE, &page).unwrap();
        drop(file);
        assert!(
            matches!(create(&disk), Err(StoreError::AlreadyExists)),
            "position {place}"
        );
        let mut readback = vec![0; 3 * 4096];
        let file = disk.open(DATA_FILE).unwrap();
        file.read_exact_at(0, &mut readback).unwrap();
        assert_eq!(&readback[..4096], &slot_a[..], "position {place}");
        assert!(
            matches!(Store::open(&disk), Err(StoreError::Superblock(_))),
            "position {place}"
        );
    }
}

#[test]
fn repeated_changes_do_not_grow_the_file_forever() {
    let (disk, mut store, mut model) = prepared(1).unwrap();
    let file = disk.open(DATA_FILE).unwrap();
    let mut len_after_warmup = 0;
    for round in 0..500 {
        change(&mut store, &mut model, round, 60).unwrap();
        store.checkpoint(log(round)).unwrap();
        if round == 50 {
            len_after_warmup = file.len().unwrap();
        }
    }
    assert_eq!(file.len().unwrap(), len_after_warmup);
    assert_eq!(len_after_warmup, store.superblock().page_count * PAGE);
    drop(store);
    assert_eq!(contents(&mut Store::open(&disk).unwrap()).unwrap(), model);
}

#[test]
fn damaged_page_is_refused_and_a_free_one_does_not_matter() {
    let (mut refused, mut opened) = (0, 0);
    for place in 0.. {
        let (disk, store, model) = prepared(1).unwrap();
        let superblock = *store.superblock();
        if place == superblock.page_count {
            break;
        }
        drop(store);
        let start = place * PAGE;
        disk.corrupt(DATA_FILE, start + 100..start + 101).unwrap();
        match Store::open(&disk) {
            Ok(mut store) if place >= 2 => {
                assert_eq!(contents(&mut store).unwrap(), model);
                opened += 1;
            }
            Ok(store) if place == 0 => assert_eq!(*store.superblock(), superblock),
            Ok(store) => assert_eq!(store.superblock().generation, 3),
            Err(StoreError::DamagedPage { page_id, cause }) => {
                assert_eq!(page_id, place);
                assert!(matches!(cause, FormatError::ChecksumMismatch { .. }));
                refused += 1;
            }
            Err(err) => panic!("place {place}: {err}"),
        }
    }
    assert!(refused > 3 && opened > 0, "{refused} {opened}");
}

#[test]
fn both_superblocks_damaged_are_refused_also_by_create() {
    let (disk, store, _) = prepared(1).unwrap();
    drop(store);
    disk.corrupt(DATA_FILE, 0..2 * PAGE).unwrap();
    assert!(matches!(
        Store::open(&disk),
        Err(StoreError::Superblock(
            FormatError::NoValidSuperblock { .. }
        ))
    ));
    assert!(matches!(create(&disk), Err(StoreError::AlreadyExists)));
}

#[test]
fn old_version_overwritten_by_a_newer_checkpoint_is_refused() {
    let mut refused = 0;
    for seed in 0..50 {
        let mut steps = Steps::new();
        while let Some(step) = steps.next() {
            let (disk, mut store, mut model) = prepared(seed).unwrap();
            change(&mut store, &mut model, 3, 40).unwrap();
            let result = run_step(&disk, &mut steps, step, Fault::Crash, || {
                store.checkpoint(log(3))
            });
            drop(result);
            if step + 2 != steps.last {
                continue;
            }
            let disk = restarted(&disk).unwrap();
            disk.corrupt(DATA_FILE, PAGE..2 * PAGE).unwrap();
            match Store::open(&disk) {
                Ok(store) => assert_eq!(store.superblock().checkpoint_tx_id, 1),
                Err(StoreError::PageNewerThanSuperblock {
                    page, superblock, ..
                }) => {
                    assert_eq!((page, superblock), (5, 3));
                    refused += 1;
                }
                Err(StoreError::DamagedPage { .. }) => {}
                Err(err) => panic!("{err}"),
            }
        }
    }
    assert!(refused > 0);
}

fn open_after(edit: impl FnOnce(&mut SimFile, Superblock) -> TestResult) -> TestResult<String> {
    let (disk, store, _) = prepared(1)?;
    let superblock = *store.superblock();
    drop(store);
    edit(&mut disk.open(DATA_FILE)?, superblock)?;
    match Store::open(&disk) {
        Ok(_) => Err("the database opened".into()),
        Err(err) => Ok(err.to_string()),
    }
}

fn write_newest(file: &mut SimFile, superblock: Superblock) -> TestResult {
    let place = u64::from(superblock.generation.is_multiple_of(2));
    Ok(file.write_at(place.wrapping_mul(PAGE), &superblock.encode())?)
}

#[test]
fn inconsistent_files_are_refused_with_an_explanation() {
    let far_root = open_after(|file, mut superblock| {
        superblock.root_page_id = superblock.page_count;
        write_newest(file, superblock)
    });
    assert!(far_root.unwrap().starts_with("the tree leads to page "));

    let root_in_superblock = open_after(|file, mut superblock| {
        superblock.root_page_id = 1;
        write_newest(file, superblock)
    });
    assert!(
        root_in_superblock
            .unwrap()
            .starts_with("the tree leads to page 1,")
    );

    let too_short = open_after(|file, mut superblock| {
        superblock.page_count += 1;
        write_newest(file, superblock)
    });
    assert!(too_short.unwrap().starts_with("the data file has "));

    let huge = open_after(|file, mut superblock| {
        superblock.page_count = u64::MAX;
        write_newest(file, superblock)
    });
    assert_eq!(
        huge.unwrap(),
        "the tree leads to page 18446744073709551615, but the file has 4503599627370495 slots"
    );

    let misplaced = open_after(|file, mut superblock| {
        superblock.generation += 1;
        Ok(file.write_at(PAGE, &superblock.encode())?)
    });
    assert_eq!(
        misplaced.unwrap(),
        "superblock of generation 5 lies in the wrong place"
    );

    let wrong_page = open_after(|file, superblock| {
        let root = superblock.root_page_id;
        let other = if root == 2 { 3 } else { 2 };
        let mut page = [0; 4096];
        file.read_exact_at(other * PAGE, &mut page)?;
        Ok(file.write_at(root * PAGE, &page)?)
    });
    assert!(wrong_page.unwrap().starts_with("a page "));

    let wrong_layout = open_after(|file, superblock| {
        let root = superblock.root_page_id;
        let page = Page::new(PageType::Leaf, root, 1, 1);
        Ok(file.write_at(root * PAGE, &page.encode())?)
    });
    assert!(wrong_layout.unwrap().starts_with("corrupt page "));

    let unknown_version = open_after(|file, mut superblock| {
        superblock.format_version = 2;
        write_newest(file, superblock)
    });
    assert!(
        unknown_version
            .unwrap()
            .contains("unsupported format version")
    );
}

#[test]
fn generations_can_run_out() {
    let (disk, store, _) = prepared(1).unwrap();
    let mut last = *store.superblock();
    drop(store);
    last.generation = u64::MAX;
    let mut file = disk.open(DATA_FILE).unwrap();
    write_newest(&mut file, last).unwrap();
    let mut store = Store::open(&disk).unwrap();
    assert!(matches!(
        store.checkpoint(log(3)),
        Err(StoreError::GenerationsExhausted)
    ));
}

#[test]
fn foreign_or_used_file_is_never_overwritten_by_create() {
    let valid = |generation, version| {
        let mut superblock = Superblock::new(generation, 2, 3, 0, 0, Settings::default(), [0; 16]);
        superblock.format_version = version;
        superblock.encode().to_vec()
    };
    let foreign_page = [vec![0; 8192], b"foreign file".to_vec()].concat();
    let long = vec![0; 3 * 4096 + 1];
    let second_used = [vec![0; 5000], vec![1]].concat();
    for data in [
        b"foreign file".to_vec(),
        valid(3, 1),
        valid(1, 2),
        foreign_page,
        long,
        second_used,
        [vec![0; 4], b"foreign notes".repeat(100)].concat(),
        b"CRSB - notes, not a database".to_vec(),
        [vec![0; 4000], b"foreign".to_vec()].concat(),
        [vec![0; 8192], b"CRPG foreign page".to_vec()].concat(),
        [vec![0; 12_000], b"foreign".to_vec()].concat(),
    ] {
        let disk = SimDisk::new(1);
        let mut file = disk.create(DATA_FILE).unwrap();
        file.write_at(0, &data).unwrap();
        assert!(matches!(create(&disk), Err(StoreError::AlreadyExists)));
        let mut left = vec![0; data.len()];
        file.read_exact_at(0, &mut left).unwrap();
        assert_eq!(left, data);
    }
    let own_page = Page::new(PageType::Leaf, 2, 0, 1).encode().to_vec();
    let mut other_caller = Superblock::new(1, 2, 3, 9, 99, Settings::default(), [7; 16]);
    other_caller.settings.require_goal = false;
    let mut torn = other_caller.encode().to_vec();
    torn[512..].fill(0);
    for data in [
        Vec::new(),
        vec![0; 3 * 4096],
        valid(1, 1),
        b"CRSB".to_vec(),
        other_caller.encode().to_vec(),
        torn,
        [vec![0; 8192], own_page].concat(),
    ] {
        let disk = SimDisk::new(1);
        let mut file = disk.create(DATA_FILE).unwrap();
        file.write_at(0, &data).unwrap();
        assert!(matches!(Store::open(&disk), Err(StoreError::Unfinished)));
        assert_eq!(contents(&mut create(&disk).unwrap()).unwrap(), Model::new());
    }
}

#[test]
fn errors_keep_their_cause() {
    let missing = Store::open(&SimDisk::new(1)).unwrap_err();
    assert_eq!(missing.to_string(), "disk error: no such file: \"data.db\"");
    assert!(missing.source().is_some());
    assert!(StoreError::Unfinished.source().is_none());

    let cause = FormatError::InvalidMagic { kind: "page" };
    let damaged = StoreError::DamagedPage { page_id: 2, cause };
    assert!(damaged.source().is_some_and(<dyn Error>::is::<FormatError>));

    let disk = SimDisk::new(1);
    let full = Fault::Error(ErrorKind::StorageFull);
    disk.inject(1, full).unwrap();
    let Err(StoreError::Io(err)) = create(&disk) else {
        panic!("unexpected result");
    };
    assert_eq!(err.kind(), ErrorKind::StorageFull);

    let mut store = create(&SimDisk::new(1)).unwrap();
    let too_long = StoreError::from(store.insert(&[0; 200], b"").unwrap_err());
    assert!(too_long.to_string().starts_with("key has 200 B"));
    assert!(too_long.source().is_some());
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("crashdb-{label}-{}", std::process::id()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            eprintln!("could not remove {}: {err}", self.0.display());
        }
    }
}

#[test]
fn one_hundred_thousand_keys_survive_reopening_a_real_file() {
    const COUNT: u32 = 100_000;
    let dir = TempDir::new("store").unwrap();
    let disk = RealFs::new(&dir.0).unwrap();
    let mut store = Store::create(&disk, Settings::default(), log(0)).unwrap();
    let mut model = Model::new();
    for i in 0..COUNT {
        let key = i.wrapping_mul(2_654_435_761).to_be_bytes().to_vec();
        let value = i.to_le_bytes().repeat(5);
        store.insert(&key, &value).unwrap();
        model.extend([(key, value)]);
        if i % 25_000 == 0 {
            store.checkpoint(log(u64::from(i))).unwrap();
        }
    }
    store.checkpoint(log(1)).unwrap();
    drop(store);

    let mut store = Store::open(&disk).unwrap();
    assert_eq!(model.len(), 100_000);
    let same = contents(&mut store).unwrap() == model;
    assert!(same, "content after opening is different");
}

#[test]
fn appending_and_trimming_like_history_does_not_grow_the_file() {
    let disk = SimDisk::new(1);
    let mut store = create(&disk).unwrap();
    let mut model = Model::new();
    let mut next = 0;
    let file = disk.open(DATA_FILE).unwrap();
    let mut len_after_warmup = 0;
    for round in 0..600 {
        append_and_trim(&mut store, &mut model, &mut next, 40, 2_000).unwrap();
        store.checkpoint(log(round)).unwrap();
        if round == 100 {
            len_after_warmup = file.len().unwrap();
        }
    }
    assert_eq!(file.len().unwrap(), len_after_warmup);
    drop(store);
    let mut reopened = Store::open(&disk).unwrap();
    assert_eq!(contents(&mut reopened).unwrap(), model);
}

#[test]
fn crash_during_a_checkpoint_with_deletes_leaves_the_old_or_new_version() {
    for seed in 0..20 {
        let mut steps = Steps::new();
        while let Some(step) = steps.next() {
            let disk = SimDisk::new(seed);
            let mut store = create(&disk).unwrap();
            let mut old = Model::new();
            let mut next = 0;
            append_and_trim(&mut store, &mut old, &mut next, 100, 100).unwrap();
            store.checkpoint(log(1)).unwrap();
            let mut new = old.clone();
            append_and_trim(&mut store, &mut new, &mut next, 30, 40).unwrap();
            let result = run_step(&disk, &mut steps, step, Fault::Crash, || {
                store.checkpoint(log(2))
            })
            .unwrap();
            let finished = result.is_ok();
            assert_eq!(finished, step == 0);
            let mut reopened = Store::open(&restarted(&disk).unwrap()).unwrap();
            let found = contents(&mut reopened).unwrap();
            assert!(
                found == new || (found == old && !finished),
                "seed {seed}, operation {step}"
            );
        }
    }
}
