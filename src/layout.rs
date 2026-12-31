//! Panel sizes, saved next to the connection settings so they survive a restart.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    /// Scanner column width in points.
    pub scanner_w: f32,
    /// Scanner column widths (#, SYM, PRICE, CHG%, RVOL, SQZ, INTEL, FLOAT) in points.
    pub scan_cols: [f32; 8],
    /// Orders / positions panel height in points.
    pub bottom_h: f32,
    /// Share of the main area's height taken by the top chart row (0..1).
    pub top_frac: f32,
    /// Relative column widths of the top row (1m, 5m, 1D).
    pub top_cols: [f32; 3],
    /// Relative column widths of the middle row (10s, depth, T&S).
    pub mid_cols: [f32; 3],
    /// Timeframe shown in each chart slot: top row left to right, then the 10s slot of the middle row.
    pub chart_tfs: [crate::market::Tf; 4],
    /// Open positions window column widths (TIME, SYMBOL, ACTION, QTY, AVG PRICE, P&L, cancel) in points.
    pub book_cols: [f32; 7],
    /// Trades tab column widths (TIME, SYMBOL, ACTION, QTY, PRICE, EXCHANGE, COMMISSION, REALIZED P&L) in points.
    pub trades_cols: [f32; 8],
    /// Summary tab column widths (SYMBOL, QTY BUY, QTY SELL, NET, AVG BUY, AVG SELL, COMMISSION, P&L) in points.
    pub summary_cols: [f32; 8],
    /// Burst list column widths (AGE, SYM, PRICE, MOVE, VOL) in points.
    pub burst_cols: [f32; 5],
    /// Depth panel column shares, left to right on the bid side (EXCH, SIZE, PRICE); the ask side mirrors them.
    pub depth_cols: [f32; 3],
    /// Time & sales: share of the width taken by the price column.
    pub tape_cols: [f32; 1],
}

pub const DEFAULT_TFS: [crate::market::Tf; 4] = [crate::market::Tf::M1, crate::market::Tf::M5, crate::market::Tf::D1, crate::market::Tf::S10];

impl Default for Layout {
    fn default() -> Self {
        Self { scanner_w: 560.0, scan_cols: [24.0, 62.0, 58.0, 62.0, 52.0, 38.0, 100.0, 66.0], bottom_h: 190.0, top_frac: 0.36, top_cols: [48.0, 26.0, 26.0], mid_cols: [48.0, 38.0, 14.0], chart_tfs: DEFAULT_TFS, book_cols: [96.0, 70.0, 110.0, 130.0, 100.0, 100.0, 30.0], trades_cols: [108.0, 64.0, 64.0, 80.0, 80.0, 84.0, 96.0, 110.0], summary_cols: [70.0, 78.0, 78.0, 100.0, 80.0, 80.0, 92.0, 90.0], burst_cols: [44.0, 70.0, 62.0, 66.0, 56.0], depth_cols: [0.32, 0.28, 0.40], tape_cols: [0.5] }
    }
}

impl Layout {
    fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("tradedeck").join("layout.json"))
    }

    pub fn load() -> Self {
        let l: Layout = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        l.sanitized()
    }

    pub fn save(&self) {
        if let Some(p) = Self::path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(p, json);
            }
        }
    }

    /// Repairs values from a hand-edited or damaged file so the window never opens unusable.
    pub fn sanitized(mut self) -> Self {
        let d = Layout::default();
        if !(200.0..=1200.0).contains(&self.scanner_w) {
            self.scanner_w = d.scanner_w;
        }
        if !(60.0..=700.0).contains(&self.bottom_h) {
            self.bottom_h = d.bottom_h;
        }
        if !(0.1..=0.9).contains(&self.top_frac) {
            self.top_frac = d.top_frac;
        }
        if self.top_cols.iter().any(|v| !v.is_finite() || *v <= 0.0) {
            self.top_cols = d.top_cols;
        }
        if self.mid_cols.iter().any(|v| !v.is_finite() || *v <= 0.0) {
            self.mid_cols = d.mid_cols;
        }
        if self.scan_cols.iter().any(|v| !v.is_finite() || *v < 10.0 || *v > 500.0) {
            self.scan_cols = d.scan_cols;
        }
        if self.book_cols.iter().any(|v| !v.is_finite() || *v < 10.0 || *v > 800.0) {
            self.book_cols = d.book_cols;
        }
        if self.trades_cols.iter().any(|v| !v.is_finite() || *v < 10.0 || *v > 800.0) {
            self.trades_cols = d.trades_cols;
        }
        // room for the + box and the time
        self.trades_cols[0] = self.trades_cols[0].max(108.0);
        if self.summary_cols.iter().any(|v| !v.is_finite() || *v < 10.0 || *v > 800.0) {
            self.summary_cols = d.summary_cols;
        }
        if self.burst_cols.iter().any(|v| !v.is_finite() || *v < 10.0 || *v > 800.0) {
            self.burst_cols = d.burst_cols;
        }
        if self.depth_cols.iter().any(|v| !v.is_finite() || *v < 0.05) || (self.depth_cols.iter().sum::<f32>() - 1.0).abs() > 0.01 {
            self.depth_cols = d.depth_cols;
        }
        if !self.tape_cols[0].is_finite() || !(0.1..=0.9).contains(&self.tape_cols[0]) {
            self.tape_cols = d.tape_cols;
        }
        self
    }
}

/// Moves the divider between columns `i` and `i + 1` by `delta` (in the same units as the
/// fractions), never letting either column fall below `min`.
#[allow(dead_code)]
pub fn drag_divider(cols: &mut [f32], i: usize, delta: f32, min: f32) {
    let pair = cols[i] + cols[i + 1];
    let new_left = (cols[i] + delta).clamp(min.min(pair / 2.0), (pair - min).max(pair / 2.0));
    cols[i] = new_left;
    cols[i + 1] = pair - new_left;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divider_keeps_total_and_minimum() {
        let mut c = [48.0, 26.0, 26.0];
        drag_divider(&mut c, 0, 10.0, 8.0);
        assert_eq!(c, [58.0, 16.0, 26.0]);
        drag_divider(&mut c, 0, 100.0, 8.0);
        assert_eq!(c, [66.0, 8.0, 26.0]);
        drag_divider(&mut c, 1, -100.0, 8.0);
        assert_eq!(c[1], 8.0);
        assert_eq!(c.iter().sum::<f32>(), 100.0);
    }

    #[test]
    fn damaged_values_fall_back_to_defaults() {
        let l = Layout { scanner_w: -5.0, top_cols: [0.0, 1.0, 1.0], top_frac: f32::NAN, ..Layout::default() }.sanitized();
        assert_eq!(l, Layout::default());
    }

    #[test]
    fn json_roundtrip_and_partial_file() {
        let l: Layout = serde_json::from_str(r#"{"scanner_w": 600}"#).unwrap();
        assert_eq!(l.scanner_w, 600.0);
        assert_eq!(l.bottom_h, 190.0);
    }
}
