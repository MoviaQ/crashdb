use crashdb::checksum::crc32c;
use crashdb::disk::{Disk, DiskFile};
use crashdb::sim::{Fault, MAX_FILE_LEN, SimDisk, SimFile};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};

const SEEDS: std::ops::Range<u64> = 0..300;

fn contents(disk: &SimDisk, name: &str) -> io::Result<Vec<u8>> {
    let file = disk.open(name)?;
    let len = usize::try_from(file.len()?).map_err(io::Error::other)?;
    let mut data = vec![0; len];
    file.read_exact_at(0, &mut data)?;
    Ok(data)
}

fn restarted(disk: &SimDisk) -> io::Result<SimDisk> {
    if !disk.is_crashed()? {
        disk.crash()?;
    }
    disk.restart()
}

fn outcomes(
    base: &[u8],
    script: impl Fn(&SimDisk, &mut SimFile) -> io::Result<()>,
) -> io::Result<BTreeSet<Vec<u8>>> {
    let mut seen = BTreeSet::new();
    for seed in SEEDS {
        let disk = SimDisk::new(seed);
        let mut file = disk.create("f")?;
        file.write_at(0, base)?;
        file.sync()?;
        script(&disk, &mut file)?;
        let _new = seen.insert(contents(&restarted(&disk)?, "f")?);
    }
    Ok(seen)
}

fn set(items: &[&[u8]]) -> BTreeSet<Vec<u8>> {
    items.iter().map(|item| item.to_vec()).collect()
}

fn next_fault(disk: &SimDisk, fault: Fault) -> io::Result<()> {
    disk.inject(disk.operations()?.saturating_add(1), fault)
}

#[test]
fn behaves_like_a_real_file_without_faults() {
    let disk = SimDisk::new(1);
    let mut file = disk.create("data.db").unwrap();
    assert!(file.is_empty().unwrap());

    file.write_at(0, b"abcdef").unwrap();
    file.write_at(2, b"XY").unwrap();
    assert_eq!(contents(&disk, "data.db").unwrap(), b"abXYef");

    file.set_len(4).unwrap();
    file.set_len(6).unwrap();
    assert_eq!(contents(&disk, "data.db").unwrap(), b"abXY\0\0");

    file.write_at(8, b"Z").unwrap();
    assert_eq!(contents(&disk, "data.db").unwrap(), b"abXY\0\0\0\0Z");

    file.write_at(100, b"").unwrap();
    assert_eq!(file.len().unwrap(), 9);

    let mut buf = [7; 4];
    assert_eq!(file.read_at(7, &mut buf).unwrap(), 2);
    assert_eq!(buf, [0, b'Z', 7, 7]);
    assert_eq!(file.read_at(9, &mut buf).unwrap(), 0);
    assert_eq!(file.read_at(u64::MAX, &mut buf).unwrap(), 0);
}

#[test]
fn rejects_the_same_names_as_a_real_disk() {
    let disk = SimDisk::new(1);
    let _file = disk.create("data.db").unwrap();
    assert_eq!(
        disk.create("data.db").unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(disk.open("absent").unwrap_err().kind(), ErrorKind::NotFound);
    for bad in ["", ".", "..", "sub/data.db", "/tmp/data.db"] {
        assert_eq!(
            disk.create(bad).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(disk.open(bad).unwrap_err().kind(), ErrorKind::InvalidInput);
    }
}

#[test]
fn refuses_files_larger_than_the_limit() {
    let disk = SimDisk::new(1);
    let mut file = disk.create("f").unwrap();
    assert_eq!(MAX_FILE_LEN, 67_108_864);
    let max = u64::try_from(MAX_FILE_LEN).unwrap();

    for offset in [max, u64::MAX] {
        let err = file.write_at(offset, b"x").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::FileTooLarge);
        assert_eq!(
            err.to_string(),
            format!("1 bytes at offset {offset} exceed the simulated file limit")
        );
    }
    for len in [max.saturating_add(1), u64::MAX] {
        let err = file.set_len(len).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::FileTooLarge);
        assert_eq!(
            err.to_string(),
            format!("file length {len} exceeds the simulated file limit")
        );
    }
    assert_eq!(file.len().unwrap(), 0);

    file.write_at(max.saturating_sub(1), b"x").unwrap();
    assert_eq!(file.len().unwrap(), max);
    file.set_len(0).unwrap();
    file.set_len(max).unwrap();
    assert_eq!(file.len().unwrap(), max);
}

