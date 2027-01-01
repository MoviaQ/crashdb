use std::collections::BTreeMap;

use crashdb::disk::Disk;
use crashdb::format::Settings;
use crashdb::sim::SimDisk;
use crashdb::store::{DATA_FILE, LogPosition, Store, StoreError};

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

const LOG: LogPosition = LogPosition {
    tx_id: 0,
    lsn: 0,
    wal_id: [0; 16],
};

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, limit: usize) -> usize {
        let number = usize::from_le_bytes(self.next_u64().to_le_bytes());
        number.checked_rem(limit).unwrap_or(0)
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_u64().to_le_bytes()[0]).collect()
    }
}

const MAX_SCAN_ENTRIES: usize = 200_000;

fn contents_limited(
    store: &mut Store<crashdb::sim::SimFile>,
    limit: usize,
) -> Result<Model, StoreError> {
    store.check()?;
    let mut all = Model::new();
    for entry in store.scan(..)? {
        let (key, value) = entry?;
        if let Some((last, _)) = all.last_key_value()
            && last >= &key
        {
            return Err(StoreError::Io(std::io::Error::other(format!(
                "scan order violation: {last:?} followed by {key:?}"
            ))));
        }
        if all.len() >= limit {
            return Err(StoreError::Io(std::io::Error::other(format!(
                "scan exceeded limit of {limit} entries"
            ))));
        }
        all.extend([(key, value)]);
    }
    Ok(all)
}

fn contents(store: &mut Store<crashdb::sim::SimFile>) -> Result<Model, StoreError> {
    contents_limited(store, MAX_SCAN_ENTRIES)
}

#[test]
fn contents_limited_rejects_exceeding_cap() {
    let disk = SimDisk::new(1);
    let mut store = Store::create_with_cache(&disk, Settings::default(), LOG, 2).unwrap();
    for key in [b"a", b"b", b"c"] {
        store.insert(key, b"v").unwrap();
    }
    let err = contents_limited(&mut store, 2).unwrap_err();
    assert!(err.to_string().contains("exceeded limit of 2"));
    assert_eq!(contents_limited(&mut store, 3).unwrap().len(), 3);
}

#[test]
fn tiny_cache_matches_model() {
    for frames in [1, 2, 3] {
        let disk = SimDisk::new(11);
        let mut store = Store::create_with_cache(&disk, Settings::default(), LOG, frames).unwrap();
        let mut model = Model::new();
        let mut rng = Rng(0x0008_0000_0000_0000 | u64::try_from(frames).unwrap());

        for i in 0..350_u32 {
            let key = format!("key/{i:04}/{}", rng.below(5)).into_bytes();
            let value_len = rng.below(250);
            let value = rng.bytes(value_len);
            store.insert(&key, &value).unwrap();
            model.extend([(key, value)]);
            if i % 90 == 89 {
                store.checkpoint(LOG).unwrap();
                assert_eq!(contents(&mut store).unwrap(), model, "frames {frames}");
            }
        }
        store.checkpoint(LOG).unwrap();
        assert_eq!(contents(&mut store).unwrap(), model, "frames {frames}");
        for key in model.keys().take(80) {
            assert_eq!(store.get(key).unwrap().as_ref(), model.get(key));
        }

        drop(store);
        let mut reopened = Store::open_with_cache(&disk, frames).unwrap();
        assert_eq!(contents(&mut reopened).unwrap(), model, "frames {frames}");

        for _ in 0..160_u32 {
            let index = rng.below(350);
            let key = format!("key/{index:04}/{}", rng.below(5)).into_bytes();
            let value_len = rng.below(600);
            let value = rng.bytes(value_len);
            reopened.insert(&key, &value).unwrap();
            model.extend([(key, value)]);
        }
        reopened.checkpoint(LOG).unwrap();
        assert_eq!(contents(&mut reopened).unwrap(), model, "frames {frames}");
        drop(reopened);

        let mut reopened = Store::open_with_cache(&disk, frames).unwrap();
        assert_eq!(contents(&mut reopened).unwrap(), model, "frames {frames}");
    }
}

