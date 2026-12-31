//! Figures for the Trades, Summary and Open positions windows, worked out from the executions and the orders.
//! Prices, quantities, commissions and the realized P&L of each execution come from TWS; this only adds them up.

use std::collections::HashMap;

/// One execution (a fill), as TWS reported it. A corrected report of the same execution replaces the first.
#[derive(Clone, Debug, PartialEq)]
pub struct Trade {
    /// The execution id without its revision suffix.
    pub key: String,
    /// Unix seconds.
    pub time: u64,
    pub symbol: String,
    pub sell: bool,
    pub shares: f64,
    pub price: f64,
    pub exchange: String,
    /// What the fills of one order share (TWS's permanent order id, else the order id); empty for a lone fill.
    pub group: String,
}

/// The fills of one order, shown as one line that opens into them.
#[derive(Clone, Debug, PartialEq)]
pub struct TradeGroup {
    pub symbol: String,
    pub sell: bool,
    pub shares: f64,
    /// Average price of the fills.
    pub price: f64,
    /// Time of the latest fill.
    pub time: u64,
    /// Indices into the trades, newest fill first.
    pub fills: Vec<usize>,
    /// Exchanges of the fills, in order of first appearance.
    pub exchanges: Vec<String>,
    pub key: String,
}

/// Fills of the same order (same group, symbol and side) in one entry, newest group first; a fill with no group
/// stands alone.
pub fn group_trades(trades: &[Trade]) -> Vec<TradeGroup> {
    let mut order: Vec<usize> = (0..trades.len()).collect();
    order.sort_by(|&a, &b| trades[b].time.cmp(&trades[a].time).then_with(|| trades[b].key.cmp(&trades[a].key)));
    let mut out: Vec<TradeGroup> = Vec::new();
    let mut at: HashMap<(String, String, bool), usize> = HashMap::new();
    for i in order {
        let t = &trades[i];
        let gk = if t.group.is_empty() { t.key.clone() } else { t.group.clone() };
        let slot = *at.entry((gk.clone(), t.symbol.clone(), t.sell)).or_insert_with(|| {
            out.push(TradeGroup { symbol: t.symbol.clone(), sell: t.sell, shares: 0.0, price: 0.0, time: t.time, fills: vec![], exchanges: vec![], key: gk });
            out.len() - 1
        });
        let g = &mut out[slot];
        g.price = (g.price * g.shares + t.price * t.shares) / (g.shares + t.shares);
        g.shares += t.shares;
        g.fills.push(i);
        if !g.exchanges.contains(&t.exchange) {
            g.exchanges.push(t.exchange.clone());
        }
    }
    out
}

/// Everything traded in one symbol today.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SymSummary {
    pub symbol: String,
    pub buy_qty: f64,
    pub sell_qty: f64,
    buy_notional: f64,
    sell_notional: f64,
    pub comm: f64,
    /// Realized P&L, as the sum of what TWS reported for each closing execution (net of commissions).
    pub pnl: f64,
}

impl SymSummary {
    pub fn net(&self) -> f64 {
        self.buy_qty - self.sell_qty
    }
    pub fn avg_buy(&self) -> Option<f64> {
        (self.buy_qty > 0.0).then(|| self.buy_notional / self.buy_qty)
    }
    pub fn avg_sell(&self) -> Option<f64> {
        (self.sell_qty > 0.0).then(|| self.sell_notional / self.sell_qty)
    }
}

/// One line per symbol, by symbol. `comm` and `pnl` are TWS's reports per execution id (see `Trade::key`).
pub fn summarize(trades: &[Trade], comm: &HashMap<String, f64>, pnl: &HashMap<String, f64>) -> Vec<SymSummary> {
    let mut by: std::collections::BTreeMap<&str, SymSummary> = std::collections::BTreeMap::new();
    for t in trades {
        let s = by.entry(&t.symbol).or_insert_with(|| SymSummary { symbol: t.symbol.clone(), ..Default::default() });
        if t.sell {
            s.sell_qty += t.shares;
            s.sell_notional += t.shares * t.price;
        } else {
            s.buy_qty += t.shares;
            s.buy_notional += t.shares * t.price;
        }
        s.comm += comm.get(&t.key).copied().unwrap_or(0.0);
        s.pnl += pnl.get(&t.key).copied().unwrap_or(0.0);
    }
    by.into_values().collect()
}

/// An order of one symbol that has filled (wholly or in part).
#[derive(Clone, Debug)]
pub struct Filled {
    pub id: i32,
    pub buy: bool,
    pub time: u64,
    pub filled: f64,
}

fn chronological(orders: &[Filled]) -> Vec<&Filled> {
    let mut v: Vec<&Filled> = orders.iter().filter(|o| o.filled > 0.0).collect();
    v.sort_by_key(|o| (o.time, o.id));
    v
}

/// The orders that make up the position now held: walking back from the newest, until what they add up to is
/// the position (an earlier round trip that is closed is not part of it). Empty when flat.
pub fn episode(orders: &[Filled], position: f64) -> Vec<i32> {
    if position.abs() < 0.5 {
        return Vec::new();
    }
    let mut acc = 0.0;
    let mut out = Vec::new();
    for o in chronological(orders).into_iter().rev() {
        acc += if o.buy { o.filled } else { -o.filled };
        out.push(o.id);
        if (acc - position).abs() < 0.5 {
            break;
        }
    }
    out
}

