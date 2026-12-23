//! Live market state for the selected symbol: candles per timeframe, tape, quote, book.
//! Pure logic, unit-tested; the broker thread only feeds it.

use crate::book::Book;
use crate::model::Candle;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Tf {
    S10,
    M1,
    M5,
    M15,
    H1,
    D1,
}

impl Tf {
    pub const ALL: [Tf; 6] = [Tf::S10, Tf::M1, Tf::M5, Tf::M15, Tf::H1, Tf::D1];
    pub fn secs(self) -> u64 {
        match self {
            Tf::S10 => 10,
            Tf::M1 => 60,
            Tf::M5 => 300,
            Tf::M15 => 900,
            Tf::H1 => 3600,
            Tf::D1 => 86_400,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Tf::S10 => "10s",
            Tf::M1 => "1m",
            Tf::M5 => "5m",
            Tf::M15 => "15m",
            Tf::H1 => "1h",
            Tf::D1 => "1D",
        }
    }
    /// How many candles to keep and show.
    pub fn visible(self) -> usize {
        match self {
            Tf::S10 => 120,
            Tf::M1 => 90,
            Tf::M5 => 60,
            Tf::M15 => 80,
            Tf::H1 => 80,
            Tf::D1 => 60,
        }
    }
    /// How far back the history download reaches, in seconds.
    pub fn window(self) -> u64 {
        match self {
            Tf::S10 => 3600,
            Tf::M1 => 86_400,
            Tf::M5 => 3 * 86_400,
            Tf::M15 => 5 * 86_400,
            Tf::H1 => 14 * 86_400,
            Tf::D1 => 90 * 86_400,
        }
    }
    fn idx(self) -> usize {
        Tf::ALL.iter().position(|t| *t == self).unwrap()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Quote {
    pub bid: f64,
    pub ask: f64,
    pub bid_size: f64,
    pub ask_size: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapeSide {
    Buy,
    Sell,
    Mid,
}

#[derive(Clone, Debug)]
pub struct Print {
    pub ts: u64,
    pub price: f64,
    pub size: f64,
    pub side: TapeSide,
}

#[derive(Default)]
pub struct Market {
    pub symbol: String,
    charts: [Vec<Candle>; 6],
    pub quote: Option<Quote>,
    pub tape: VecDeque<Print>, // newest first
    pub book: Book,
    pub last: Option<f64>,
    pub trades_seen: u64,
    /// Exchanges that have shown up in the depth stream, in first-seen order.
    pub depth_exchanges: Vec<String>,
    /// Top-of-book quotes per exchange, for exchanges the depth stream does not cover.
    pub exch_quotes: std::collections::BTreeMap<String, Quote>,
}

const TAPE_MAX: usize = 300;

impl Market {
    pub fn reset(&mut self, symbol: &str) {
        *self = Market { symbol: symbol.to_string(), ..Default::default() };
    }

    pub fn candles(&self, tf: Tf) -> &[Candle] {
        &self.charts[tf.idx()]
    }

    pub fn has_data(&self) -> bool {
        self.last.is_some() || self.charts.iter().any(|c| !c.is_empty())
    }

    pub fn set_bars(&mut self, tf: Tf, mut bars: Vec<Candle>) {
        bars.sort_by_key(|c| c.t);
        let keep = tf.visible() * 3;
        if bars.len() > keep {
            bars.drain(..bars.len() - keep);
        }
        // Keep any live candles newer than the history we just received.
        let newest = bars.last().map(|c| c.t).unwrap_or(0);
        let live: Vec<Candle> = self.charts[tf.idx()].iter().filter(|c| c.t > newest).cloned().collect();
        bars.extend(live);
        self.charts[tf.idx()] = bars;
        if self.last.is_none() {
            self.last = self.charts[tf.idx()].last().map(|c| c.c);
        }
    }

    pub fn set_book(&mut self, book: Book) {
        for l in book.bids.iter().chain(book.asks.iter()) {
            if !l.exch.is_empty() && !self.depth_exchanges.contains(&l.exch) {
                self.depth_exchanges.push(l.exch.clone());
            }
        }
        self.book = book;
    }

    /// Buy volume minus sell volume over the last `secs` seconds (measured from the newest trade).
    pub fn delta(&self, secs: u64) -> f64 {
        let Some(newest) = self.tape.front().map(|p| p.ts) else { return 0.0 };
        self.tape
            .iter()
            .take_while(|p| p.ts + secs > newest)
            .map(|p| match p.side {
                TapeSide::Buy => p.size,
                TapeSide::Sell => -p.size,
                TapeSide::Mid => 0.0,
            })
            .sum()
    }

    pub fn on_quote(&mut self, q: Quote) {
        self.quote = Some(q);
    }

    /// `ts` is the trade time in unix seconds.
    pub fn on_trade(&mut self, ts: u64, price: f64, size: f64) {
        self.last = Some(price);
        self.trades_seen += 1;
        for tf in Tf::ALL {
            let secs = tf.secs();
            let bucket = ts / secs * secs;
            let v = &mut self.charts[tf.idx()];
            match v.last_mut() {
                Some(c) if c.t == bucket || tf == Tf::D1 => {
                    c.h = c.h.max(price);
                    c.l = c.l.min(price);
                    c.c = price;
                    c.v += size;
                }
                Some(c) if c.t > bucket => {} // late tick for an older bar: ignore
                _ => {
                    v.push(Candle { t: bucket, o: price, h: price, l: price, c: price, v: size });
                    let keep = tf.visible() * 3;
                    if v.len() > keep {
                        v.remove(0);
                    }
                }
            }
        }
        let side = match self.quote {
            Some(q) if q.ask > 0.0 && price >= q.ask => TapeSide::Buy,
            Some(q) if q.bid > 0.0 && price <= q.bid => TapeSide::Sell,
            _ => TapeSide::Mid,
        };
        self.tape.push_front(Print { ts, price, size, side });
        self.tape.truncate(TAPE_MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trades_build_and_update_candles() {
        let mut m = Market::default();
        m.on_trade(1_000_000_005, 10.0, 100.0);
        m.on_trade(1_000_000_007, 10.5, 50.0);
        m.on_trade(1_000_000_012, 9.5, 10.0); // next 10s bucket
        let s = m.candles(Tf::S10);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].o, s[0].h, s[0].l, s[0].c, s[0].v), (10.0, 10.5, 10.0, 10.5, 150.0));
        assert_eq!(s[1].o, 9.5);
        assert_eq!(m.candles(Tf::M1).len(), 1);
        assert_eq!(m.candles(Tf::M1)[0].h, 10.5);
        assert_eq!(m.candles(Tf::M1)[0].l, 9.5);
        assert_eq!(m.candles(Tf::D1).len(), 1);
    }

    #[test]
    fn history_keeps_newer_live_candles() {
        let mut m = Market::default();
        m.on_trade(1_000_000_200, 5.0, 1.0);
        m.set_bars(Tf::M1, vec![Candle { t: 999_999_900, o: 4.0, h: 4.0, l: 4.0, c: 4.0, v: 1.0 }]);
        let c = m.candles(Tf::M1);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].t, 999_999_900);
        assert_eq!(c[1].c, 5.0);
    }

