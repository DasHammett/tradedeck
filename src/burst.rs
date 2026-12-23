//! Burst detector: watches the live price and volume of the scanner symbols and reports a
//! "burst" the moment a stock moves much faster than usual, instead of waiting for a ranked
//! scanner list to catch up.
//!
//! A burst needs all of these within the last 60 seconds:
//! - the price rose by at least `move_pct` percent,
//! - and by at least `move_mult` times the stock's own typical 60-second move (when enough
//!   history exists to know it),
//! - the volume traded is at least `vol_mult` times its recent per-minute average (or its
//!   average daily volume / 390 while there is little history),
//! - and the absolute volume and dollar volume are above a floor, so one print cannot trigger it.
//! A symbol cannot fire again for `cooldown` seconds.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BurstParams {
    pub enabled: bool,
    /// Minimum rise in the last 60 s, in percent.
    pub move_pct: f64,
    /// ... and at least this many times the stock's typical 60 s move.
    pub move_mult: f64,
    /// Volume in the last 60 s versus its normal per-minute volume.
    pub vol_mult: f64,
    /// Minimum shares traded in the last 60 s.
    pub min_shares: f64,
    /// Minimum dollars traded in the last 60 s.
    pub min_dollars: f64,
    pub price_min: f64,
    pub price_max: f64,
    /// Ignore stocks whose float is known and larger than this (0 = no limit).
    pub float_max: f64,
    /// Seconds before the same symbol can fire again.
    pub cooldown: f64,
}