/// What is left of each opening order of the position, first in first out: sells (for a long position) use up the
/// oldest buys first. `dir` is +1 for a long position and -1 for a short one.
pub fn open_lots(orders: &[Filled], dir: f64) -> HashMap<i32, f64> {
    let mut lots: std::collections::VecDeque<(i32, f64)> = Default::default();
    for o in chronological(orders) {
        if o.buy == (dir > 0.0) {
            lots.push_back((o.id, o.filled));
        } else {
            let mut q = o.filled;
            while q > 1e-9 {
                let Some(front) = lots.front_mut() else { break };
                let take = front.1.min(q);
                front.1 -= take;
                q -= take;
                if front.1 <= 1e-9 {
                    lots.pop_front();
                }
            }
        }
    }
    lots.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: i32, buy: bool, filled: f64) -> Filled {
        Filled { id, buy, time: id as u64, filled }
    }

    fn t(key: &str, sell: bool, shares: f64, price: f64) -> Trade {
        Trade { key: key.into(), time: 0, symbol: "ABCD".into(), sell, shares, price, exchange: "ARCA".into(), group: String::new() }
    }

    #[test]
    fn summary_adds_up_per_symbol() {
        let trades = vec![t("a", false, 100.0, 2.0), t("b", false, 100.0, 2.2), t("c", true, 150.0, 2.4), Trade { symbol: "WXYZ".into(), ..t("d", false, 10.0, 1.0) }];
        let comm: HashMap<String, f64> = [("a".to_string(), 1.0), ("b".to_string(), 1.0), ("c".to_string(), 1.5)].into();
        let pnl: HashMap<String, f64> = [("c".to_string(), 38.5)].into();
        let s = summarize(&trades, &comm, &pnl);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].symbol, "ABCD");
        assert_eq!((s[0].buy_qty, s[0].sell_qty, s[0].net()), (200.0, 150.0, 50.0));
        assert!((s[0].avg_buy().unwrap() - 2.1).abs() < 1e-9);
        assert!((s[0].avg_sell().unwrap() - 2.4).abs() < 1e-9);
        assert!((s[0].comm - 3.5).abs() < 1e-9 && (s[0].pnl - 38.5).abs() < 1e-9);
        assert_eq!(s[1].avg_sell(), None);
    }

    #[test]
    fn episode_skips_closed_round_trips() {
        // buy 100, sell 100 (closed), buy 50, buy 30, sell 20: holding 60
        let o = vec![f(1, true, 100.0), f(2, false, 100.0), f(3, true, 50.0), f(4, true, 30.0), f(5, false, 20.0)];
        assert_eq!(episode(&o, 60.0), vec![5, 4, 3]);
        assert!(episode(&o, 0.0).is_empty());
        // more held than today's orders explain (carried over): all of them
        assert_eq!(episode(&o, 500.0).len(), 5);
        // an order that did not fill is not in it
        let o = vec![f(1, true, 0.0), f(2, true, 10.0)];
        assert_eq!(episode(&o, 10.0), vec![2]);
    }

    #[test]
    fn lots_are_used_up_first_in_first_out() {
        let o = vec![f(3, true, 50.0), f(4, true, 30.0), f(5, false, 60.0)];
        let l = open_lots(&o, 1.0);
        assert_eq!(l.get(&3), None);
        assert!((l[&4] - 20.0).abs() < 1e-9);
        // a short position: sells open it, a buy covers the oldest
        let o = vec![f(1, false, 40.0), f(2, false, 10.0), f(3, true, 45.0)];
        let l = open_lots(&o, -1.0);
        assert!((l[&2] - 5.0).abs() < 1e-9 && l.len() == 1);
    }

    #[test]
    fn fills_of_one_order_are_grouped() {
        let mk = |key: &str, time: u64, group: &str, shares: f64, price: f64, ex: &str| Trade { time, group: group.into(), exchange: ex.into(), ..t(key, true, shares, price) };
        let trades = vec![mk("a", 10, "p1", 20.0, 0.10, "ARCA"), mk("b", 12, "p1", 30.0, 0.20, "DRCTEDGE"), mk("c", 11, "p2", 5.0, 1.0, "ARCA"), mk("d", 9, "", 7.0, 2.0, "BYX"), mk("e", 8, "p1", 50.0, 0.10, "ARCA")];
        let g = group_trades(&trades);
        assert_eq!(g.len(), 3);
        // newest group first: p1 (latest fill 12), then p2 (11), then the lone fill (9)
        assert_eq!(g[0].fills, vec![1, 0, 4]);
        assert!((g[0].shares - 100.0).abs() < 1e-9 && (g[0].price - (2.0 + 6.0 + 5.0) / 100.0).abs() < 1e-9);
        assert_eq!(g[0].time, 12);
        assert_eq!(g[0].exchanges, vec!["DRCTEDGE", "ARCA"]);
        assert_eq!(g[1].fills, vec![2]);
        assert_eq!(g[2].fills, vec![3]);
        // a buy and a sell of the same order id are not one group
        let mut b = mk("f", 13, "p1", 1.0, 1.0, "ARCA");
        b.sell = false;
        assert_eq!(group_trades(&[trades[0].clone(), b]).len(), 2);
    }
}