#[test]
fn unsynced_write_can_be_lost_cut_or_kept() {
    let seen = outcomes(b"", |_, file| file.write_at(0, b"abcd")).unwrap();
    let expected = set(&[b"", b"a", b"ab", b"abc", b"abcd", b"\0\0\0\0"]);
    assert_eq!(seen, expected);
}

#[test]
fn unsynced_write_can_lose_any_sector() {
    let old = [b'.'; 1536];
    let seen = outcomes(&old, |_, file| file.write_at(100, &[b'N'; 1300])).unwrap();

    let sectors = [100..512, 512..1024, 1024..1400];
    for kept in 0..8_u8 {
        let mut image = old;
        for (bit, range) in sectors.iter().enumerate() {
            if kept & (1 << bit) != 0 {
                image[range.clone()].fill(b'N');
            }
        }
        assert!(seen.contains(&image[..]), "missing outcome {kept:03b}");
    }
}

#[test]
fn later_write_can_survive_without_the_earlier_one() {
    let seen = outcomes(b"..", |_, file| {
        file.write_at(0, b"A")?;
        file.write_at(1, b"B")
    })
    .unwrap();
    assert_eq!(seen, set(&[b"..", b"A.", b".B", b"AB"]));
}

#[test]
fn survivors_of_overlapping_writes_keep_their_order() {
    let seen = outcomes(b".", |_, file| {
        file.write_at(0, b"1")?;
        file.write_at(0, b"2")
    })
    .unwrap();
    assert_eq!(seen, set(&[b".", b"1", b"2"]));
}

#[test]
fn all_of_many_unsynced_writes_can_vanish_or_survive() {
    let seen = outcomes(&[b'.'; 64], |_, file| {
        (0..64).try_for_each(|offset| file.write_at(offset, b"N"))
    })
    .unwrap();
    assert!(seen.contains(&[b'.'; 64][..]));
    assert!(seen.contains(&[b'N'; 64][..]));
    assert!(seen.iter().any(|image| {
        let done = image.iter().take_while(|byte| **byte == b'N').count();
        (1..64).contains(&done) && !image[done..].contains(&b'N')
    }));
}

#[test]
fn unsynced_set_len_can_be_lost_partial_or_done() {
    let shrunk = outcomes(b"abcd", |_, file| file.set_len(1)).unwrap();
    assert_eq!(shrunk, set(&[b"abcd", b"abc", b"ab", b"a"]));

    let extended = outcomes(b"ab", |_, file| file.set_len(4)).unwrap();
    assert_eq!(extended, set(&[b"ab", b"ab\0", b"ab\0\0"]));
}

#[test]
fn write_after_truncation_can_survive_without_the_truncation() {
    let seen = outcomes(b"old-old", |_, file| {
        file.set_len(0)?;
        file.write_at(0, b"new")
    })
    .unwrap();
    assert!(seen.contains(&b"new-old"[..]), "truncation was lost");
    assert!(seen.contains(&b""[..]), "write was lost");
    assert!(seen.contains(&b"new"[..]), "everything survived");
}

#[test]
fn synced_data_survives_every_crash() {
    let seen = outcomes(b"old-old", |_, file| {
        file.set_len(0)?;
        file.write_at(2, b"new")?;
        file.sync()
    })
    .unwrap();
    assert_eq!(seen, set(&[b"\0\0new"]));
}

#[test]
fn sync_covers_only_its_own_file() {
    let mut lost = false;
    for seed in SEEDS {
        let disk = SimDisk::new(seed);
        let mut synced = disk.create("synced").unwrap();
        let mut other = disk.create("other").unwrap();
        synced.write_at(0, b"S").unwrap();
        other.write_at(0, b"O").unwrap();
        synced.sync().unwrap();

        let disk = restarted(&disk).unwrap();
        assert_eq!(contents(&disk, "synced").unwrap(), b"S");
        lost |= contents(&disk, "other").unwrap() != b"O";
    }
    assert!(lost);
}

