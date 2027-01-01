use std::collections::{BTreeMap, BTreeSet};

use crashdb::db::{Condition, Options, Transaction};
use crashdb::format::Settings;
use crashdb::wal::MAX_GOAL_CHARS;

pub(crate) type KvMap = BTreeMap<Vec<u8>, Vec<u8>>;

pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "usize fits in u64 (checked by assertion) and remainder does not exceed max"
    )]
    pub(crate) fn up_to(&mut self, max: usize) -> usize {
        const { assert!(usize::BITS <= u64::BITS) };
        let drawn = self.next_u64();
        let choices = (max as u64).checked_add(1);
        choices
            .and_then(|choices| drawn.checked_rem(choices))
            .unwrap_or(drawn) as usize
    }

    pub(crate) fn range(&mut self, min: usize, max: usize) -> usize {
        min.saturating_add(self.up_to(max.saturating_sub(min)))
    }

    pub(crate) fn coin(&mut self) -> bool {
        self.up_to(1) == 1
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PlannedChange {
    pub(crate) key: Vec<u8>,
    pub(crate) value: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub(crate) struct PlannedTx {
    pub(crate) goal: String,
    pub(crate) changes: Vec<PlannedChange>,
}

#[derive(Debug, Clone)]
pub(crate) struct HistoryRecord {
    pub(crate) tx_id: u64,
    pub(crate) goal: String,
    pub(crate) keys: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Model {
    pub(crate) settings: Settings,
    pub(crate) data: KvMap,
    pub(crate) history: Vec<HistoryRecord>,
    pub(crate) next_tx_id: u64,
    pub(crate) touched_keys: BTreeSet<Vec<u8>>,
}

impl Model {
    pub(crate) fn new(settings: Settings) -> Self {
        Self {
            settings,
            data: KvMap::new(),
            history: Vec::new(),
            next_tx_id: 1,
            touched_keys: BTreeSet::new(),
        }
    }

    pub(crate) fn apply(&mut self, tx: &PlannedTx) -> u64 {
        let tx_id = self.next_tx_id;
        self.next_tx_id = self.next_tx_id.saturating_add(1);
        let mut keys = Vec::with_capacity(tx.changes.len());
        for change in &tx.changes {
            let _new = self.touched_keys.insert(change.key.clone());
            keys.push(change.key.clone());
            match &change.value {
                Some(value) => {
                    let _old = self.data.insert(change.key.clone(), value.clone());
                }
                None => {
                    let _old = self.data.remove(&change.key);
                }
            }
        }
        let limit = self.settings.history_len;
        if limit != 0 {
            if !tx.goal.is_empty() || !keys.is_empty() {
                self.history.push(HistoryRecord {
                    tx_id,
                    goal: tx.goal.clone(),
                    keys,
                });
            }
            if limit != u64::MAX
                && let Some(old_tx) = tx_id.checked_sub(limit)
                && old_tx != 0
            {
                self.history.retain(|record| record.tx_id != old_tx);
            }
        }
        tx_id
    }

    pub(crate) fn with_applied(&self, tx: &PlannedTx) -> Self {
        let mut next = self.clone();
        let _tx_id = next.apply(tx);
        next
    }
}

pub(crate) fn random_settings(rng: &mut Rng) -> Settings {
    let require_goal = rng.coin();
    let history_len = match rng.up_to(7) {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 5,
        5 => 8,
        6 => 100_000,
        _ => u64::MAX,
    };
    Settings {
        require_goal,
        history_len,
    }
}

pub(crate) fn random_options(rng: &mut Rng) -> Options {
    let cache_frames = match rng.up_to(5) {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 4,
        4 => 8,
        _ => 16,
    };
    let checkpoint_bytes = match rng.up_to(4) {
        0 => 180,
        1 => 350,
        2 => 650,
        3 => 1_200,
        _ => 2_400,
    };
    Options {
        cache_frames,
        checkpoint_bytes,
        events: None,
    }
}

fn random_key(rng: &mut Rng) -> Vec<u8> {
    match rng.up_to(5) {
        0..=3 => format!("k/{:02}", rng.up_to(11)).into_bytes(),
        4 => format!("prefix/shared/item/{:02}", rng.up_to(5)).into_bytes(),
        _ => format!("p/{:02}", rng.up_to(3)).into_bytes(),
    }
}

fn random_value(rng: &mut Rng) -> Vec<u8> {
    let len = match rng.up_to(5) {
        0 => 0,
        1 => rng.range(1, 16),
        2 => rng.range(16, 96),
        3 => rng.range(96, 256),
        4 => rng.range(256, 600),
        _ => rng.range(600, 1_024),
    };
    let fill = u8::try_from(rng.range(0, 255)).unwrap_or(0);
    (0..len)
        .map(|i| fill.wrapping_add(u8::try_from(i % 251).unwrap_or(0)))
        .collect()
}

fn random_goal(rng: &mut Rng, require_goal: bool) -> String {
    if !require_goal && rng.up_to(3) == 0 {
        return String::new();
    }
    match rng.up_to(4) {
        0 => format!("goal-{}", rng.next_u64() % 10_000),
        1 => "holiday discount for item".to_owned(),
        2 => "zmiana ceny 🦀🔥".to_owned(),
        3 => "g".repeat(rng.range(1, 80)),
        _ => "é".repeat(rng.range(1, MAX_GOAL_CHARS.min(120))),
    }
}

pub(crate) fn build_transaction(
    rng: &mut Rng,
    model: &Model,
    allow_failing_condition: bool,
    force_condition: bool,
) -> (Transaction, PlannedTx, bool) {
    let goal = random_goal(rng, model.settings.require_goal);
    let mut tx = Transaction::new(goal.clone());
    let change_count = if force_condition {
        rng.range(1, 5)
    } else {
        rng.range(0, 6)
    };
    let mut used = BTreeSet::new();
    let mut changes = Vec::new();
    let mut expected_fail = false;

    for idx in 0..change_count {
        let key = random_key(rng);
        if !used.insert(key.clone()) {
            continue;
        }
        let existing = model.data.get(&key);
        let is_delete = existing.is_some() && rng.up_to(3) == 0;
        let use_condition = (force_condition && idx == 0) || rng.up_to(3) == 0;
        let should_fail = use_condition && allow_failing_condition && rng.up_to(3) == 0;
        let value = (!is_delete).then(|| random_value(rng));
        let condition = if use_condition {
            let cond = if should_fail {
                expected_fail = true;
                match existing {
                    Some(_) => Condition::Absent,
                    None => Condition::Value(b"not-there".to_vec()),
                }
            } else {
                match existing {
                    Some(current) => Condition::Value(current.clone()),
                    None => Condition::Absent,
                }
            };
            Some(cond)
        } else {
            None
        };
        match (&value, condition) {
            (Some(val), Some(cond)) => tx.put_if(key.clone(), val.clone(), cond),
            (Some(val), None) => tx.put(key.clone(), val.clone()),
            (None, Some(cond)) => tx.delete_if(key.clone(), cond),
            (None, None) => tx.delete(key.clone()),
        }
        changes.push(PlannedChange { key, value });
    }
    (tx, PlannedTx { goal, changes }, expected_fail)
}
