use std::collections::BTreeMap;
use std::ops::Bound;

use crashdb::format::Settings;
use crashdb::sim::{SimDisk, SimFile};
use crashdb::store::{LogPosition, Store, StoreError};
use crashdb::tree::{MAX_KEY_LEN, MAX_VALUE_LEN, TreeError};

type Tree = Store<SimFile>;
type Model = BTreeMap<Vec<u8>, Vec<u8>>;
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const LOG: LogPosition = LogPosition {
    tx_id: 0,
    lsn: 0,
    wal_id: [0; 16],
};

fn new_tree() -> Result<Tree, StoreError> {
    Store::create(&SimDisk::new(1), Settings::default(), LOG)
}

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

fn insert_both(tree: &mut Tree, model: &mut Model, key: Vec<u8>, value: Vec<u8>) {
    assert_eq!(tree.insert(&key, &value), Ok(()));
    model.extend([(key, value)]);
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

const MAX_ROWS: usize = 200_000;

fn scan_limited(
    tree: &mut Tree,
    start: Bound<&[u8]>,
    end: Bound<&[u8]>,
    limit: usize,
) -> TestResult<Rows> {
    let mut rows = Vec::new();
    for entry in tree.scan((start, end))? {
        let row = entry?;
        if let Some((last, _)) = rows.last()
            && last >= &row.0
        {
            return Err(format!("scan order violation: {:?} followed by {:?}", last, row.0).into());
        }
        if rows.len() >= limit {
            return Err(format!("scan exceeded limit of {limit} rows").into());
        }
        rows.push(row);
    }
    Ok(rows)
}

fn scan(tree: &mut Tree, start: Bound<&[u8]>, end: Bound<&[u8]>) -> TestResult<Rows> {
    scan_limited(tree, start, end, MAX_ROWS)
}

#[test]
fn scan_limited_rejects_exceeding_cap() {
    let mut tree = new_tree().unwrap();
    for key in [b"a", b"b", b"c"] {
        tree.insert(key, b"v").unwrap();
    }
    let err = scan_limited(&mut tree, Bound::Unbounded, Bound::Unbounded, 2).unwrap_err();
    assert!(err.to_string().contains("exceeded limit of 2"));
    assert_eq!(
        scan_limited(&mut tree, Bound::Unbounded, Bound::Unbounded, 3)
            .unwrap()
            .len(),
        3
    );
}

fn assert_matches(tree: &mut Tree, model: &Model) {
    assert_same_contents(tree, model);
    assert_eq!(tree.checkpoint(LOG).map_err(|err| err.to_string()), Ok(()));
    assert_same_contents(tree, model);
}

fn assert_same_contents(tree: &mut Tree, model: &Model) {
    assert_eq!(tree.check().map_err(|err| err.to_string()), Ok(()));
    for (key, value) in model {
        assert_eq!(
            tree.get(key).map_err(|err| err.to_string()),
            Ok(Some(value.clone()))
        );
    }
    for key in model.keys().take(64) {
        let mut probe = key.clone();
        probe.push(0xFF);
        if !model.contains_key(&probe) {
            assert_eq!(
                tree.get(&probe).map_err(|err| err.to_string()),
                Ok(None),
                "absent key {probe:?} was found"
            );
        }
    }
    let all: Vec<_> = model.clone().into_iter().collect();
    assert_eq!(
        scan(tree, Bound::Unbounded, Bound::Unbounded).map_err(|err| err.to_string()),
        Ok(all)
    );
}

fn random_bound(rng: &mut Rng, key: &[u8]) -> Bound<Vec<u8>> {
    match rng.below(5) {
        0 => Bound::Unbounded,
        1 | 2 => Bound::Included(key.to_vec()),
        _ => Bound::Excluded(key.to_vec()),
    }
}

fn expected_range(model: &Model, start: &Bound<Vec<u8>>, end: &Bound<Vec<u8>>) -> Rows {
    model
        .iter()
        .filter(|(key, _)| match start {
            Bound::Unbounded => true,
            Bound::Included(start) => *key >= start,
            Bound::Excluded(start) => *key > start,
        })
        .filter(|(key, _)| match end {
            Bound::Unbounded => true,
            Bound::Included(end) => *key <= end,
            Bound::Excluded(end) => *key < end,
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn as_slice(bound: &Bound<Vec<u8>>) -> Bound<&[u8]> {
    bound.as_ref().map(Vec::as_slice)
}

#[test]
fn empty_tree_has_no_entries() {
    let mut tree = new_tree().unwrap();
    assert_matches(&mut tree, &Model::new());
    assert_eq!(tree.get(b"").unwrap(), None);
    assert_eq!(tree.get(b"key").unwrap(), None);
}

#[test]
fn insert_overwrites_previous_value() {
    let mut tree = new_tree().unwrap();
    tree.insert(b"price", b"69").unwrap();
    tree.insert(b"price", b"49").unwrap();
    assert_eq!(tree.get(b"price").unwrap(), Some(b"49".to_vec()));
    assert_eq!(tree.get(b"pric").unwrap(), None);
    assert_eq!(tree.get(b"price1").unwrap(), None);
    assert_eq!(
        scan(&mut tree, Bound::Unbounded, Bound::Unbounded)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn empty_key_and_value_are_ordinary_entries() {
    let mut tree = new_tree().unwrap();
    let mut model = Model::new();
    for i in 0..2_000_u32 {
        insert_both(&mut tree, &mut model, i.to_be_bytes().to_vec(), Vec::new());
    }
    insert_both(&mut tree, &mut model, Vec::new(), b"empty key".to_vec());
    assert_matches(&mut tree, &model);
}

#[test]
fn rejects_too_long_key_and_value_without_changing_the_tree() {
    let mut tree = new_tree().unwrap();
    tree.insert(b"a", b"1").unwrap();

    let key = tree.insert(&[b'k'; MAX_KEY_LEN + 2], b"x").unwrap_err();
    assert_eq!(key, TreeError::KeyTooLong { len: 130 });
    assert_eq!(
        key.to_string(),
        "key has 130 B, the limit is 128 B (2 B too many)"
    );

    let value = tree.insert(b"a", &[b'v'; MAX_VALUE_LEN + 1]).unwrap_err();
    assert_eq!(value, TreeError::ValueTooLong { len: 1025 });
    assert_eq!(
        value.to_string(),
        "value has 1025 B, the limit is 1024 B (1 B too many)"
    );

    let model = Model::from([(b"a".to_vec(), b"1".to_vec())]);
    assert_matches(&mut tree, &model);
}

#[test]
fn looking_up_a_key_over_the_limit_finds_nothing() {
    let mut tree = new_tree().unwrap();
    tree.insert(&[b'k'; MAX_KEY_LEN], b"x").unwrap();
    assert_eq!(tree.get(&[b'k'; MAX_KEY_LEN + 1]).unwrap(), None);
}

#[test]
fn accepts_entries_of_maximum_size_in_any_order() {
    let mut rng = Rng(0x0005_0000_0000_0001);
    let mut tree = new_tree().unwrap();
    let mut model = Model::new();
    for _ in 0..500 {
        let key = rng.bytes(MAX_KEY_LEN);
        let value = rng.bytes(MAX_VALUE_LEN);
        insert_both(&mut tree, &mut model, key, value);
    }
    assert_matches(&mut tree, &model);
}

#[test]
fn growing_a_value_in_a_full_page_splits_it() {
    let mut tree = new_tree().unwrap();
    let mut model = Model::new();
    for i in 0..200_u8 {
        insert_both(&mut tree, &mut model, vec![i], vec![i; 10]);
    }
    for i in 0..200_u8 {
        insert_both(&mut tree, &mut model, vec![i], vec![i; MAX_VALUE_LEN]);
    }
    assert_matches(&mut tree, &model);
}

#[test]
fn ascending_and_descending_order() {
    for descending in [false, true] {
        let mut tree = new_tree().unwrap();
        let mut model = Model::new();
        for i in 0..5_000_u32 {
            let i = if descending { 4_999 - i } else { i };
            let key = format!("key/{i:05}").into_bytes();
            insert_both(&mut tree, &mut model, key, i.to_le_bytes().to_vec());
        }
        assert_matches(&mut tree, &model);
    }
}

#[test]
fn keys_with_long_common_prefixes_match_the_model() {
    for seed in 1..=10_u64 {
        let mut rng = Rng(0x0005_0000_0013_0000 | seed);
        let mut tree = new_tree().unwrap();
        let mut model = Model::new();
        for _ in 0..4 {
            for _ in 0..1_500 {
                let first = b"amz"[rng.below(3)];
                let prefix_len = [0, 40, MAX_KEY_LEN - 5][rng.below(3)];
                let mut key = vec![first; prefix_len];
                key.extend(format!("{:05}", rng.below(100_000)).bytes());
                let value_len = if rng.below(20) == 0 {
                    MAX_VALUE_LEN
                } else {
                    60
                };
                let value = rng.bytes(value_len);
                insert_both(&mut tree, &mut model, key, value);
            }
            let stranger_len = rng.below(MAX_KEY_LEN + 1);
            for stranger in *b" ~" {
                let key = vec![stranger; stranger_len];
                insert_both(&mut tree, &mut model, key, vec![0; MAX_VALUE_LEN]);
            }
            assert_matches(&mut tree, &model);
        }
    }
}

#[test]
fn random_operations_match_the_model() {
    for seed in 1..=20_u64 {
        let mut rng = Rng(0x0005_0000_0000_0000 | seed);
        let mut tree = new_tree().unwrap();
        let mut model = Model::new();
        let max_key = if seed % 2 == 0 { 2 } else { MAX_KEY_LEN };
        for _series in 0..5 {
            for _ in 0..200 {
                let key_len = rng.below(max_key + 1);
                let key = rng.bytes(key_len);
                let value_len = match rng.below(4) {
                    0 => rng.below(MAX_VALUE_LEN + 1),
                    _ => rng.below(40),
                };
                let value = rng.bytes(value_len);
                insert_both(&mut tree, &mut model, key, value);
            }
            assert_matches(&mut tree, &model);

            for _ in 0..100 {
                let key_len = rng.below(max_key + 1);
                let key = rng.bytes(key_len);
                assert_eq!(
                    tree.get(&key).unwrap(),
                    model.get(&key).cloned(),
                    "seed {seed}"
                );
            }

            let keys: Vec<_> = model.keys().cloned().collect();
            for _ in 0..50 {
                let mut bound = || {
                    let key = if rng.below(2) == 0 {
                        keys[rng.below(keys.len())].clone()
                    } else {
                        let len = rng.below(max_key + 1);
                        rng.bytes(len)
                    };
                    random_bound(&mut rng, &key)
                };
                let (start, end) = (bound(), bound());
                assert_eq!(
                    scan(&mut tree, as_slice(&start), as_slice(&end)).unwrap(),
                    expected_range(&model, &start, &end),
                    "seed {seed}, range {start:?}..{end:?}"
                );
            }
        }
    }
}

#[test]
fn random_overwrites_and_deletes_match_the_model_with_bounded_scans() {
    for seed in 1..=8_u64 {
        let mut rng = Rng(0x000B_0000_0000_0000 | seed);
        let mut tree = new_tree().unwrap();
        let mut model = Model::new();
        let max_key = if seed % 2 == 0 { 2 } else { MAX_KEY_LEN };
        let mut known_keys: Vec<Vec<u8>> = Vec::new();
        for round in 0..6 {
            for _ in 0..150 {
                let key = if rng.below(3) == 0 && !known_keys.is_empty() {
                    known_keys[rng.below(known_keys.len())].clone()
                } else {
                    let key_len = rng.below(max_key + 1);
                    rng.bytes(key_len)
                };
                if rng.below(4) == 0 {
                    delete_both(&mut tree, &mut model, &key);
                } else {
                    let value_len = match rng.below(4) {
                        0 => rng.below(MAX_VALUE_LEN + 1),
                        _ => rng.below(40),
                    };
                    let value = rng.bytes(value_len);
                    insert_both(&mut tree, &mut model, key.clone(), value);
                }
                if !known_keys.contains(&key) {
                    known_keys.push(key);
                }
            }
            if round % 2 == 1 {
                assert_matches(&mut tree, &model);
            } else {
                assert_same_contents(&mut tree, &model);
            }
            for key in &known_keys {
                if !model.contains_key(key) {
                    assert_eq!(tree.get(key).unwrap(), None, "seed {seed}");
                }
            }
            for _ in 0..40 {
                let mut bound = || {
                    let key = if rng.below(2) == 0 && !known_keys.is_empty() {
                        known_keys[rng.below(known_keys.len())].clone()
                    } else {
                        let len = rng.below(max_key + 1);
                        rng.bytes(len)
                    };
                    random_bound(&mut rng, &key)
                };
                let (start, end) = (bound(), bound());
                assert_eq!(
                    scan(&mut tree, as_slice(&start), as_slice(&end)).unwrap(),
                    expected_range(&model, &start, &end),
                    "seed {seed}, range {start:?}..{end:?}"
                );
            }
        }
    }
}

#[test]
fn scan_with_reversed_bounds_is_empty() {
    let mut tree = new_tree().unwrap();
    for key in [b"a", b"b", b"c"] {
        tree.insert(key, b"").unwrap();
    }
    assert_eq!(
        scan(&mut tree, Bound::Included(b"c"), Bound::Included(b"a")).unwrap(),
        Vec::new()
    );
}

#[test]
fn scan_accepts_plain_ranges() {
    let mut tree = new_tree().unwrap();
    for key in [b"a", b"b", b"c"] {
        tree.insert(key, b"").unwrap();
    }
    let keys = |entries: crashdb::tree::Scan<'_, SimFile>| {
        let mut out = Vec::new();
        for entry in entries {
            assert!(out.len() < MAX_ROWS, "scan exceeded limit of {MAX_ROWS}");
            out.push(entry.unwrap().0);
        }
        out
    };
    assert_eq!(keys(tree.scan(..).unwrap()).len(), 3);
    let range = b"a".as_slice()..b"c".as_slice();
    assert_eq!(keys(tree.scan(range).unwrap()), [b"a", b"b"]);
}

#[test]
fn holds_one_hundred_thousand_keys() {
    const COUNT: usize = 100_000;
    let mut rng = Rng(0x0005_0000_0010_0000);
    let mut tree = new_tree().unwrap();
    let mut model = Model::new();
    while model.len() < COUNT {
        let key = rng.bytes(16);
        let value_len = rng.below(100);
        let value = rng.bytes(value_len);
        insert_both(&mut tree, &mut model, key, value);
    }
    assert_eq!(model.len(), COUNT);
    assert_matches(&mut tree, &model);
}

fn delete_both(tree: &mut Tree, model: &mut Model, key: &[u8]) {
    assert_eq!(tree.delete(key), Ok(()));
    let _old = model.remove(key);
}

#[test]
fn deleted_keys_are_gone_before_and_after_the_checkpoint() {
    let mut tree = new_tree().unwrap();
    let mut model = Model::new();
    for key in [b"a", b"b", b"c"] {
        insert_both(&mut tree, &mut model, key.to_vec(), b"1".to_vec());
    }
    assert_matches(&mut tree, &model);

    delete_both(&mut tree, &mut model, b"b");
    delete_both(&mut tree, &mut model, b"missing");
    assert_eq!(tree.get(b"b").unwrap(), None);
    assert_eq!(
        scan(&mut tree, Bound::Included(b"b"), Bound::Unbounded).unwrap(),
        vec![(b"c".to_vec(), b"1".to_vec())]
    );
    assert_matches(&mut tree, &model);
    assert_eq!(tree.get(b"b").unwrap(), None);

    insert_both(&mut tree, &mut model, b"d".to_vec(), b"2".to_vec());
    delete_both(&mut tree, &mut model, b"d");
    delete_both(&mut tree, &mut model, b"a");
    insert_both(&mut tree, &mut model, b"a".to_vec(), b"3".to_vec());
    assert_matches(&mut tree, &model);
}

#[test]
fn deleting_a_too_long_key_is_refused() {
    let mut tree = new_tree().unwrap();
    assert_eq!(
        tree.delete(&[b'k'; MAX_KEY_LEN + 1]),
        Err(TreeError::KeyTooLong {
            len: MAX_KEY_LEN + 1
        })
    );
}

#[test]
fn random_deletes_match_the_model_down_to_an_empty_tree() {
    for seed in 1..=6_u64 {
        let mut rng = Rng(0x0007_0000_0000_0000 | seed);
        let mut tree = new_tree().unwrap();
        let mut model = Model::new();
        for _ in 0..3_000 {
            let prefix_len = [0, MAX_KEY_LEN - 5][rng.below(2)];
            let mut key = vec![b"amz"[rng.below(3)]; prefix_len];
            key.extend(format!("{:05}", rng.below(100_000)).bytes());
            let value = rng.bytes(300);
            insert_both(&mut tree, &mut model, key, value);
        }
        assert_matches(&mut tree, &model);
        while !model.is_empty() {
            let keys: Vec<_> = model.keys().cloned().collect();
            let start = rng.below(keys.len());
            for key in keys.iter().skip(start).take(rng.below(900) + 1) {
                delete_both(&mut tree, &mut model, key);
            }
            for _ in 0..50 {
                let key = &keys[rng.below(keys.len())];
                delete_both(&mut tree, &mut model, key);
            }
            for _ in 0..20 {
                let key = rng.bytes(8);
                let value = rng.bytes(300);
                if !model.is_empty() && keys.len() > 200 {
                    insert_both(&mut tree, &mut model, key, value);
                }
            }
            assert_matches(&mut tree, &model);
        }
        insert_both(&mut tree, &mut model, b"new".to_vec(), b"1".to_vec());
        assert_matches(&mut tree, &model);
    }
}
