use std::collections::BTreeMap;

use crashdb::db::Database;
use crashdb::disk::DiskFile;
use crashdb::history::{self, HistoryAnswer, HistoryEntry};

use crate::TestResult;
use crate::model::{HistoryRecord, KvMap, Model};

#[derive(Debug)]
struct ActualHistory {
    tx_id: u64,
    commit_time: u64,
    goal: Option<String>,
    keys: Vec<Vec<u8>>,
}

fn read_user_data<F: DiskFile>(db: &mut Database<F>) -> TestResult<KvMap> {
    let mut data = KvMap::new();
    for entry in db.scan(..)? {
        let (key, value) = entry?;
        if !history::is_reserved_key(&key) {
            let _old = data.insert(key, value);
        }
    }
    Ok(data)
}

fn read_history<F: DiskFile>(db: &mut Database<F>) -> TestResult<Vec<ActualHistory>> {
    let mut grouped: BTreeMap<u64, BTreeMap<u32, Vec<u8>>> = BTreeMap::new();
    let start = history::HISTORY_PREFIX;
    for entry in db.scan(start..)? {
        let (key, value) = entry?;
        let Some(rest) = key.strip_prefix(start) else {
            continue;
        };
        let slash = rest
            .iter()
            .position(|byte| *byte == b'/')
            .ok_or("history key missing slash")?;
        let tx_part = rest.get(..slash).ok_or("missing tx id")?;
        let idx_part = rest.get(slash.saturating_add(1)..).ok_or("missing index")?;
        if tx_part.len() != 20 || idx_part.len() != 4 {
            return Err(format!("malformed history key {}", String::from_utf8_lossy(&key)).into());
        }
        let tx_id = std::str::from_utf8(tx_part)?.parse::<u64>()?;
        let index = std::str::from_utf8(idx_part)?.parse::<u32>()?;
        let old = grouped.entry(tx_id).or_default().insert(index, value);
        if old.is_some() {
            return Err("duplicate history key".into());
        }
    }

    let mut out = Vec::with_capacity(grouped.len());
    let mut prev_time = 0_u64;
    for (tx_id, entries) in grouped {
        let (goal, commit_time, header_count) = match entries.get(&0) {
            Some(bytes) => {
                let header = HistoryEntry::decode_value(tx_id, bytes)?;
                if header.commit_time < prev_time {
                    return Err("history commit_time moved backwards".into());
                }
                prev_time = header.commit_time;
                (Some(header.goal), header.commit_time, 1_usize)
            }
            None => (None, 0, 0_usize),
        };
        let mut keys = Vec::new();
        let mut index = 1_u32;
        while let Some(key) = entries.get(&index) {
            keys.push(key.clone());
            index = index.checked_add(1).ok_or("history index overflow")?;
        }
        if entries.len() != keys.len().saturating_add(header_count) {
            return Err(format!("non-contiguous history entries for tx {tx_id}").into());
        }
        out.push(ActualHistory {
            tx_id,
            commit_time,
            goal,
            keys,
        });
    }
    Ok(out)
}

fn history_matches(actual: &[ActualHistory], expected: &[HistoryRecord]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    actual.iter().zip(expected).all(|(seen, exp)| {
        let expected_goal = (!exp.goal.is_empty()).then_some(exp.goal.as_str());
        seen.tx_id == exp.tx_id
            && seen.goal.as_deref() == expected_goal
            && seen.keys == exp.keys
            && (expected_goal.is_none() || seen.commit_time > 0)
    })
}

