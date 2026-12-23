//! Stock scanner state: merges several IBKR scans into one ranked list.
//!
//! Each scan code returns its own ranked list (rank + contract only). Here they are merged into one
//! record per symbol, scored by how high it ranks in each scan, weighted per scan (weights live in
//! the config file and are meant to be tuned). Price, change and volume come from a separate quote feed.

use std::collections::{HashMap, VecDeque};

/// The IBKR scan codes Tradedeck subscribes to. Verify against `reqScannerParameters` if IBKR changes them.
pub const KINDS: [Kind; 5] = [
    Kind { code: "TOP_PERC_GAIN", tag: "GAIN" },
    Kind { code: "SCAN_stVolumeVsAvg3min_DESC", tag: "VOL3" },
    Kind { code: "HOT_BY_VOLUME", tag: "HOT" },
    Kind { code: "HIGH_OPEN_GAP", tag: "GAP" },
    Kind { code: "HALTED", tag: "HALT" },
];

#[derive(Clone, Copy, Debug)]
pub struct Kind {
    pub code: &'static str,
    pub tag: &'static str,
}

/// One row of one scan, as received.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanRow {
    pub rank: i32,
    pub conid: i32,
    pub symbol: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScanQuote {
    pub last: f64,
    pub close: f64,
    pub volume: f64,
    /// IBKR's average daily volume (same unit as `volume`).
    pub avg_volume: f64,
    /// Shares IBKR can lend for shorting (generic tick 236), when known.
    pub shortable: f64,
    pub shortable_known: bool,
}

impl ScanQuote {
    /// Today's volume relative to the average daily volume.
    pub fn rvol(&self) -> Option<f64> {
        (self.volume > 0.0 && self.avg_volume > 0.0).then(|| self.volume / self.avg_volume)
    }

    /// Change versus the previous close, in percent.
    pub fn chg(&self) -> Option<f64> {
        (self.last > 0.0 && self.close > 0.0).then(|| (self.last / self.close - 1.0) * 100.0)
    }
}

#[derive(Clone, Debug)]
pub struct Merged {
    pub conid: i32,
    pub symbol: String,
    pub score: f64,
    /// Indexes into `KINDS` of the scans this symbol is in.
    pub scans: Vec<usize>,
    pub quote: ScanQuote,
    /// Shares traded per minute over the last minute or two (None until about 20 s of data).
    pub vol_rate: Option<f64>,
    /// That rate relative to this stock's normal per-minute volume (average daily volume / 390).
    pub rate_rel: Option<f64>,
}

/// How the merged list is turned into the short list that is shown.
#[derive(Clone, Debug)]
pub struct Tuning {
    /// Weight of the volume-per-minute term in the final score (a scan's first place is worth its weight).
    pub vol_weight: f32,
    /// Rows whose dollar volume per minute is known and lower than this are dropped.
    pub min_dollar_per_min: f64,
    /// Rows that were shown last time get a small bonus so the list does not flicker.
    pub sticky: Vec<String>,
}

impl Default for Tuning {
    fn default() -> Self {
        Self { vol_weight: 2.0, min_dollar_per_min: 5000.0, sticky: vec![] }
    }
}

/// Window the volume rate is measured over.
const RATE_WINDOW: f64 = 90.0;
/// Shortest span of data a rate is trusted over.
const RATE_MIN_SPAN: f64 = 20.0;
const STICKY_BONUS: f64 = 1.12;

#[derive(Default)]
pub struct Scanner {
    lists: [Vec<ScanRow>; 5],
    quotes: HashMap<String, ScanQuote>,
    /// Recent (time, cumulative volume) samples per symbol, for the volume rate.
    samples: HashMap<String, VecDeque<(f64, f64)>>,
    /// When each symbol first showed up in any scan, and in which one.
    seen: HashMap<String, (f64, usize)>,
    /// True once any scan has answered.
    pub received: bool,
}

impl Scanner {
    /// Stores a scan's new list. Returns the symbols that no scan had listed before: (symbol, rank).
    pub fn set_scan(&mut self, kind: usize, rows: Vec<ScanRow>) -> Vec<(String, i32)> {
        let mut fresh = vec![];
        if kind < self.lists.len() {
            let now = now_secs();
            for r in &rows {
                if !self.seen.contains_key(&r.symbol) {
                    self.seen.insert(r.symbol.clone(), (now, kind));
                    fresh.push((r.symbol.clone(), r.rank));
                }
            }
            self.lists[kind] = rows;
            self.received = true;
        }
        fresh
    }

    /// Seconds since the epoch at which the symbol first appeared in a scan.
    pub fn first_seen(&self, symbol: &str) -> Option<f64> {
        self.seen.get(symbol).map(|s| s.0)
    }

    pub fn quote(&self, symbol: &str) -> Option<ScanQuote> {
        self.quotes.get(symbol).copied()
    }

