//! Local usage history. The Usage screen will call the blocking scanner on a
//! background thread with explicit paths and limits.
#![allow(dead_code, reason = "the Usage screen is a separate port slice")]

pub mod read;
mod time;

#[cfg(test)]
mod tests;

pub use time::{Day, Timestamp, UtcOffset};

use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Axio,
    ClaudeCode,
    Codex,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceState {
    pub source: Source,
    /// When the source was checked, supplied by the caller.
    pub observed_at: Timestamp,
    pub partial: bool,
}

impl SourceState {
    pub fn age_at(self, now: Timestamp) -> Duration {
        Duration::from_millis((now.unix_millis() - self.observed_at.unix_millis()).max(0) as u64)
    }
}

/// A rolling limit window. A missing field leaves the entire window unknown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quota {
    pub used_percent: f64,
    pub window: Duration,
    pub resets_at: Timestamp,
}

impl Quota {
    pub fn from_fields(
        used_percent: Option<f64>,
        window: Option<Duration>,
        resets_at: Option<Timestamp>,
    ) -> Option<Self> {
        Some(Self {
            used_percent: used_percent.filter(|percent| percent.is_finite() && *percent >= 0.0)?,
            window: window.filter(|window| !window.is_zero())?,
            resets_at: resets_at?,
        })
    }
}

/// Each token belongs to one category. Input excludes cache reads and writes.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    fn add(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_add(other.input),
            output: self.output.saturating_add(other.output),
            cache_read: self.cache_read.saturating_add(other.cache_read),
            cache_write: self.cache_write.saturating_add(other.cache_write),
        }
    }

    fn checked_sub(self, other: Self) -> Option<Self> {
        Some(Self {
            input: self.input.checked_sub(other.input)?,
            output: self.output.checked_sub(other.output)?,
            cache_read: self.cache_read.checked_sub(other.cache_read)?,
            cache_write: self.cache_write.checked_sub(other.cache_write)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cost {
    Reported(f64),
    Estimated(f64),
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub at: Timestamp,
    pub provider: String,
    pub model: Option<String>,
    pub project: Option<String>,
    pub tokens: Tokens,
    pub cost: Cost,
}

impl Record {
    pub fn cost_with(&self, prices: &PriceTable) -> Cost {
        if self.cost != Cost::Unknown {
            return self.cost;
        }
        self.model
            .as_ref()
            .and_then(|model| prices.get(&self.provider)?.get(model))
            .map_or(Cost::Unknown, |rates| rates.estimate(self.tokens))
    }
}

/// USD per million tokens, keyed by provider then model. A missing rate
/// leaves the estimate unknown when that category has tokens.
pub type PriceTable = BTreeMap<String, BTreeMap<String, TokenPrices>>;

#[derive(Clone, Copy, Debug, Default)]
pub struct TokenPrices {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl TokenPrices {
    pub fn estimate(self, tokens: Tokens) -> Cost {
        let mut total = 0.0;
        let mut priced = false;
        for (count, rate) in [
            (tokens.input, self.input),
            (tokens.output, self.output),
            (tokens.cache_read, self.cache_read),
            (tokens.cache_write, self.cache_write),
        ] {
            if count != 0 {
                let Some(rate) = rate.filter(|rate| rate.is_finite() && *rate >= 0.0) else {
                    return Cost::Unknown;
                };
                total += rate * (count as f64 / 1_000_000.0);
                priced = true;
            }
        }
        if priced && total.is_finite() {
            Cost::Estimated(total)
        } else {
            Cost::Unknown
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CostTotals {
    pub reported_usd: Option<f64>,
    pub estimated_usd: Option<f64>,
    pub unknown: usize,
}

impl CostTotals {
    pub fn total_usd(self) -> Option<f64> {
        if self.unknown != 0 {
            return None;
        }
        match (self.reported_usd, self.estimated_usd) {
            (Some(reported), Some(estimated)) => Some(reported + estimated),
            (reported, estimated) => reported.or(estimated),
        }
        .filter(|total| total.is_finite())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Totals {
    pub tokens: Tokens,
    pub cost: CostTotals,
}

impl Totals {
    fn add(&mut self, tokens: Tokens, cost: Cost) {
        self.tokens = self.tokens.add(tokens);
        let (subtotal, usd) = match cost {
            Cost::Reported(usd) => (&mut self.cost.reported_usd, usd),
            Cost::Estimated(usd) => (&mut self.cost.estimated_usd, usd),
            Cost::Unknown => {
                self.cost.unknown += 1;
                return;
            }
        };
        *subtotal = Some(subtotal.unwrap_or_default() + usd);
    }
}

#[derive(Default)]
pub struct Aggregates {
    pub days: BTreeMap<Day, Totals>,
    pub models: BTreeMap<(String, Option<String>), Totals>,
    pub projects: BTreeMap<Option<String>, Totals>,
}

/// The caller supplies the local offset at each instant, including historical
/// DST changes. A fixed-offset zone can return the same offset for every row.
pub fn aggregate(
    records: &[Record],
    offset_at: impl Fn(Timestamp) -> UtcOffset,
    prices: &PriceTable,
) -> Aggregates {
    let mut totals = Aggregates::default();
    for row in records {
        let cost = row.cost_with(prices);
        totals
            .days
            .entry(row.at.day(offset_at(row.at)))
            .or_default()
            .add(row.tokens, cost);
        totals
            .models
            .entry((row.provider.clone(), row.model.clone()))
            .or_default()
            .add(row.tokens, cost);
        totals
            .projects
            .entry(row.project.clone())
            .or_default()
            .add(row.tokens, cost);
    }
    totals
}