fn verify_history_queries<F: DiskFile>(
    db: &mut Database<F>,
    actual: &[ActualHistory],
    model: &Model,
) -> TestResult {
    let mut latest: BTreeMap<&[u8], usize> = BTreeMap::new();
    for (idx, record) in model.history.iter().enumerate() {
        for key in &record.keys {
            let _old = latest.insert(key.as_slice(), idx);
        }
    }
    let mut query_keys: Vec<&[u8]> = model.touched_keys.iter().map(Vec::as_slice).collect();
    query_keys.push(b"never/touched");
    for key in query_keys {
        let answer = db.history(key)?;
        match latest.get(key).copied() {
            Some(idx) => {
                let expected = model.history.get(idx).ok_or("missing expected history")?;
                let seen = actual.get(idx).ok_or("missing actual history")?;
                if expected.goal.is_empty() {
                    if answer != HistoryAnswer::NotFound {
                        return Err(format!(
                            "expected NotFound for goal-less key {:?}, got {answer:?}",
                            String::from_utf8_lossy(key)
                        )
                        .into());
                    }
                } else {
                    match answer {
                        HistoryAnswer::Found(entry) => {
                            if entry.tx_id != seen.tx_id
                                || entry.commit_time != seen.commit_time
                                || entry.goal != expected.goal
                            {
                                return Err(format!(
                                    "history mismatch for {:?}",
                                    String::from_utf8_lossy(key)
                                )
                                .into());
                            }
                        }
                        HistoryAnswer::NotFound => {
                            return Err(format!(
                                "missing history for {:?}",
                                String::from_utf8_lossy(key)
                            )
                            .into());
                        }
                    }
                }
            }
            None => {
                if answer != HistoryAnswer::NotFound {
                    return Err(format!(
                        "unexpected history for {:?}: {answer:?}",
                        String::from_utf8_lossy(key)
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn verify_exact_model<F: DiskFile>(
    db: &mut Database<F>,
    model: &Model,
    context: &str,
) -> TestResult {
    db.check()
        .map_err(|err| format!("{context}: check failed: {err}"))?;
    let expected_tx = model.next_tx_id.saturating_sub(1);
    let actual_tx = db.last_tx();
    if actual_tx != expected_tx {
        return Err(format!(
            "{context}: tx id mismatch (actual {actual_tx}, expected {expected_tx})"
        )
        .into());
    }
    let data = read_user_data(db)?;
    if data != model.data {
        return Err(format!(
            "{context}: data mismatch (actual {} keys, expected {} keys)",
            data.len(),
            model.data.len()
        )
        .into());
    }
    let history = read_history(db)?;
    if !history_matches(&history, &model.history) {
        return Err(format!(
            "{context}: history mismatch (actual {history:?}, expected {:?})",
            model.history
        )
        .into());
    }
    verify_history_queries(db, &history, model).map_err(|err| format!("{context}: {err}").into())
}

pub(crate) fn verify_crash_state<F: DiskFile>(
    db: &mut Database<F>,
    before: &Model,
    after: Option<&Model>,
    context: &str,
) -> TestResult<Model> {
    let allowed: Vec<&Model> = std::iter::once(before).chain(after).collect();
    let found = verify_one_of(db, &allowed, context)?;
    allowed
        .get(found)
        .map(|model| (*model).clone())
        .ok_or_else(|| format!("{context}: no such state").into())
}

pub(crate) fn verify_one_of<F: DiskFile>(
    db: &mut Database<F>,
    allowed: &[&Model],
    context: &str,
) -> TestResult<usize> {
    db.check()
        .map_err(|err| format!("{context}: check failed: {err}"))?;
    let data = read_user_data(db)?;
    let history = read_history(db)?;
    let recovered_tx = db.last_tx();
    let found = allowed.iter().position(|model| {
        data == model.data
            && history_matches(&history, &model.history)
            && recovered_tx == model.next_tx_id.saturating_sub(1)
    });
    let Some((index, model)) = found.and_then(|index| Some((index, allowed.get(index)?))) else {
        return Err(format!(
            "{context}: state matches none of the {} allowed states (recovered tx={recovered_tx})",
            allowed.len()
        )
        .into());
    };
    verify_history_queries(db, &history, model).map_err(|err| format!("{context}: {err}"))?;
    Ok(index)
}