    #[test]
    fn delta_counts_buys_minus_sells_in_window() {
        let mut m = Market::default();
        m.on_quote(Quote { bid: 5.69, ask: 5.71, bid_size: 1.0, ask_size: 1.0 });
        m.on_trade(100, 5.71, 300.0); // buy, 70 s ago
        m.on_trade(160, 5.71, 200.0); // buy
        m.on_trade(165, 5.69, 500.0); // sell
        m.on_trade(170, 5.70, 900.0); // mid: ignored
        assert_eq!(m.delta(10), -500.0 + 0.0);
        assert_eq!(m.delta(60), -300.0 + 0.0 + 0.0);
        assert_eq!(m.delta(300), 0.0 + 300.0 + 200.0 - 500.0);
    }

    #[test]
    fn tape_side_from_quote() {
        let mut m = Market::default();
        m.on_quote(Quote { bid: 5.69, ask: 5.71, bid_size: 1.0, ask_size: 1.0 });
        m.on_trade(10, 5.71, 100.0);
        m.on_trade(11, 5.69, 100.0);
        m.on_trade(12, 5.70, 100.0);
        let sides: Vec<_> = m.tape.iter().map(|p| p.side).collect();
        assert_eq!(sides, vec![TapeSide::Mid, TapeSide::Sell, TapeSide::Buy]); // newest first
    }
}
