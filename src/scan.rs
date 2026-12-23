//! Stock scanner state: merges several IBKR scans into one ranked list.
//!
//! Each scan code returns its own ranked list (rank + contract only). Here they are merged into one
//! record per symbol, scored by how high it ranks in each scan, weighted per scan (weights live in
//! the config file and are meant to be tuned). Price, change and volume come from a separate quote feed.

use std::collections::HashMap;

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
}

#[derive(Default)]
pub struct Scanner {
    lists: [Vec<ScanRow>; 5],
    quotes: HashMap<String, ScanQuote>,
    /// True once any scan has answered.
    pub received: bool,
}

impl Scanner {
    pub fn set_scan(&mut self, kind: usize, rows: Vec<ScanRow>) {
        if kind < self.lists.len() {
            self.lists[kind] = rows;
            self.received = true;
        }
    }

    pub fn set_quote(&mut self, symbol: &str, q: ScanQuote) {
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
    }

    /// How many rows each scan currently lists.
    pub fn counts(&self) -> [usize; 5] {
        std::array::from_fn(|k| self.lists[k].len())
    }

    /// One record per contract id, best score first. A scan's rank r of n rows is worth
    /// `weight * (1 - (r - 1) / n)`, so a first place counts full and the last place almost nothing.
    pub fn merged(&self, weights: &[f32; 5]) -> Vec<Merged> {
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
                });
                m.score += pts;
                if !m.scans.contains(&k) {
                    m.scans.push(k);
                }
            }
        }
        let mut v: Vec<Merged> = by_id.into_values().collect();
        v.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.symbol.cmp(&b.symbol)));
        v
    }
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
        let m = s.merged(&[1.0; 5]);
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
        assert_eq!(s.merged(&[1.0, 1.0, 1.0, 1.0, 0.1])[0].symbol, "AAA");
        assert_eq!(s.merged(&[0.1, 1.0, 1.0, 1.0, 1.0])[0].symbol, "HLT");
    }

    #[test]
    fn rescan_replaces_the_old_list_and_quotes_merge() {
        let mut s = Scanner::default();
        s.set_scan(0, rows(&[("AAA", 1)]));
        s.set_scan(0, rows(&[("ZZZ", 5)]));
        s.set_quote("ZZZ", ScanQuote { last: 1.1, close: 1.0, volume: 0.0, avg_volume: 0.0, shortable: 0.0, shortable_known: false });
        s.set_quote("ZZZ", ScanQuote { last: 0.0, close: 0.0, volume: 500.0, avg_volume: 250.0, shortable: 0.0, shortable_known: false });
        let m = s.merged(&[1.0; 5]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].quote.volume, 500.0);
        assert_eq!(m[0].quote.rvol(), Some(2.0));
        assert!((m[0].quote.chg().unwrap() - 10.0).abs() < 1e-9);
    }
}
