//! Basic market and account types.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candle {
    pub t: u64,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub v: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn sign(self) -> i64 {
        match self {
            Side::Buy => 1,
            Side::Sell => -1,
        }
    }

    pub fn opposite(self) -> Side {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Side::Buy => write!(f, "BUY"),
            Side::Sell => write!(f, "SELL"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Fill {
    pub ts: u64,
    pub symbol: String,
    pub side: Side,
    pub qty: i64,
    pub price: f64,
    pub commission: f64,
    /// Realized P&L produced by this fill (before commission).
    pub realized: f64,
}

/// Signed position (positive = long, negative = short).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Position {
    pub qty: i64,
    pub avg: f64,
    pub realized: f64,
}

impl Position {
    pub fn is_flat(&self) -> bool {
        self.qty == 0
    }

    pub fn unrealized(&self, mark: f64) -> f64 {
        self.qty as f64 * (mark - self.avg)
    }

    /// Apply a fill and return the realized P&L it produced.
    pub fn apply(&mut self, side: Side, qty: i64, price: f64) -> f64 {
        assert!(qty > 0, "fill quantity must be positive");
        let signed = side.sign() * qty;
        let mut realized = 0.0;

        if self.qty == 0 || (self.qty > 0) == (signed > 0) {
            // Opening or adding.
            let total = (self.qty.abs() + qty) as f64;
            self.avg = (self.avg * self.qty.abs() as f64 + price * qty as f64) / total;
            self.qty += signed;
        } else {
            // Reducing, closing, or flipping.
            let closing = self.qty.abs().min(qty);
            realized = closing as f64 * (price - self.avg) * self.qty.signum() as f64;
            let new_qty = self.qty + signed;
            if new_qty == 0 {
                self.avg = 0.0;
            } else if new_qty.signum() != self.qty.signum() {
                self.avg = price; // flipped: remainder opens at the fill price
            }
            self.qty = new_qty;
        }
        self.realized += realized;
        realized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_round_trip() {
        let mut p = Position::default();
        p.apply(Side::Buy, 100, 10.0);
        assert_eq!(p.qty, 100);
        let r = p.apply(Side::Sell, 100, 10.5);
        assert!((r - 50.0).abs() < 1e-9);
        assert!(p.is_flat());
        assert_eq!(p.avg, 0.0);
    }

    #[test]
    fn short_profit() {
        let mut p = Position::default();
        p.apply(Side::Sell, 50, 20.0);
        let r = p.apply(Side::Buy, 50, 19.0);
        assert!((r - 50.0).abs() < 1e-9);
    }

    #[test]
    fn adding_averages_price() {
        let mut p = Position::default();
        p.apply(Side::Buy, 100, 10.0);
        p.apply(Side::Buy, 100, 12.0);
        assert!((p.avg - 11.0).abs() < 1e-9);
        assert_eq!(p.qty, 200);
    }

    #[test]
    fn flip_long_to_short() {
        let mut p = Position::default();
        p.apply(Side::Buy, 100, 10.0);
        let r = p.apply(Side::Sell, 150, 11.0);
        assert!((r - 100.0).abs() < 1e-9);
        assert_eq!(p.qty, -50);
        assert!((p.avg - 11.0).abs() < 1e-9);
    }

    #[test]
    fn partial_close_keeps_avg() {
        let mut p = Position::default();
        p.apply(Side::Buy, 100, 10.0);
        p.apply(Side::Sell, 40, 11.0);
        assert_eq!(p.qty, 60);
        assert!((p.avg - 10.0).abs() < 1e-9);
    }
}
