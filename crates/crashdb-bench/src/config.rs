use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub dir: PathBuf,
    pub keys: u64,
    pub reads: u64,
    pub commits: u64,
    pub threads: Vec<u64>,
    pub repetitions: u32,
}

impl Config {
    pub fn full(dir: PathBuf) -> Self {
        Self {
            dir,
            keys: 100_000,
            reads: 100_000,
            commits: 1000,
            threads: vec![1, 8, 50],
            repetitions: 5,
        }
    }

    pub fn quick(dir: PathBuf) -> Self {
        Self {
            keys: 2000,
            reads: 2000,
            commits: 100,
            repetitions: 2,
            ..Self::full(dir)
        }
    }
}