#[test]
fn tiny_cache_deletes_down_to_empty_and_inserts_again() {
    for frames in [1, 2] {
        let disk = SimDisk::new(12);
        let mut store = Store::create_with_cache(&disk, Settings::default(), LOG, frames).unwrap();
        let mut model = Model::new();
        for i in 0..300_u32 {
            let key = format!("key/{i:04}").into_bytes();
            let value = vec![u8::try_from(i.checked_rem(251).unwrap()).unwrap(); 300];
            store.insert(&key, &value).unwrap();
            model.extend([(key, value)]);
        }
        store.checkpoint(LOG).unwrap();
        assert_eq!(contents(&mut store).unwrap(), model);

        for i in (0..300_u32).step_by(2) {
            let key = format!("key/{i:04}").into_bytes();
            store.delete(&key).unwrap();
            let _old = model.remove(&key);
        }
        store.checkpoint(LOG).unwrap();
        assert_eq!(contents(&mut store).unwrap(), model, "frames {frames}");

        let keys: Vec<_> = model.keys().cloned().collect();
        for key in keys {
            store.delete(&key).unwrap();
        }
        model.clear();
        store.checkpoint(LOG).unwrap();
        assert_eq!(contents(&mut store).unwrap(), model, "frames {frames}");
        store.insert(b"new", b"1").unwrap();
        model.extend([(b"new".to_vec(), b"1".to_vec())]);
        store.checkpoint(LOG).unwrap();
        assert_eq!(contents(&mut store).unwrap(), model, "frames {frames}");
        drop(store);
        let mut reopened = Store::open_with_cache(&disk, frames).unwrap();
        assert_eq!(contents(&mut reopened).unwrap(), model, "frames {frames}");
    }
}

#[test]
fn cache_serves_repeated_reads_without_disk_reads() {
    let disk = SimDisk::new(1);
    let mut store = Store::create_with_cache(&disk, Settings::default(), LOG, 2).unwrap();
    for i in 0..400_u32 {
        let key = format!("key/{i:04}").into_bytes();
        store
            .insert(&key, &format!("value/{i}").repeat(4).into_bytes())
            .unwrap();
    }
    store.checkpoint(LOG).unwrap();
    drop(store);

    let mut store = Store::open_with_cache(&disk, 2).unwrap();
    let key = b"key/0100".to_vec();
    let _first = store.get(&key).unwrap().unwrap();
    let operations = disk.operations().unwrap();
    for _ in 0..50 {
        assert_eq!(
            store.get(&key).unwrap(),
            Some("value/100".repeat(4).into_bytes())
        );
    }
    assert_eq!(disk.operations().unwrap(), operations);
}

#[test]
fn eviction_keeps_recently_read_leaf_and_evicts_least_recently_used() {
    let disk = SimDisk::new(1);
    let mut store = Store::create_with_cache(&disk, Settings::default(), LOG, 3).unwrap();
    let value = vec![b'x'; 500];
    for i in 0..40_u32 {
        let key = format!("key/{i:04}").into_bytes();
        store.insert(&key, &value).unwrap();
    }
    store.checkpoint(LOG).unwrap();
    drop(store);

    let mut store = Store::open_with_cache(&disk, 3).unwrap();
    let first = b"key/0000".to_vec();
    let middle = b"key/0020".to_vec();
    let last = b"key/0039".to_vec();

    assert_eq!(store.get(&first).unwrap(), Some(value.clone()));
    assert_eq!(store.get(&middle).unwrap(), Some(value.clone()));
    assert_eq!(store.get(&first).unwrap(), Some(value.clone()));
    let after_refresh = disk.operations().unwrap();
    assert_eq!(store.get(&last).unwrap(), Some(value.clone()));
    let after_evict = disk.operations().unwrap();
    assert!(after_evict > after_refresh);

    assert_eq!(store.get(&first).unwrap(), Some(value.clone()));
    assert_eq!(disk.operations().unwrap(), after_evict);

    assert_eq!(store.get(&middle).unwrap(), Some(value));
    assert!(disk.operations().unwrap() > after_evict);
}

#[test]
fn zero_cache_frames_is_refused_before_touching_disk() {
    let disk = SimDisk::new(1);
    assert!(matches!(
        Store::create_with_cache(&disk, Settings::default(), LOG, 0),
        Err(StoreError::InvalidCacheSize)
    ));
    assert!(matches!(
        Store::open_with_cache(&disk, 0),
        Err(StoreError::InvalidCacheSize)
    ));
    assert_eq!(disk.operations().unwrap(), 0);
    assert_eq!(
        disk.open(DATA_FILE).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}
