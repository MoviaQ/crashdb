mod scenario;

use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(seed), Some(path)) = (args.next(), args.next()) else {
        return Err("usage: record <seed> <file>".into());
    };
    std::fs::write(path, scenario::record(seed.parse()?)?)?;
    Ok(())
}
