//! Order entry logic: turns "buy / sell, this much" and the current quote into a limit order,
//! and refuses anything that breaks the safety limits. No I/O here, so it can be tested.
//!
//! Orders are always limit orders. A buy is sent at the ask plus a small buffer, a sell at the bid
//! minus a buffer ("marketable limit"): it fills like a market order unless the price runs away,
//! and it is accepted pre-market, where IBKR does not take market orders.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn word(self) -> &'static str {
        match self {
            Side::Buy => "BUY",
            Side::Sell => "SELL",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SizeMode {
    #[default]
    Shares,
    Dollars,
}

/// What the person asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Amount {
    Shares(f64),
    Dollars(f64),
    /// A fraction of the open position (1.0 = all of it).
    Fraction(f64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrderCfg {
    /// Order entry is off until this is ticked in Settings.
    pub enabled: bool,
    /// Ask before every order (always on for a non-paper port).
    pub confirm: bool,
    pub max_shares: f64,
    pub max_dollars: f64,
    /// Dollars beyond the touch for an aggressive order (limited to 2 % of the price).
    pub offset: f64,
    /// Dollars at risk per chart-drawn bracket: the share count is this divided by the stop distance.
    pub risk_dollars: f64,
    /// A bracket's stop is a stop-limit (market stops are not accepted outside regular hours):
    /// its limit sits this many dollars beyond the stop price.
    pub stop_slack: f64,
    /// Join the near side of the book instead of crossing the spread (buy at the bid, sell at the ask).
    pub passive: bool,
    /// Let a sell be larger than the position (opens a short).
    pub allow_short: bool,
    /// Immediate-or-cancel instead of a day order.
    pub ioc: bool,
    /// A buy placed with a click on a chart waits in the Open positions window until Transmit is pressed.
    pub stage_chart: bool,
    pub mode: SizeMode,
    pub shares: f64,
    pub dollars: f64,
}

impl Default for OrderCfg {
    fn default() -> Self {
        Self { enabled: false, confirm: true, max_shares: 5000.0, max_dollars: 10_000.0, offset: 0.02, risk_dollars: 50.0, stop_slack: 0.05, passive: false, allow_short: false, ioc: false, stage_chart: true, mode: SizeMode::Shares, shares: 100.0, dollars: 1000.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub side: Side,
    pub qty: f64,
    pub limit: f64,
    /// The touch the limit was built from: the ask for a buy, the bid for a sell (before the buffer).
    pub reference: f64,
}

impl Plan {
    pub fn notional(&self) -> f64 {
        self.qty * self.limit
    }

    pub fn describe(&self) -> String {
        format!("{} {} @ {:.*} limit (${:.0})", self.side.word(), self.qty, if self.limit < 1.0 { 4 } else { 2 }, self.limit, self.notional())
    }
}

/// What the first order of a ticket is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EntryKind {
    Limit(f64),
    /// Stop (market) order: the trigger price.
    Stop(f64),
    StopLimit { trigger: f64, limit: f64 },
    /// Trailing stop: the trailing amount in dollars and the price the stop starts from.
    Trail { amount: f64, initial: f64 },
}

impl EntryKind {
    /// The price the order is built around (for sizing and display).
    pub fn price(&self) -> f64 {
        match *self {
            EntryKind::Limit(p) | EntryKind::Stop(p) => p,
            EntryKind::StopLimit { limit, .. } => limit,
            EntryKind::Trail { initial, .. } => initial,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            EntryKind::Limit(_) => "LMT",
            EntryKind::Stop(_) => "STP",
            EntryKind::StopLimit { .. } => "STP LMT",
            EntryKind::Trail { .. } => "TRAIL",
        }
    }
}

/// Smallest price step: a cent from $1 up, a hundredth of a cent below.
pub fn tick(price: f64) -> f64 {
    if price >= 1.0 { 0.01 } else { 0.0001 }
}

fn round_up(price: f64, tick: f64) -> f64 {
    let v = ((price / tick) - 1e-9).ceil() * tick;
    (v * 10_000.0).round() / 10_000.0
}

fn round_down(price: f64, tick: f64) -> f64 {
    let v = ((price / tick) + 1e-9).floor() * tick;
    (v * 10_000.0).round() / 10_000.0
}

/// Builds the order, or says why it cannot be placed.
/// `position` is the signed shares held (negative = short).
/// `room` is the buying power still free (what TWS reports, less the buys already working): a hard cap on anything
/// that opens or adds to a position. `None` (not received yet) refuses such an order.
pub fn plan(side: Side, amount: Amount, bid: f64, ask: f64, last: f64, position: f64, room: Option<f64>, cfg: &OrderCfg) -> Result<Plan, String> {
    let touch = |p: f64| if p > 0.0 { p } else { last };
    let aggressive = !cfg.passive;
    let reference = match (side, aggressive) {
        (Side::Buy, true) | (Side::Sell, false) => touch(ask),
        (Side::Sell, true) | (Side::Buy, false) => touch(bid),
    };
    if reference <= 0.0 || !reference.is_finite() {
        return Err("No price yet".into());
    }
    let tk = tick(reference);
    let buffer = if aggressive { cfg.offset.max(0.0).min(reference * 0.02) } else { 0.0 };
    let limit = match side {
        Side::Buy => round_up(reference + buffer, tk),
        Side::Sell => round_down(reference - buffer, tk).max(tk),
    };
    let qty = match amount {
        Amount::Shares(s) => s.floor(),
        Amount::Dollars(d) => (d / limit).floor(),
        Amount::Fraction(f) => {
            if side != Side::Sell || position < 1.0 {
                return Err("No position to sell".into());
            }
            if f >= 0.999 { position.floor() } else { (position * f).floor().max(1.0) }
        }
    };
    if !qty.is_finite() || qty < 1.0 {
        return Err(match amount {
            Amount::Dollars(_) => "Amount is less than one share".into(),
            _ => "Enter a number of shares".into(),
        });
    }
    if side == Side::Sell && !cfg.allow_short && qty > position.max(0.0) {
        return Err(if position > 0.0 { format!("You hold {position}: a sell of {qty} would open a short") } else { "No position to sell (short selling is off)".into() });
    }
    if qty > cfg.max_shares {
        return Err(format!("{qty} shares is over the limit of {} (Settings)", cfg.max_shares));
    }
    if qty * limit > cfg.max_dollars {
        return Err(format!("${:.0} is over the limit of ${:.0} (Settings)", qty * limit, cfg.max_dollars));
    }
    // What the order opens or adds: all of a buy, the part of a sell beyond the position.
    let opening = if side == Side::Buy { qty } else { (qty - position.max(0.0)).max(0.0) };
    check_room(opening * limit, room)?;
    Ok(Plan { side, qty, limit, reference })
}

/// Refuses an order whose cost is more than the buying power that is free.
pub fn check_room(cost: f64, room: Option<f64>) -> Result<(), String> {
    if cost <= 0.0 {
        return Ok(());
    }
    match room {
        None => Err("Buying power not received from TWS yet".into()),
        Some(r) if cost > r + 0.005 => Err(format!("${cost:.0} is over your free buying power of ${r:.0}")),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> OrderCfg {
        OrderCfg { enabled: true, ..Default::default() }
    }

    #[test]
    fn buy_crosses_the_spread_and_sell_hits_the_bid() {
        let b = plan(Side::Buy, Amount::Shares(400.0), 5.69, 5.71, 5.70, 0.0, Some(1e9), &cfg()).unwrap();
        assert_eq!((b.qty, b.limit), (400.0, 5.73));
        let s = plan(Side::Sell, Amount::Shares(100.0), 5.69, 5.71, 5.70, 400.0, Some(1e9), &cfg()).unwrap();
        assert_eq!(s.limit, 5.67);
    }

    #[test]
    fn passive_joins_the_near_side() {
        let c = OrderCfg { passive: true, ..cfg() };
        assert_eq!(plan(Side::Buy, Amount::Shares(100.0), 5.69, 5.71, 5.70, 0.0, Some(1e9), &c).unwrap().limit, 5.69);
        assert_eq!(plan(Side::Sell, Amount::Shares(100.0), 5.69, 5.71, 5.70, 100.0, Some(1e9), &c).unwrap().limit, 5.71);
    }

    #[test]
    fn dollar_amount_becomes_whole_shares() {
        let p = plan(Side::Buy, Amount::Dollars(1000.0), 2.99, 3.00, 3.0, 0.0, Some(1e9), &cfg()).unwrap();
        assert_eq!(p.qty, 331.0); // 1000 / 3.02
        assert!(plan(Side::Buy, Amount::Dollars(2.0), 2.99, 3.00, 3.0, 0.0, Some(1e9), &cfg()).is_err());
    }

    #[test]
    fn half_and_full_position() {
        let h = plan(Side::Sell, Amount::Fraction(0.5), 5.69, 5.71, 5.7, 401.0, Some(1e9), &cfg()).unwrap();
        assert_eq!(h.qty, 200.0);
        let f = plan(Side::Sell, Amount::Fraction(1.0), 5.69, 5.71, 5.7, 401.0, Some(1e9), &cfg()).unwrap();
        assert_eq!(f.qty, 401.0);
        assert_eq!(plan(Side::Sell, Amount::Fraction(0.5), 5.69, 5.71, 5.7, 1.0, Some(1e9), &cfg()).unwrap().qty, 1.0);
        assert!(plan(Side::Sell, Amount::Fraction(1.0), 5.69, 5.71, 5.7, 0.0, Some(1e9), &cfg()).is_err());
        assert!(plan(Side::Buy, Amount::Fraction(1.0), 5.69, 5.71, 5.7, 100.0, Some(1e9), &cfg()).is_err());
    }

    #[test]
    fn a_sell_cannot_open_a_short_unless_allowed() {
        assert!(plan(Side::Sell, Amount::Shares(500.0), 5.69, 5.71, 5.7, 400.0, Some(1e9), &cfg()).is_err());
        assert!(plan(Side::Sell, Amount::Shares(100.0), 5.69, 5.71, 5.7, 0.0, Some(1e9), &cfg()).is_err());
        let c = OrderCfg { allow_short: true, ..cfg() };
        assert!(plan(Side::Sell, Amount::Shares(500.0), 5.69, 5.71, 5.7, 400.0, Some(1e9), &c).is_ok());
    }

    #[test]
    fn size_limits_are_enforced() {
        assert!(plan(Side::Buy, Amount::Shares(6000.0), 1.0, 1.01, 1.0, 0.0, Some(1e9), &cfg()).is_err());
        assert!(plan(Side::Buy, Amount::Shares(3000.0), 5.69, 5.71, 5.7, 0.0, Some(1e9), &cfg()).is_err()); // $17k
        assert!(plan(Side::Buy, Amount::Shares(1000.0), 5.69, 5.71, 5.7, 0.0, Some(1e9), &cfg()).is_ok());
    }

    #[test]
    fn sub_dollar_stocks_use_small_ticks_and_a_capped_buffer() {
        let p = plan(Side::Buy, Amount::Shares(1000.0), 0.4990, 0.5000, 0.5, 0.0, Some(1e9), &cfg()).unwrap();
        assert_eq!(p.limit, 0.51); // 2 cents is 4 %, the buffer is capped at 2 % = 0.01
        assert!(plan(Side::Buy, Amount::Shares(100.0), 0.0, 0.0, 0.0, 0.0, Some(1e9), &cfg()).is_err());
    }

    #[test]
    fn buying_power_is_a_hard_cap() {
        let buy = |qty: f64, room: Option<f64>| plan(Side::Buy, Amount::Shares(qty), 0.99, 1.00, 1.0, 0.0, room, &OrderCfg { max_shares: 1e9, max_dollars: 1e9, ..cfg() });
        // 4000 shares at about $1.02 cost $4,080
        assert!(buy(4000.0, Some(5000.0)).is_ok());
        assert!(buy(4000.0, Some(4000.0)).unwrap_err().contains("buying power"));
        // unknown buying power refuses
        assert!(buy(1.0, None).unwrap_err().contains("not received"));
        // a sell of the position needs none; a sell beyond it (short) does
        let cfg2 = OrderCfg { allow_short: true, ..cfg() };
        assert!(plan(Side::Sell, Amount::Shares(100.0), 1.0, 1.01, 1.0, 100.0, None, &cfg2).is_ok());
        assert!(plan(Side::Sell, Amount::Shares(5000.0), 1.0, 1.01, 1.0, 100.0, Some(1000.0), &cfg2).is_err());
        assert!(check_room(0.0, None).is_ok());
    }
}
