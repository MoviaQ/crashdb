use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub struct Spread {
    pub min: f64,
    pub median: f64,
    pub max: f64,
}

impl Spread {
    pub fn of(samples: &[f64]) -> Option<Self> {
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        let low = sorted.get(sorted.len().checked_sub(1)? / 2)?;
        let high = sorted.get(sorted.len() / 2)?;
        Some(Self {
            min: *sorted.first()?,
            median: f64::midpoint(*low, *high),
            max: *sorted.last()?,
        })
    }
}

pub fn percentile(samples: &[Duration], percent: usize) -> Option<Duration> {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = sorted.len().checked_mul(percent)?.div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}
