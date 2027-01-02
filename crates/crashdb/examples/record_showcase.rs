use std::error::Error;

use crashdb::db::{Condition, Database, DbError, Options, Transaction};
use crashdb::events::EventLog;
use crashdb::format::Settings;
use crashdb::sim::{Fault, SimDisk};

fn product_record(name: &str, aisle: &str, price_cents: u32, status: &str) -> String {
    format!(
        "{name} | price=${}.{:02} | aisle={aisle} | status={status} | notes=warehouse-north-verified-catalog-entry-ready-for-fulfillment-and-audit-trail",
        price_cents / 100,
        price_cents % 100
    )
}

fn record_showcase(seed: u64) -> Result<String, DbError> {
    let log = EventLog::new();
    let options = Options {
        cache_frames: 4,
        checkpoint_bytes: 2_000,
        events: Some(log.clone()),
    };
    let disk = SimDisk::new(seed);
    let mut db = Database::create_with(&disk, Settings::default(), options.clone())?;

    let batches = [
        ("Load catalog: coffee & tea", "beverages", 1_u32..=8),
        ("Load catalog: bakery", "bakery", 9_u32..=16),
        ("Load catalog: pantry", "pantry", 17_u32..=24),
        ("Load catalog: spices", "spices", 25_u32..=32),
        ("Load catalog: seasonal", "seasonal", 33_u32..=40),
    ];

    for (goal, aisle, range) in batches {
        let mut tx = Transaction::new(goal);
        for id in range {
            let key = format!("item/{id:02}");
            let price = 1_200_u32.saturating_add(id.saturating_mul(125));
            let value = product_record(&format!("Product #{id:02}"), aisle, price, "active");
            tx.put(key, value);
        }
        let _tx_id = db.commit(&tx)?;
    }

    let original_item_01 = product_record("Product #01", "beverages", 1_325, "active");
    let discounted_item_01 = product_record("Product #01", "beverages", 1_125, "winter-sale");

    let mut discount = Transaction::new("Apply 15% winter discount to item/01");
    discount.put_if(
        "item/01",
        discounted_item_01,
        Condition::Value(original_item_01.as_bytes().to_vec()),
    );
    let _tx_id = db.commit(&discount)?;

    let mut stale_retry = Transaction::new("Retry winter discount with stale price");
    stale_retry.put_if(
        "item/01",
        product_record("Product #01", "beverages", 950, "double-discount"),
        Condition::Value(original_item_01.as_bytes().to_vec()),
    );
    match db.commit(&stale_retry) {
        Err(DbError::ConditionFailed { .. }) => {}
        Ok(_) => return Err(DbError::ReadOnly),
        Err(err) => return Err(err),
    }

    let mut remove = Transaction::new("Remove discontinued item/07");
    remove.delete("item/07");
    let _tx_id = db.commit(&remove)?;

    let cut = disk.operations()?.saturating_add(1);
    disk.inject(cut, Fault::Crash)?;

    let mut interrupted = Transaction::new("Flash sale on item/02 (interrupted by power loss)");
    interrupted.put(
        "item/02",
        product_record("Product #02", "beverages", 899, "flash-sale"),
    );
    match db.commit(&interrupted) {
        Err(_) if disk.is_crashed()? => {}
        Ok(_) => return Err(DbError::ReadOnly),
        Err(err) => return Err(err),
    }

    log.crash();
    drop(db);
    let disk = disk.restart()?;
    Database::open_with(&disk, options)?.close()?;
    Ok(log.to_jsonl())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        return Err("usage: record_showcase <file> [seed]".into());
    };
    let seed = match args.next() {
        Some(raw) => raw.parse()?,
        None => 2027,
    };
    std::fs::write(path, record_showcase(seed)?)?;
    Ok(())
}
