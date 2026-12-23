//! Order book kept from TWS depth updates (pure logic, unit-tested).

#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    pub price: f64,
    pub size: f64,
    /// Exchange code for smart depth, market maker id otherwise.
    pub exch: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Insert,
    Update,
    Delete,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Book {
    pub bids: Vec<Level>, // best first
    pub asks: Vec<Level>, // best first
}

impl Book {
    pub fn apply(&mut self, bid_side: bool, op: Op, position: usize, level: Level) {
        let side = if bid_side { &mut self.bids } else { &mut self.asks };
        match op {
            Op::Insert => {
                let at = position.min(side.len());
                side.insert(at, level);
            }
            Op::Update => {
                if position < side.len() {
                    side[position] = level;
                } else {
                    side.push(level);
                }
            }
            Op::Delete => {
                if position < side.len() {
                    side.remove(position);
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.bids.clear();
        self.asks.clear();
    }

    /// (bid - ask) / (bid + ask) over the best `levels` price levels (sizes summed per level).
    /// Positive means more size on the bid. None when the book is empty.
    pub fn imbalance(&self, levels: usize) -> Option<f64> {
        let b = top_size(&self.bids, levels);
        let a = top_size(&self.asks, levels);
        if b + a <= 0.0 {
            None
        } else {
            Some((b - a) / (b + a))
        }
    }
}

/// Label for rows that come from the quote, not from a depth subscription.
#[allow(dead_code)]
pub const NBBO: &str = "NBBO";

impl Book {
    /// Adds one row per exchange from its own top-of-book quote, for exchanges that have no row
    /// in the depth stream. Rows keep the best-first order of each side.
    pub fn with_top_quotes(&self, quotes: &[(String, f64, f64, f64, f64)]) -> Book {
        let mut out = self.clone();
        for (exch, bid, bid_size, ask, ask_size) in quotes {
            let present = |side: &[Level]| side.iter().any(|l| &l.exch == exch);
            if *bid > 0.0 && *bid_size > 0.0 && !present(&out.bids) {
                let at = out.bids.iter().position(|l| l.price < *bid - 1e-6).unwrap_or(out.bids.len());
                out.bids.insert(at, Level { price: *bid, size: *bid_size, exch: exch.clone() });
            }
            if *ask > 0.0 && *ask_size > 0.0 && !present(&out.asks) {
                let at = out.asks.iter().position(|l| l.price > *ask + 1e-6).unwrap_or(out.asks.len());
                out.asks.insert(at, Level { price: *ask, size: *ask_size, exch: exch.clone() });
            }
        }
        out
    }

    /// Adds, on each side, a row for whatever the consolidated quote (NBBO) shows that the
    /// depth rows do not explain: the size at the best price that no depth row accounts for.
    /// This covers exchanges the account has no depth subscription for (TWS shows them, the
    /// depth stream does not). The synthetic row carries the label `NBBO`: its exchange is unknown.
    #[allow(dead_code)]
    pub fn with_nbbo(&self, bid: f64, bid_size: f64, ask: f64, ask_size: f64) -> Book {
        let mut out = self.clone();
        let eq = |a: f64, b: f64| (a - b).abs() < 1e-6;
        if bid > 0.0 && bid_size > 0.0 && out.bids.first().map(|l| l.price <= bid + 1e-6).unwrap_or(true) {
            let known: f64 = out.bids.iter().filter(|l| eq(l.price, bid)).map(|l| l.size).sum();
            if bid_size - known > 0.5 {
                let at = out.bids.iter().position(|l| l.price < bid - 1e-6).unwrap_or(out.bids.len());
                out.bids.insert(at, Level { price: bid, size: bid_size - known, exch: NBBO.into() });
            }
        }
        if ask > 0.0 && ask_size > 0.0 && out.asks.first().map(|l| l.price >= ask - 1e-6).unwrap_or(true) {
            let known: f64 = out.asks.iter().filter(|l| eq(l.price, ask)).map(|l| l.size).sum();
            if ask_size - known > 0.5 {
                let at = out.asks.iter().position(|l| l.price > ask + 1e-6).unwrap_or(out.asks.len());
                out.asks.insert(at, Level { price: ask, size: ask_size - known, exch: NBBO.into() });
            }
        }
        out
    }
}

fn top_size(side: &[Level], levels: usize) -> f64 {
    let mut seen: Vec<f64> = vec![];
    let mut sum = 0.0;
    for l in side {
        if !seen.contains(&l.price) {
            if seen.len() == levels {
                break;
            }
            seen.push(l.price);
        }
        sum += l.size;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lv(p: f64, s: f64) -> Level {
        Level { price: p, size: s, exch: "X".into() }
    }

    #[test]
    fn insert_update_delete() {
        let mut b = Book::default();
        b.apply(true, Op::Insert, 0, lv(5.69, 100.0));
        b.apply(true, Op::Insert, 1, lv(5.68, 200.0));
        b.apply(true, Op::Insert, 0, lv(5.70, 50.0));
        assert_eq!(b.bids.iter().map(|l| l.price).collect::<Vec<_>>(), vec![5.70, 5.69, 5.68]);
        b.apply(true, Op::Update, 1, lv(5.69, 999.0));
        assert_eq!(b.bids[1].size, 999.0);
        b.apply(true, Op::Delete, 0, lv(0.0, 0.0));
        assert_eq!(b.bids.len(), 2);
        assert_eq!(b.bids[0].price, 5.69);
        b.apply(true, Op::Delete, 9, lv(0.0, 0.0)); // out of range: ignored
        assert_eq!(b.bids.len(), 2);
    }

    #[test]
    fn top_quotes_fill_in_missing_exchanges_in_price_order() {
        let mut b = Book::default();
        b.apply(true, Op::Insert, 0, lv(0.8489, 100.0));
        b.apply(true, Op::Insert, 1, lv(0.8430, 600.0));
        b.apply(false, Op::Insert, 0, lv(0.8700, 100.0));
        let q = vec![("ARCA".to_string(), 0.8526, 100.0, 0.8550, 800.0), ("NASDAQ".to_string(), 0.8520, 500.0, 0.8602, 1000.0)];
        let n = b.with_top_quotes(&q);
        let names: Vec<_> = n.bids.iter().map(|l| l.exch.as_str()).collect();
        assert_eq!(names, vec!["ARCA", "NASDAQ", "X", "X"]);
        assert_eq!(n.asks[0].exch, "ARCA");
        assert_eq!(n.asks[1].exch, "NASDAQ");
        assert_eq!(n.asks[2].price, 0.8700);
        // an exchange already present in the depth stream is not duplicated
        let again = n.with_top_quotes(&q);
        assert_eq!(again.bids.len(), n.bids.len());
    }

    #[test]
    fn nbbo_row_added_when_depth_lacks_the_best_price() {
        let mut b = Book::default();
        b.apply(true, Op::Insert, 0, lv(0.8690, 200.0));
        b.apply(false, Op::Insert, 0, lv(0.8800, 200.0));
        let n = b.with_nbbo(0.8748, 23_200.0, 0.8752, 1_400.0);
        assert_eq!(n.bids[0].exch, "NBBO");
        assert_eq!(n.bids[0].price, 0.8748);
        assert_eq!(n.bids[0].size, 23_200.0);
        assert_eq!(n.bids.len(), 2);
        assert_eq!(n.asks[0].price, 0.8752);
    }

    #[test]
    fn nbbo_row_only_covers_the_unexplained_size() {
        let mut b = Book::default();
        b.apply(true, Op::Insert, 0, lv(5.69, 1200.0));
        let n = b.with_nbbo(5.69, 1700.0, 0.0, 0.0);
        assert_eq!(n.bids.len(), 2);
        assert_eq!(n.bids[1].size, 500.0);
        // fully explained: nothing added
        let n = b.with_nbbo(5.69, 1200.0, 0.0, 0.0);
        assert_eq!(n.bids.len(), 1);
    }

    #[test]
    fn nbbo_ignored_when_depth_already_has_better_prices() {
        let mut b = Book::default();
        b.apply(true, Op::Insert, 0, lv(5.70, 100.0)); // depth is ahead of a stale quote
        let n = b.with_nbbo(5.69, 900.0, 0.0, 0.0);
        assert_eq!(n.bids.len(), 1);
    }

    #[test]
    fn imbalance_sums_levels() {
        let mut b = Book::default();
        b.apply(true, Op::Insert, 0, lv(5.69, 300.0));
        b.apply(true, Op::Insert, 1, lv(5.69, 100.0)); // same level, other exchange
        b.apply(false, Op::Insert, 0, lv(5.71, 100.0));
        let i = b.imbalance(5).unwrap();
        assert!((i - 0.6).abs() < 1e-9); // (400-100)/(500)
        assert!(Book::default().imbalance(5).is_none());
    }
}