impl Default for BurstParams {
    fn default() -> Self {
        Self { enabled: true, move_pct: 1.5, move_mult: 2.5, vol_mult: 3.0, min_shares: 3000.0, min_dollars: 5000.0, price_min: 1.0, price_max: 20.0, float_max: 20_000_000.0, cooldown: 90.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Burst {
    pub symbol: String,
    /// Seconds since the epoch.
    pub t: f64,
    pub price: f64,
    pub move_pct: f64,
    /// Shares traded in the last 60 s.
    pub vol60: f64,
    /// That volume relative to normal.
    pub vol_ratio: f64,
    /// The move relative to the stock's typical 60 s move, when known.
    pub move_ratio: Option<f64>,
}

impl Burst {
    pub fn dollars(&self) -> f64 {
        self.vol60 * self.price
    }
}

/// How long price history is kept per symbol.
const KEEP: f64 = 1800.0;
const WIN: f64 = 60.0;

#[derive(Default)]
pub struct Detector {
    /// (time, last price, cumulative volume) at most one per second.
    series: HashMap<String, VecDeque<(f64, f64, f64)>>,
    fired: HashMap<String, f64>,
}

fn at(dq: &VecDeque<(f64, f64, f64)>, t: f64) -> Option<(f64, f64, f64)> {
    let i = dq.partition_point(|s| s.0 <= t);
    (i > 0).then(|| dq[i - 1])
}

impl Detector {
    pub fn push(&mut self, symbol: &str, t: f64, last: f64, volume: f64) {
        if last <= 0.0 {
            return;
        }
        let dq = self.series.entry(symbol.to_string()).or_default();
        let volume = if volume > 0.0 { volume } else { dq.back().map(|s| s.2).unwrap_or(0.0) };
        match dq.back_mut() {
            // several ticks within a second: keep the newest values under the first one's time
            Some(b) if t - b.0 < 1.0 => *b = (b.0, last, volume),
            _ => dq.push_back((t, last, volume)),
        }
        while dq.front().is_some_and(|f| f.0 < t - KEEP) {
            dq.pop_front();
        }
    }

    /// Drops series that have not been updated for a long time.
    pub fn prune(&mut self, now: f64) {
        self.series.retain(|_, dq| dq.back().is_some_and(|b| now - b.0 < KEEP));
        self.fired.retain(|_, t| now - *t < KEEP);
    }

    pub fn tracked(&self) -> usize {
        self.series.len()
    }

    /// Median absolute 60 s move over the stock's recent history (None until about 3 minutes exist).
    fn typical_move(dq: &VecDeque<(f64, f64, f64)>, t1: f64) -> Option<f64> {
        let mut moves: Vec<f64> = vec![];
        let mut k = 0.0;
        while k < 1500.0 {
            let end = t1 - WIN - k;
            if let (Some(a), Some(b)) = (at(dq, end), at(dq, end - WIN)) {
                if end - b.0 < 2.0 * WIN {
                    moves.push((a.1 - b.1).abs());
                }
            }
            k += 5.0;
        }
        if moves.len() < 24 {
            return None;
        }
        moves.sort_by(|a, b| a.total_cmp(b));
        Some(moves[moves.len() / 2])
    }

    /// Checks one symbol. `avg_volume` is the average daily volume (0 = unknown).
    pub fn check(&mut self, symbol: &str, now: f64, avg_volume: f64, float: Option<f64>, p: &BurstParams) -> Option<Burst> {
        let dq = self.series.get(symbol)?;
        let &(t1, p1, v1) = dq.back()?;
        if now - t1 > 10.0 || p1 < p.price_min || p1 > p.price_max {
            return None;
        }
        if p.float_max > 0.0 && float.is_some_and(|f| f > p.float_max) {
            return None;
        }
        // price and volume 60 s ago (the oldest sample will do if it is at least 45 s old)
        let &(t0, p0, v0) = at(dq, t1 - WIN).as_ref().or_else(|| dq.front().filter(|f| t1 - f.0 >= 45.0))?;
        let mv = (p1 / p0 - 1.0) * 100.0;
        if mv < p.move_pct {
            return None;
        }
        let span = (t1 - t0).max(1.0);
        let vol60 = (v1 - v0).max(0.0) * WIN / span;
        if vol60 < p.min_shares || vol60 * p1 < p.min_dollars {
            return None;
        }
        let move_ratio = Self::typical_move(dq, t1).map(|ty| (p1 - p0) / ty.max(p1 * 0.001));
        if move_ratio.is_some_and(|r| r < p.move_mult) {
            return None;
        }
        // normal per-minute volume: the stock's own recent minutes, else average daily volume / 390
        let own = at(dq, t1 - 660.0).or_else(|| dq.front().copied()).filter(|b| t1 - WIN - b.0 >= 180.0).map(|b| {
            let mid = at(dq, t1 - WIN).map(|m| m.2).unwrap_or(b.2);
            (mid - b.2).max(0.0) / (t1 - WIN - b.0) * 60.0
        });
        let baseline = own.unwrap_or(if avg_volume > 0.0 { avg_volume / 390.0 } else { 0.0 }).max(1.0);
        let vol_ratio = vol60 / baseline;
        if vol_ratio < p.vol_mult {
            return None;
        }
        if self.fired.get(symbol).is_some_and(|&f| now - f < p.cooldown) {
            return None;
        }
        self.fired.insert(symbol.to_string(), now);
        Some(Burst { symbol: symbol.to_string(), t: now, price: p1, move_pct: mv, vol60, vol_ratio, move_ratio })
    }
}

pub fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 quiet minutes (1,000 shares per minute, price jittering by a tenth of a cent),
    /// then 60 s in which price rises by `rise` and `vol_per_s` shares trade per second.
    fn feed(det: &mut Detector, sym: &str, base: f64, rise: f64, vol_per_s: f64, wobble: f64) -> f64 {
        let mut vol = 0.0;
        for t in 0..600 {
            vol += 1000.0 / 60.0;
            let jitter = if wobble > 0.0 { wobble * (t as f64 * std::f64::consts::PI / 60.0).sin() } else if t % 2 == 0 { 0.001 } else { -0.001 };
            det.push(sym, t as f64, base + jitter, vol);
        }
        for k in 1..=60 {
            vol += vol_per_s;
            det.push(sym, 600.0 + k as f64, base + rise * k as f64 / 60.0, vol);
        }
        660.0
    }

    #[test]
    fn a_fast_move_on_heavy_volume_fires_once() {
        let mut d = Detector::default();
        let now = feed(&mut d, "AAA", 2.0, 0.06, 500.0, 0.0);
        let b = d.check("AAA", now, 390_000.0, Some(5e6), &BurstParams::default()).expect("burst");
        assert!(b.move_pct > 2.9 && b.move_pct < 3.1);
        assert!(b.vol_ratio > 20.0);
        assert!(b.move_ratio.unwrap() > 10.0);
        assert!(d.check("AAA", now + 1.0, 390_000.0, Some(5e6), &BurstParams::default()).is_none()); // cooldown
    }

    #[test]
    fn no_burst_without_volume_or_in_the_wrong_price_range_or_with_a_big_float() {
        let p = BurstParams::default();
        let mut d = Detector::default();
        let now = feed(&mut d, "QUIET", 2.0, 0.06, 20.0, 0.0);
        assert!(d.check("QUIET", now, 390_000.0, None, &p).is_none());
        let mut d = Detector::default();
        let now = feed(&mut d, "HIGH", 25.0, 0.8, 500.0, 0.0);
        assert!(d.check("HIGH", now, 390_000.0, None, &p).is_none());
        let mut d = Detector::default();
        let now = feed(&mut d, "BIG", 2.0, 0.06, 500.0, 0.0);
        assert!(d.check("BIG", now, 390_000.0, Some(200e6), &p).is_none());
        assert!(d.check("BIG", now, 390_000.0, None, &p).is_some());
    }

    #[test]
    fn a_move_that_is_normal_for_a_volatile_stock_does_not_fire() {
        let mut d = Detector::default();
        // swings of about 5 cents every minute: a 6 cent rise is ordinary
        let now = feed(&mut d, "WILD", 2.0, 0.06, 500.0, 0.05);
        assert!(d.check("WILD", now, 390_000.0, None, &BurstParams::default()).is_none());
    }

    #[test]
    fn ticks_arriving_faster_than_once_a_second_still_build_a_history() {
        let mut d = Detector::default();
        for k in 0..=240 {
            let t = 1000.0 + k as f64 * 0.25; // four ticks a second for a minute
            d.push("FAST", t, 2.0 + 0.06 * k as f64 / 240.0, 100_000.0 + 100.0 * k as f64);
        }
        assert!(d.series["FAST"].len() <= 62);
        let b = d.check("FAST", 1060.0, 390_000.0, None, &BurstParams::default()).expect("burst");
        assert!(b.move_pct > 2.5);
    }

    #[test]
    fn a_new_symbol_can_fire_from_the_daily_average_volume() {
        let mut d = Detector::default();
        for k in 0..=60 {
            d.push("NEW", 1000.0 + k as f64, 2.0 + 0.06 * k as f64 / 60.0, 100_000.0 + 400.0 * k as f64);
        }
        // 24,000 shares in a minute against 390,000 / 390 = 1,000 per minute
        let b = d.check("NEW", 1060.0, 390_000.0, None, &BurstParams::default()).expect("burst");
        assert!(b.move_ratio.is_none());
        assert!((b.vol_ratio - 24.0).abs() < 1.0);
    }
}