    pub fn set_quote(&mut self, symbol: &str, q: ScanQuote) {
        self.set_quote_at(symbol, q, now_secs());
    }

    pub fn set_quote_at(&mut self, symbol: &str, q: ScanQuote, now: f64) {
        let e = self.quotes.entry(symbol.to_string()).or_default();
        if q.last > 0.0 {
            e.last = q.last;
        }
        if q.close > 0.0 {
            e.close = q.close;
        }
        if q.volume > 0.0 {
            e.volume = q.volume;
        }
        if q.avg_volume > 0.0 {
            e.avg_volume = q.avg_volume;
        }
        if q.shortable_known {
            e.shortable = q.shortable;
            e.shortable_known = true;
        }
        let vol = e.volume;
        if vol > 0.0 {
            let dq = self.samples.entry(symbol.to_string()).or_default();
            if dq.back().is_none_or(|&(t, v)| now - t >= 1.0 || v != vol) {
                dq.push_back((now, vol));
            }
            // keep one sample older than the window as the baseline
            while dq.len() > 2 && dq[1].0 <= now - RATE_WINDOW {
                dq.pop_front();
            }
        }
    }

    /// Shares per minute at `now`, from the samples. None when there is not enough history yet.
    fn rate(&self, symbol: &str, now: f64) -> Option<f64> {
        let dq = self.samples.get(symbol)?;
        let &(t1, v1) = dq.back()?;
        let &(t0, v0) = dq.front()?;
        let (t0, v0) = if t0 <= now - RATE_WINDOW || now - t0 >= RATE_MIN_SPAN { (t0, v0) } else { return None };
        let span = (now - t0).max(RATE_MIN_SPAN);
        let _ = t1;
        Some(((v1 - v0).max(0.0)) / span * 60.0)
    }

    /// How many rows each scan currently lists.
    pub fn counts(&self) -> [usize; 5] {
        std::array::from_fn(|k| self.lists[k].len())
    }

    /// One record per contract id, best score first. A scan's rank r of n rows is worth
    /// `weight * (1 - (r - 1) / n)`, so a first place counts full and the last place almost nothing.
    /// A volume-per-minute term is added on top, rows that trade too little are dropped, and rows
    /// that were already shown get a small bonus.
    pub fn merged(&self, weights: &[f32; 5], tuning: &Tuning) -> Vec<Merged> {
        self.merged_at(weights, tuning, now_secs())
    }

