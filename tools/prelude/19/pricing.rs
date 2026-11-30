//! Money as integers: nanodollars per token.
use crate::claude::Usage;
use std::fmt;
use std::ops::{Add, AddAssign};

/// $1 per million tokens is exactly 1,000 nanodollars per token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Price {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64, // 5-minute cache writes cost 1.25 × input
}

pub fn price(model: &str) -> Option<Price> {
    match model {
        "claude-opus-5-5" => Some(Price { input: 4_000, output: 20_000, cache_read: 200, cache_write: 5_000 }),
        "claude-sonnet-5-5" => Some(Price { input: 2_000, output: 10_000, cache_read: 100, cache_write: 2_500 }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Nanodollars(pub u64);

impl Add for Nanodollars {
    type Output = Nanodollars;
    fn add(self, other: Nanodollars) -> Nanodollars {
        Nanodollars(self.0 + other.0)
    }
}

impl AddAssign for Nanodollars {
    fn add_assign(&mut self, other: Nanodollars) {
        self.0 += other.0;
    }
}

impl fmt::Display for Nanodollars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "${:.4}", self.0 as f64 / 1e9) // floats only for display
    }
}

pub fn cost(p: Price, u: &Usage) -> Nanodollars {
    Nanodollars(
        u.input_tokens * p.input
            + u.output_tokens * p.output
            + u.cache_read_input_tokens * p.cache_read
            + u.cache_creation_input_tokens * p.cache_write,
    )
}