#[test]
fn crash_during_sync_keeps_any_part_of_the_changes() {
    let seen = outcomes(b"..", |disk, file| {
        file.write_at(0, b"A")?;
        file.write_at(1, b"B")?;
        next_fault(disk, Fault::Crash)?;
        assert_eq!(file.sync().unwrap_err().kind(), ErrorKind::Other);
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, set(&[b"..", b"A.", b".B", b"AB"]));
}

#[test]
fn crash_during_write_or_set_len_leaves_it_partly_done() {
    let write = outcomes(b"..", |disk, file| {
        next_fault(disk, Fault::Crash)?;
        assert_eq!(
            file.write_at(0, b"NN").unwrap_err().kind(),
            ErrorKind::Other
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(write, set(&[b"..", b"N.", b"NN"]));

    let set_len = outcomes(b"abc", |disk, file| {
        next_fault(disk, Fault::Crash)?;
        assert_eq!(file.set_len(1).unwrap_err().kind(), ErrorKind::Other);
        Ok(())
    })
    .unwrap();
    assert_eq!(set_len, set(&[b"abc", b"ab", b"a"]));
}

#[test]
fn file_can_be_missing_only_when_crash_hits_its_creation() {
    let mut seen = BTreeSet::new();
    for seed in SEEDS {
        let disk = SimDisk::new(seed);
        next_fault(&disk, Fault::Crash).unwrap();
        assert_eq!(disk.create("f").unwrap_err().kind(), ErrorKind::Other);
        let disk = restarted(&disk).unwrap();
        let _new = seen.insert(match contents(&disk, "f") {
            Ok(data) => Some(data),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => panic!("{err}"),
        });

        let disk = SimDisk::new(seed);
        let _file = disk.create("f").unwrap();
        assert_eq!(contents(&restarted(&disk).unwrap(), "f").unwrap(), b"");
    }
    assert_eq!(seen, BTreeSet::from([None, Some(Vec::new())]));
}

#[test]
fn crash_hits_exactly_the_chosen_operation() {
    let run = |disk: &SimDisk| -> io::Result<()> {
        let mut file = disk.create("f")?;
        file.write_at(0, b"ab")?;
        file.sync()?;
        file.set_len(1)?;
        let _len = file.len()?;
        let _read = file.read_at(0, &mut [0])?;
        let _again = disk.open("f")?;
        Ok(())
    };
    let clean = SimDisk::new(3);
    run(&clean).unwrap();
    assert_eq!(clean.operations().unwrap(), 7);

    for operation in 1..=7 {
        let disk = SimDisk::new(3);
        disk.inject(operation, Fault::Crash).unwrap();
        let err = run(&disk).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Other);
        assert!(disk.is_crashed().unwrap());
        assert_eq!(disk.operations().unwrap(), operation);
    }
}

#[test]
fn nothing_works_through_old_handles_after_a_crash() {
    let old = SimDisk::new(1);
    let mut file = old.create("f").unwrap();
    assert!(!old.is_crashed().unwrap());
    assert_eq!(old.restart().unwrap_err().kind(), ErrorKind::InvalidInput);
    old.crash().unwrap();
    assert_eq!(old.crash().unwrap_err().kind(), ErrorKind::Other);
    assert!(old.open("f").is_err(), "disk without power");

    let new = old.restart().unwrap();
    assert!(!new.is_crashed().unwrap());
    assert!(old.is_crashed().unwrap());
    for err in [
        old.open("f").unwrap_err(),
        old.create("g").unwrap_err(),
        old.crash().unwrap_err(),
        file.write_at(0, b"x").unwrap_err(),
        file.set_len(1).unwrap_err(),
        file.sync().unwrap_err(),
        file.len().unwrap_err(),
        file.read_at(0, &mut [0]).unwrap_err(),
    ] {
        assert_eq!(err.kind(), ErrorKind::Other);
    }
    assert_eq!(contents(&new, "f").unwrap(), b"");
}

#[test]
fn injected_error_hits_one_operation_of_each_kind() {
    let disk = SimDisk::new(1);
    let fail = || next_fault(&disk, Fault::Error(ErrorKind::StorageFull)).unwrap();
    let check = |err: io::Error| assert_eq!(err.kind(), ErrorKind::StorageFull);

    fail();
    check(disk.create("f").unwrap_err());
    assert_eq!(disk.open("f").unwrap_err().kind(), ErrorKind::NotFound);
    let mut file = disk.create("f").unwrap();
    file.write_at(0, b"abc").unwrap();

    fail();
    check(disk.open("f").unwrap_err());
    fail();
    check(file.len().unwrap_err());
    fail();
    check(file.read_at(0, &mut [0]).unwrap_err());
    fail();
    check(file.set_len(1).unwrap_err());
    fail();
    check(file.sync().unwrap_err());

    assert!(!disk.is_crashed().unwrap());
    assert_eq!(contents(&disk, "f").unwrap(), b"abc");
}

#[test]
fn failed_write_can_leave_its_beginning() {
    let seen = outcomes(b"...", |disk, file| {
        next_fault(disk, Fault::Error(ErrorKind::StorageFull))?;
        assert_eq!(
            file.write_at(0, b"NNN").unwrap_err().kind(),
            ErrorKind::StorageFull
        );
        file.sync()
    })
    .unwrap();
    assert_eq!(seen, set(&[b"...", b"N..", b"NN.", b"NNN"]));
}

#[test]
fn write_of_no_bytes_leaves_no_trace_after_a_crash() {
    let empty = outcomes(b"abc", |_, file| file.write_at(100, b"")).unwrap();
    assert_eq!(empty, set(&[b"abc"]));

    let failed = outcomes(b"abc", |disk, file| {
        next_fault(disk, Fault::Error(ErrorKind::StorageFull))?;
        assert_eq!(
            file.write_at(5, b"N").unwrap_err().kind(),
            ErrorKind::StorageFull
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(failed, set(&[b"abc", b"abc\0\0N", b"abc\0\0\0"]));
}

#[test]
fn successful_sync_does_not_rescue_writes_from_a_failed_one() {
    let seen = outcomes(b"..", |disk, file| {
        file.write_at(0, b"A")?;
        next_fault(disk, Fault::Error(ErrorKind::Other))?;
        assert_eq!(file.sync().unwrap_err().kind(), ErrorKind::Other);
        assert_eq!(contents(disk, "f")?, b"A.");
        file.write_at(1, b"B")?;
        file.sync()
    })
    .unwrap();
    assert_eq!(seen, set(&[b".B", b"AB"]));
}

#[test]
fn file_from_a_failed_create_can_reappear_after_a_crash() {
    let mut reappeared = BTreeSet::new();
    for seed in SEEDS {
        let disk = SimDisk::new(seed);
        next_fault(&disk, Fault::Error(ErrorKind::Other)).unwrap();
        assert_eq!(disk.create("f").unwrap_err().kind(), ErrorKind::Other);
        let _new = reappeared.insert(restarted(&disk).unwrap().open("f").is_ok());

        let disk = SimDisk::new(seed);
        next_fault(&disk, Fault::Error(ErrorKind::Other)).unwrap();
        assert_eq!(disk.create("f").unwrap_err().kind(), ErrorKind::Other);
        let _other = disk.create("g").unwrap();
        let disk = restarted(&disk).unwrap();
        assert_eq!(disk.open("f").unwrap_err().kind(), ErrorKind::NotFound);
    }
    assert_eq!(reappeared, BTreeSet::from([false, true]));
}

#[test]
fn faulty_create_never_erases_an_existing_file() {
    for fault in [Fault::Crash, Fault::Error(ErrorKind::Other)] {
        for seed in SEEDS {
            let disk = SimDisk::new(seed);
            let mut file = disk.create("f").unwrap();
            file.write_at(0, b"keep").unwrap();
            file.sync().unwrap();
            next_fault(&disk, fault).unwrap();
            assert_eq!(disk.create("f").unwrap_err().kind(), ErrorKind::Other);
            let disk = restarted(&disk).unwrap();
            assert_eq!(contents(&disk, "f").unwrap(), b"keep");
        }
    }
}

#[test]
fn refuses_a_fault_that_could_never_fire() {
    let disk = SimDisk::new(1);
    let _file = disk.create("f").unwrap();
    for past in [0, 1] {
        assert_eq!(
            disk.inject(past, Fault::Crash).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
    disk.inject(2, Fault::Crash).unwrap();
    assert_eq!(
        disk.inject(2, Fault::Error(ErrorKind::Other))
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(disk.open("f").unwrap_err().kind(), ErrorKind::Other);
    assert!(disk.is_crashed().unwrap());
}

#[test]
fn fault_can_hit_the_recovery_after_a_crash() {
    let disk = SimDisk::new(1);
    let _file = disk.create("f").unwrap();
    disk.crash().unwrap();
    next_fault(&disk, Fault::Crash).unwrap();
    let disk = disk.restart().unwrap();
    assert_eq!(disk.open("f").unwrap_err().kind(), ErrorKind::Other);
    let disk = restarted(&disk).unwrap();
    assert_eq!(contents(&disk, "f").unwrap(), b"");
}

#[test]
fn corruption_changes_every_byte_of_the_range_and_nothing_else() {
    for seed in SEEDS {
        let disk = SimDisk::new(seed);
        let mut file = disk.create("f").unwrap();
        file.write_at(0, b"abcdef").unwrap();
        file.sync().unwrap();
        disk.corrupt("f", 2..4).unwrap();

        let damaged = contents(&disk, "f").unwrap();
        assert_eq!(&damaged[..2], b"ab");
        assert_ne!(damaged[2], b'c');
        assert_ne!(damaged[3], b'd');
        assert_eq!(&damaged[4..], b"ef");
        assert_eq!(contents(&restarted(&disk).unwrap(), "f").unwrap(), damaged);
    }
}

#[test]
fn corruption_refuses_what_is_not_stored() {
    let disk = SimDisk::new(1);
    let mut file = disk.create("f").unwrap();
    file.write_at(0, b"abc").unwrap();
    let refused = |name: &str, range| disk.corrupt(name, range).unwrap_err().kind();

    assert_eq!(refused("f", 0..1), ErrorKind::InvalidInput, "without fsync");
    file.sync().unwrap();
    assert_eq!(refused("f", 1..1), ErrorKind::InvalidInput, "empty range");
    assert_eq!(
        refused("f", 2..4),
        ErrorKind::InvalidInput,
        "past the end of the file"
    );
    assert_eq!(refused("absent", 0..1), ErrorKind::NotFound);
    assert_eq!(contents(&disk, "f").unwrap(), b"abc");
    file.write_at(0, b"abc").unwrap();
    assert_eq!(
        refused("f", 0..1),
        ErrorKind::InvalidInput,
        "identical rewrite before sync"
    );
    file.sync().unwrap();
    disk.corrupt("f", 0..1).unwrap();
    let damaged = contents(&disk, "f").unwrap();
    assert_ne!(damaged[0], b'a');
    assert_eq!(&damaged[1..], b"bc");
}

#[test]
fn corruption_after_a_failed_sync_changes_the_durable_image() {
    let failed_sync = |seed| {
        let disk = SimDisk::new(seed);
        let mut file = disk.create("f").unwrap();
        file.write_at(0, b"abc").unwrap();
        next_fault(&disk, Fault::Error(ErrorKind::Other)).unwrap();
        assert_eq!(file.sync().unwrap_err().kind(), ErrorKind::Other);
        disk
    };
    let mut corrupted = 0;
    let mut empty = 0;
    for seed in SEEDS {
        let probe = failed_sync(seed);
        let durable = contents(&restarted(&probe).unwrap(), "f").unwrap();
        let disk = failed_sync(seed);
        match disk.corrupt("f", 0..1) {
            Ok(()) => {
                let after = contents(&disk, "f").unwrap();
                assert_eq!(after.len(), durable.len(), "seed {seed}");
                assert_ne!(after[0], durable[0], "seed {seed}");
                assert_eq!(&after[1..], &durable[1..], "seed {seed}");
                assert_eq!(
                    contents(&restarted(&disk).unwrap(), "f").unwrap(),
                    after,
                    "seed {seed}"
                );
                corrupted += 1;
            }
            Err(err) => {
                assert!(durable.is_empty(), "seed {seed}: durable {durable:?}");
                assert_eq!(err.kind(), ErrorKind::InvalidInput, "seed {seed}");
                empty += 1;
            }
        }
    }
    assert!(corrupted > 0 && empty > 0, "{corrupted} {empty}");
}

fn scenario(seed: u64) -> io::Result<Vec<u8>> {
    let disk = SimDisk::new(seed);
    let mut first = disk.create("a")?;
    let mut second = disk.create("b")?;
    first.write_at(0, &[1; 1500])?;
    first.sync()?;
    first.write_at(300, &[2; 1500])?;
    first.set_len(900)?;
    second.write_at(10, &[3; 700])?;
    next_fault(&disk, Fault::Error(ErrorKind::Other))?;
    assert_eq!(
        second.sync().map_err(|err| err.kind()).err(),
        Some(ErrorKind::Other)
    );
    next_fault(&disk, Fault::Error(ErrorKind::Other))?;
    assert_eq!(
        second
            .write_at(0, &[4; 600])
            .map_err(|err| err.kind())
            .err(),
        Some(ErrorKind::Other)
    );
    first.write_at(1000, &[5; 1200])?;
    next_fault(&disk, Fault::Crash)?;
    assert_eq!(
        disk.create("c").map_err(|err| err.kind()).err(),
        Some(ErrorKind::Other)
    );

    let disk = disk.restart()?;
    let mut image = Vec::new();
    for name in ["a", "b"] {
        if !contents(&disk, name)?.is_empty() {
            disk.corrupt(name, 0..1)?;
        }
        image.extend(contents(&disk, name)?);
        image.push(b'|');
    }
    image.push(u8::from(disk.open("c").is_ok()));
    Ok(image)
}

#[test]
fn same_seed_gives_the_same_bytes_and_other_seeds_differ() {
    let mut distinct = BTreeSet::new();
    let mut all = Vec::new();
    for seed in SEEDS {
        let image = scenario(seed).unwrap();
        assert_eq!(image, scenario(seed).unwrap(), "seed {seed}");
        all.extend(&image);
        let _new = distinct.insert(image);
    }
    assert!(distinct.len() > 250, "only {} outcomes", distinct.len());
    assert_eq!(crc32c(&all), 3_524_581_644);
}

const NOTE: &[u8] = b"note";
const NOTES: u64 = 3;

fn save_notes<D: Disk>(disk: &D, sync: bool, confirmed: &mut usize) -> io::Result<()> {
    let mut file = disk.create("notes")?;
    for _ in 0..NOTES {
        file.write_at(file.len()?, NOTE)?;
        if sync {
            file.sync()?;
        }
        *confirmed = confirmed.saturating_add(1);
    }
    Ok(())
}

fn loses_confirmed_note(seed: u64, crash_at: Option<u64>, sync: bool) -> io::Result<bool> {
    let disk = SimDisk::new(seed);
    if let Some(operation) = crash_at {
        disk.inject(operation, Fault::Crash)?;
    }
    let mut confirmed = 0;
    let finished = save_notes(&disk, sync, &mut confirmed).is_ok();
    assert_eq!(finished, crash_at.is_none());

    let disk = restarted(&disk)?;
    let stored = match contents(&disk, "notes") {
        Err(err) if err.kind() == ErrorKind::NotFound => Vec::new(),
        other => other?,
    };
    Ok(!stored.starts_with(&NOTE.repeat(confirmed)))
}

fn count_losses(sync: bool) -> io::Result<usize> {
    let clean = SimDisk::new(0);
    save_notes(&clean, sync, &mut 0)?;
    let crash_points = (1..=clean.operations()?).map(Some).chain([None]);

    let mut losses: usize = 0;
    for crash_at in crash_points {
        for seed in SEEDS {
            if loses_confirmed_note(seed, crash_at, sync)? {
                losses = losses.saturating_add(1);
            }
        }
    }
    Ok(losses)
}

#[test]
fn program_without_sync_is_caught_and_with_sync_is_not() {
    assert!(count_losses(false).unwrap() > 0);
    assert_eq!(count_losses(true).unwrap(), 0);
}

#[test]
fn a_requested_sync_makes_data_durable_after_a_few_operations() {
    for seed in 0..200 {
        let disk = SimDisk::new(seed);
        let mut file = disk.create("data.mark").unwrap();
        file.write_at(0, b"mark").unwrap();
        file.sync_soon().unwrap();
        for _ in 0..20 {
            let _len = file.len().unwrap();
        }
        disk.crash().unwrap();
        let disk = disk.restart().unwrap();
        assert_eq!(
            contents(&disk, "data.mark").unwrap(),
            b"mark",
            "seed {seed}"
        );
    }
}

#[test]
fn a_crash_right_after_a_requested_sync_can_still_lose_the_data() {
    let lost = SEEDS.clone().any(|seed| {
        let disk = SimDisk::new(seed);
        let mut file = disk.create("data.mark").unwrap();
        file.write_at(0, b"mark").unwrap();
        file.sync_soon().unwrap();
        disk.crash().unwrap();
        contents(&disk.restart().unwrap(), "data.mark")
            .unwrap()
            .is_empty()
    });
    assert!(lost);
}

#[test]
fn a_failed_requested_sync_is_reported_by_the_next_sync_of_that_file() {
    for later_is_soon in [false, true] {
        let disk = SimDisk::new(1);
        let mut file = disk.create("data.mark").unwrap();
        disk.inject(
            disk.operations().unwrap().saturating_add(1),
            Fault::Error(ErrorKind::PermissionDenied),
        )
        .unwrap();
        file.sync_soon().unwrap();
        let result = if later_is_soon {
            file.sync_soon()
        } else {
            file.sync()
        };
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
    }
}
