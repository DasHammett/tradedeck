//! Fictional demo data so the layout can be judged before real market data is wired in.

use crate::model::Candle;

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Random-walk candles ending exactly at `last`.
pub fn candles(n: usize, seed: u64, last: f64, vol: f64, drift: f64) -> Vec<Candle> {
    let mut r = Rng::new(seed);
    let mut p = 0.0;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let o = p;
        let c = o + (r.next() - 0.48) * vol + drift;
        let h = o.max(c) + r.next() * vol * 0.5;
        let l = o.min(c) - r.next() * vol * 0.5;
        out.push(Candle { t: i as u64, o, h, l, c, v: 0.25 + r.next() * 0.6 });
        p = c;
    }
    let shift = last - out.last().map(|c| c.c).unwrap_or(0.0);
    for c in &mut out {
        c.o += shift;
        c.h += shift;
        c.l += shift;
        c.c += shift;
    }
    out
}

/// (price, size, exchange)
pub const BIDS: &[(f64, u32, &str)] = &[
    (5.69, 1200, "NSDQ"), (5.69, 600, "IEX"), (5.69, 400, "EDGX"), (5.68, 231, "MEMX"),
    (5.68, 900, "ARCA"), (5.67, 1500, "BATS"), (5.66, 800, "IEX"), (5.65, 2000, "ARCA"),
];
pub const ASKS: &[(f64, u32, &str)] = &[
    (5.71, 145, "IEX"), (5.71, 100, "DRCTEDGE"), (5.71, 400, "NSDQ"), (5.72, 700, "NSDQ"),
    (5.72, 300, "MEMX"), (5.73, 2000, "ARCA"), (5.74, 450, "EDGX"), (5.74, 600, "BATS"),
];

/// (symbol, change %, relative volume, intel tag)
pub const SCAN: &[(&str, f64, f64, &str)] = &[
    ("ABCD", 7.95, 6.2, "FDA"), ("NRVX", 31.2, 14.8, "OFFER"), ("KLMP", 18.4, 9.1, "CLIN"),
    ("QZTA", 12.7, 4.4, "8-K"), ("BRIO", 9.8, 7.3, "PR"), ("TXON", 9.1, 3.2, ""),
    ("HLXR", 8.6, 5.5, "MERGER"), ("VNTA", 7.4, 2.9, "EARN"), ("OPTI", 6.9, 8.0, "OFFER"),
    ("MDRA", 6.2, 3.8, "FDA"), ("ZNTH", 5.8, 2.1, ""), ("PLXE", 5.5, 6.7, "UPLIST"),
    ("GRVT", 5.1, 2.6, "8-K"), ("AMBR", 4.9, 4.0, ""), ("CRYL", 4.6, 3.3, "CLIN"),
    ("WNDR", 4.2, 5.2, "PR"), ("FLUX", 3.9, 2.4, ""), ("KRNL", 3.7, 3.1, "HALT"),
];

/// Time and sales, newest first: (price, size)
pub fn tape() -> Vec<(f64, u32)> {
    let mut r = Rng::new(5);
    let sizes = [100, 200, 300, 400, 500, 700, 900, 1200, 1500];
    let mut v: Vec<(f64, u32)> = (0..40)
        .map(|_| {
            let u = r.next();
            let p = if u < 0.34 { 5.71 } else if u < 0.5 { 5.70 } else if u < 0.84 { 5.69 } else if u < 0.92 { 5.72 } else { 5.68 };
            (p, sizes[(r.next() * r.next() * sizes.len() as f64) as usize])
        })
        .collect();
    v[1] = (5.71, 3600);
    v[4] = (5.69, 2200);
    v[8] = (5.71, 2500);
    v[12] = (5.68, 4100);
    v
}