    pub fn merged_at(&self, weights: &[f32; 5], tuning: &Tuning, now: f64) -> Vec<Merged> {
        let mut by_id: HashMap<i32, Merged> = HashMap::new();
        for (k, list) in self.lists.iter().enumerate() {
            let n = list.len().max(1) as f64;
            for row in list {
                let pts = weights[k] as f64 * (1.0 - (row.rank.max(1) - 1) as f64 / n).max(0.0);
                let m = by_id.entry(row.conid).or_insert_with(|| Merged {
                    conid: row.conid,
                    symbol: row.symbol.clone(),
                    score: 0.0,
                    scans: vec![],
                    quote: self.quotes.get(&row.symbol).copied().unwrap_or_default(),
                    vol_rate: None,
                    rate_rel: None,
                });
                m.score += pts;
                if !m.scans.contains(&k) {
                    m.scans.push(k);
                }
            }
        }
        let mut v: Vec<Merged> = by_id.into_values().collect();
        for m in &mut v {
            m.vol_rate = self.rate(&m.symbol, now);
            m.rate_rel = m.vol_rate.zip((m.quote.avg_volume > 0.0).then_some(m.quote.avg_volume / 390.0)).map(|(r, norm)| r / norm);
            if let Some(rel) = m.rate_rel {
                // 1x normal = 0, 20x normal = full
                m.score += tuning.vol_weight as f64 * ((1.0 + rel).ln() / 21.0_f64.ln()).clamp(0.0, 1.0);
            }
            if tuning.sticky.contains(&m.symbol) {
                m.score *= STICKY_BONUS;
            }
        }
        v.retain(|m| match (m.vol_rate, m.quote.last) {
            (Some(r), last) if last > 0.0 => r * last >= tuning.min_dollar_per_min,
            _ => true,
        });
        v.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.symbol.cmp(&b.symbol)));
        v
    }
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(items: &[(&str, i32)]) -> Vec<ScanRow> {
        items.iter().enumerate().map(|(i, (s, id))| ScanRow { rank: i as i32 + 1, conid: *id, symbol: s.to_string() }).collect()
    }

    #[test]
    fn one_record_per_contract_across_scans() {
        let mut s = Scanner::default();
        s.set_scan(0, rows(&[("AAA", 1), ("BBB", 2)]));
        s.set_scan(2, rows(&[("BBB", 2), ("CCC", 3)]));
        let m = s.merged_at(&[1.0; 5], &Tuning::default(), 1000.0);
        assert_eq!(m.len(), 3);
        let b = m.iter().find(|x| x.symbol == "BBB").unwrap();
        assert_eq!(b.scans, vec![0, 2]);
        assert_eq!(m[0].symbol, "BBB"); // in two scans -> best score
    }

    #[test]
    fn weights_change_the_order() {
        let mut s = Scanner::default();
        s.set_scan(0, rows(&[("AAA", 1)]));
        s.set_scan(4, rows(&[("HLT", 9)]));
        assert_eq!(s.merged_at(&[1.0, 1.0, 1.0, 1.0, 0.1], &Tuning::default(), 1000.0)[0].symbol, "AAA");
        assert_eq!(s.merged_at(&[0.1, 1.0, 1.0, 1.0, 1.0], &Tuning::default(), 1000.0)[0].symbol, "HLT");
    }

    #[test]
    fn rescan_replaces_the_old_list_and_quotes_merge() {
        let mut s = Scanner::default();
        s.set_scan(0, rows(&[("AAA", 1)]));
        s.set_scan(0, rows(&[("ZZZ", 5)]));
        s.set_quote("ZZZ", ScanQuote { last: 1.1, close: 1.0, volume: 0.0, avg_volume: 0.0, shortable: 0.0, shortable_known: false });
        s.set_quote("ZZZ", ScanQuote { last: 0.0, close: 0.0, volume: 500.0, avg_volume: 250.0, shortable: 0.0, shortable_known: false });
        let m = s.merged_at(&[1.0; 5], &Tuning::default(), 1000.0);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].quote.volume, 500.0);
        assert_eq!(m[0].quote.rvol(), Some(2.0));
        assert!((m[0].quote.chg().unwrap() - 10.0).abs() < 1e-9);
    }

    fn q(last: f64, volume: f64, avg: f64) -> ScanQuote {
        ScanQuote { last, close: last, volume, avg_volume: avg, shortable: 0.0, shortable_known: false }
    }

    #[test]
    fn volume_rate_is_measured_over_the_window() {
        let mut s = Scanner::default();
        s.set_scan(0, rows(&[("AAA", 1)]));
        s.set_quote_at("AAA", q(2.0, 100_000.0, 390_000.0), 0.0);
        assert!(s.merged_at(&[1.0; 5], &Tuning::default(), 5.0)[0].vol_rate.is_none()); // too little history
        s.set_quote_at("AAA", q(2.0, 130_000.0, 390_000.0), 30.0);
        let m = &s.merged_at(&[1.0; 5], &Tuning::default(), 30.0)[0];
        assert!((m.vol_rate.unwrap() - 60_000.0).abs() < 1.0); // 30k in 30 s
        assert!((m.rate_rel.unwrap() - 60.0).abs() < 0.1); // normal is 1000 per minute
    }

    #[test]
    fn busy_stock_beats_better_ranked_quiet_one_and_thin_ones_drop() {
        let mut s = Scanner::default();
        s.set_scan(0, rows(&[("QUIET", 1), ("BUSY", 2), ("THIN", 3)]));
        for (sym, last, v0, v1) in [("QUIET", 2.0, 100_000.0, 100_600.0), ("BUSY", 2.0, 100_000.0, 190_000.0), ("THIN", 0.5, 1000.0, 1010.0)] {
            s.set_quote_at(sym, q(last, v0, 390_000.0), 0.0);
            s.set_quote_at(sym, q(last, v1, 390_000.0), 60.0);
        }
        let m = s.merged_at(&[1.0; 5], &Tuning::default(), 60.0);
        let names: Vec<&str> = m.iter().map(|x| x.symbol.as_str()).collect();
        assert_eq!(names, vec!["BUSY"]); // QUIET: $1,200 per minute, THIN: $5: both under the $5,000 gate
        let m = s.merged_at(&[1.0; 5], &Tuning { min_dollar_per_min: 0.0, ..Tuning::default() }, 60.0);
        assert_eq!(m[0].symbol, "BUSY");
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn rows_without_a_rate_yet_are_kept_and_sticky_rows_get_a_bonus() {
        let mut s = Scanner::default();
        s.set_scan(0, rows(&[("AAA", 1), ("BBB", 2), ("C3", 3), ("C4", 4), ("C5", 5), ("C6", 6), ("C7", 7), ("C8", 8), ("C9", 9), ("C10", 10)]));
        let m = s.merged_at(&[1.0; 5], &Tuning::default(), 0.0);
        assert_eq!(m.len(), 10);
        assert_eq!(m[0].symbol, "AAA");
        let t = Tuning { sticky: vec!["BBB".into()], ..Tuning::default() };
        assert_eq!(s.merged_at(&[1.0; 5], &t, 0.0)[0].symbol, "BBB");
    }
}
