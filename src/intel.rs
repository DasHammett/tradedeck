//! Scanner enrichment that does not need the network: turning filings and short interest into the
//! INTEL tags, FLOAT, MCAP and SQZ columns. (Downloading is in `enrich.rs`.)

use crate::scan::Merged;
use crate::timefmt::{civil, days_from_civil, weekday};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tone {
    Info,
    Warn,
    Bad,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub text: String,
    pub tone: Tone,
    pub age_days: u32,
}

/// One entry of a company's SEC filing list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub form: String,
    /// Filing date, `YYYY-MM-DD`.
    pub date: String,
    /// 8-K item numbers, comma separated, e.g. `2.02,9.01`.
    pub items: String,
}

/// Latest FINRA short-interest record of a symbol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShortRec {
    pub short_shares: f64,
    pub days_to_cover: f64,
    /// Settlement date, `YYYY-MM-DD`.
    pub date: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SymbolData {
    pub shares_out: Option<f64>,
    pub tags: Vec<Tag>,
}

pub fn parse_day(date: &str) -> Option<i64> {
    let mut it = date.get(..10)?.split('-');
    let (y, m, d) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    (1..=12).contains(&m).then(|| days_from_civil(y, m, d))
}

/// Tags from SEC filings. Each kind has its own relevance window: an 8-K matters for days, a
/// share offering stays in the way for weeks. Newest first, then most serious.
pub fn tags_from_filings(filings: &[Filing], today: i64) -> Vec<Tag> {
    let mut out: Vec<Tag> = vec![];
    let mut add = |text: &str, tone: Tone, age: i64, window: i64| {
        if !(0..=window).contains(&age) {
            return;
        }
        match out.iter_mut().find(|t| t.text == text) {
            Some(t) => t.age_days = t.age_days.min(age as u32), // keep the newest
            None => out.push(Tag { text: text.to_string(), tone, age_days: age as u32 }),
        }
    };
    for f in filings {
        let Some(day) = parse_day(&f.date) else { continue };
        let age = today - day;
        let form = f.form.to_uppercase();
        let f_is = |p: &str| form.starts_with(p);
        if f_is("424B") || form == "S-1" || form == "S-1/A" || form == "S-3" || form == "S-3/A" || form == "F-1" || form == "F-3" || form == "S-1MEF" {
            add("OFFER", Tone::Bad, age, 30);
        } else if f_is("DEFM14A") || f_is("S-4") || f_is("425") || f_is("SC TO") || f_is("SC 14D9") || form == "PREM14A" {
            add("MERGER", Tone::Info, age, 30);
        } else if f_is("SC 13D") || f_is("SCHEDULE 13D") {
            add("13D", Tone::Info, age, 10);
        } else if f_is("8-K") {
            for item in f.items.split(',').map(str::trim) {
                match item {
                    "2.02" => add("EARN", Tone::Info, age, 3),
                    "1.01" | "2.01" => add("DEAL", Tone::Info, age, 3),
                    "3.01" => add("DELIST", Tone::Bad, age, 5),
                    "3.02" => add("OFFER", Tone::Bad, age, 30),
                    "4.02" => add("RESTATE", Tone::Bad, age, 10),
                    "1.03" => add("BANKRUPT", Tone::Bad, age, 30),
                    "5.02" => add("MGMT", Tone::Info, age, 3),
                    "5.03" => add("CHARTER", Tone::Warn, age, 3),
                    "7.01" | "8.01" => add("8-K", Tone::Info, age, 3),
                    _ => {}
                }
            }
        }
    }
    out.sort_by_key(|t| (t.age_days, match t.tone { Tone::Bad => 0, Tone::Warn => 1, Tone::Info => 2 }));
    out.truncate(4);
    out
}

/// Inputs of the squeeze score; any of them may be unknown.
#[derive(Clone, Copy, Debug, Default)]
pub struct SqzInput {
    /// Short interest as a fraction of float (0.25 = 25 %).
    pub short_pct: Option<f64>,
    pub days_to_cover: Option<f64>,
    /// Float in shares (or shares outstanding when the float is unknown).
    pub float: Option<f64>,
    /// Shares IBKR can still lend for shorting.
    pub shortable: Option<f64>,
    pub rvol: Option<f64>,
    /// Change on the day, percent.
    pub chg: Option<f64>,
    /// Age in days of the newest catalyst-type filing; `None` when no filing data is available at all.
    pub catalyst_age: Option<Option<u32>>,
    /// A recent offering, delisting notice, restatement or bankruptcy filing: new stock may be coming.
    pub dilution: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SqzWeights {
    /// Supply side: short interest % of float, days to cover, small float, scarce borrow.
    pub supply: [f32; 4],
    /// Demand side: relative volume, day change, fresh catalyst.
    pub demand: [f32; 3],
    /// Multiplier applied when new stock may be coming (offering and similar).
    pub dilution: f32,
}

impl Default for SqzWeights {
    fn default() -> Self {
        SqzWeights { supply: [0.35, 0.15, 0.25, 0.25], demand: [0.40, 0.25, 0.35], dilution: 0.5 }
    }
}

fn wavg(parts: &[(Option<f64>, f32)]) -> Option<f64> {
    let (mut sum, mut total) = (0.0, 0.0);
    for (p, w) in parts {
        if let Some(p) = p {
            sum += p * *w as f64;
            total += *w as f64;
        }
    }
    (total > 0.0).then(|| sum / total)
}

/// A 0-100 heuristic (not a prediction) with three ideas: a squeeze needs tight **supply** and real
/// **demand** at the same time (so the two sides are combined as a geometric mean, and either one
/// at zero means no score), and fresh **dilution** knocks it down.
/// Each input is scaled to 0..1 first: 30 % of float short, 10 days to cover, a float of 1M shares
/// (or smaller; 100M or more counts as zero), under ~1M shares left to borrow, 10x relative volume,
/// +50 % on the day, a catalyst filing today (fading to zero after 4 days). Unknown inputs are
/// left out of their side's average; with no supply input or no demand input there is no score.
pub fn squeeze(i: &SqzInput, w: &SqzWeights) -> Option<u8> {
    let c = |v: f64| v.clamp(0.0, 1.0);
    let supply = wavg(&[
        (i.short_pct.map(|v| c(v / 0.30)), w.supply[0]),
        (i.days_to_cover.map(|v| c(v / 10.0)), w.supply[1]),
        (i.float.filter(|f| *f > 0.0).map(|f| c(1.0 - (f / 1e6).log10() / 2.0)), w.supply[2]),
        (i.shortable.map(|v| c(1.0 - v / 1_000_000.0)), w.supply[3]),
    ])?;
    let demand = wavg(&[
        (i.rvol.map(|v| c(v / 10.0)), w.demand[0]),
        (i.chg.map(|v| c(v / 50.0)), w.demand[1]),
        (i.catalyst_age.map(|a| a.map_or(0.0, |age| c(1.0 - age as f64 / 4.0))), w.demand[2]),
    ])?;
    let mut score = (supply * demand).sqrt();
    if i.dilution {
        score *= w.dilution as f64;
    }
    Some((100.0 * score).round().clamp(0.0, 100.0) as u8)
}

/// Everything the scanner shows for one row beyond the scan data itself.
#[derive(Clone, Debug, Default)]
pub struct RowInfo {
    pub sqz: Option<u8>,
    pub float: Option<f64>,
    /// True when `float` is really the shares outstanding.
    pub float_approx: bool,
    pub mcap: Option<f64>,
    pub short_pct: Option<f64>,
    pub days_to_cover: Option<f64>,
    pub tags: Vec<Tag>,
}

pub fn row_info(m: &Merged, sd: Option<&SymbolData>, short: Option<&ShortRec>, float_override: Option<f64>, w: &SqzWeights) -> RowInfo {
    let shares = sd.and_then(|s| s.shares_out);
    let (float, float_approx) = match (float_override, shares) {
        (Some(f), _) => (Some(f), false),
        (None, Some(s)) => (Some(s), true),
        _ => (None, false),
    };
    let last = (m.quote.last > 0.0).then_some(m.quote.last);
    let short_pct = short.zip(float).filter(|(_, f)| *f > 0.0).map(|(s, f)| s.short_shares / f);
    let tags: Vec<Tag> = sd.map(|s| s.tags.clone()).unwrap_or_default();
    let input = SqzInput {
        short_pct,
        days_to_cover: short.map(|s| s.days_to_cover).filter(|d| *d > 0.0),
        float,
        shortable: m.quote.shortable_known.then_some(m.quote.shortable),
        rvol: m.quote.rvol(),
        chg: m.quote.chg(),
        catalyst_age: sd.map(|_| tags.iter().filter(|t| t.tone == Tone::Info).map(|t| t.age_days).min()),
        dilution: tags.iter().any(|t| t.tone == Tone::Bad),
    };
    RowInfo { sqz: squeeze(&input, w), float, float_approx, mcap: shares.zip(last).map(|(s, p)| s * p), short_pct, days_to_cover: input.days_to_cover, tags }
}

/// `float.csv`: one `SYMBOL,shares` per line (comma, semicolon, tab or pipe; `#` starts a comment,
/// values may end in K, M or B). Lets you replace the shares-outstanding stand-in with a real float.
pub fn parse_float_csv(text: &str) -> std::collections::HashMap<String, f64> {
    let mut out = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let mut it = line.split([',', ';', '\t', '|']).map(str::trim);
        let (Some(sym), Some(val)) = (it.next(), it.next()) else { continue };
        let (num, mult) = match val.chars().last().map(|c| c.to_ascii_uppercase()) {
            Some('K') => (&val[..val.len() - 1], 1e3),
            Some('M') => (&val[..val.len() - 1], 1e6),
            Some('B') => (&val[..val.len() - 1], 1e9),
            _ => (val, 1.0),
        };
        if let Ok(v) = num.replace('_', "").parse::<f64>() {
            if !sym.is_empty() && v > 0.0 {
                out.insert(sym.to_uppercase().replace([' ', '.'], "-"), v * mult);
            }
        }
    }
    out
}

/// Settlement dates FINRA short interest may have been published for, newest first: the 15th and the
/// last business day of each month, each also tried up to three days earlier (holidays, weekends).
pub fn settlement_candidates(today: i64) -> Vec<String> {
    let (y, m, _) = civil(today);
    let mut base: Vec<i64> = vec![];
    for back in 0..4 {
        let mm = m as i64 - back;
        let (yy, mo) = if mm >= 1 { (y, mm as u32) } else { (y - 1, (mm + 12) as u32) };
        let fifteenth = days_from_civil(yy, mo, 15);
        let next_month_first = if mo == 12 { days_from_civil(yy + 1, 1, 1) } else { days_from_civil(yy, mo + 1, 1) };
        base.push(fifteenth);
        base.push(next_month_first - 1);
    }
    let mut days: Vec<i64> = vec![];
    for b in base {
        for back in 0..4 {
            let d = b - back;
            if weekday(d) != 0 && weekday(d) != 6 && d < today && !days.contains(&d) {
                days.push(d);
            }
        }
    }
    days.sort_by(|a, b| b.cmp(a));
    days.iter()
        .map(|d| {
            let (y, m, dd) = civil(*d);
            format!("{y:04}-{m:02}-{dd:02}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::ScanQuote;

    fn f(form: &str, date: &str, items: &str) -> Filing {
        Filing { form: form.into(), date: date.into(), items: items.into() }
    }
    fn today() -> i64 {
        days_from_civil(2026, 12, 22)
    }

    #[test]
    fn filings_become_tags_within_their_windows() {
        let list = [f("8-K", "2026-12-22", "2.02,9.01"), f("424B5", "2026-12-01", ""), f("8-K", "2026-12-10", "1.01"), f("SC 13D/A", "2026-12-18", "")];
        let tags = tags_from_filings(&list, today());
        let names: Vec<&str> = tags.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(names, vec!["EARN", "13D", "OFFER"]); // the 12-10 deal 8-K is too old (3 day window)
        assert_eq!(tags[2].tone, Tone::Bad);
        assert_eq!(tags[0].age_days, 0);
    }

    #[test]
    fn duplicate_and_future_filings_are_ignored() {
        let list = [f("424B4", "2026-12-20", ""), f("S-3", "2026-12-21", ""), f("8-K", "2027-01-05", "2.02"), f("8-K", "bad", "2.02")];
        let tags = tags_from_filings(&list, today());
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].text, "OFFER");
        assert_eq!(tags[0].age_days, 1); // the newest of the two, sorted first
    }

    #[test]
    fn squeeze_needs_supply_and_demand() {
        let w = SqzWeights::default();
        // demand only: no supply data -> no score
        assert_eq!(squeeze(&SqzInput { rvol: Some(10.0), chg: Some(50.0), ..Default::default() }, &w), None);
        // supply only: no demand data -> no score
        assert_eq!(squeeze(&SqzInput { short_pct: Some(0.4), ..Default::default() }, &w), None);
        // everything maxed -> 100
        let full = SqzInput { short_pct: Some(0.4), days_to_cover: Some(12.0), float: Some(500_000.0), shortable: Some(0.0), rvol: Some(12.0), chg: Some(80.0), catalyst_age: Some(Some(0)), dilution: false };
        assert_eq!(squeeze(&full, &w), Some(100));
        // heavy demand but plenty of supply -> low
        let loose = SqzInput { short_pct: Some(0.0), shortable: Some(5_000_000.0), float: Some(500e6), rvol: Some(12.0), chg: Some(80.0), ..Default::default() };
        assert_eq!(squeeze(&loose, &w), Some(0));
        // tight supply but dead volume -> low
        let quiet = SqzInput { short_pct: Some(0.4), float: Some(1e6), rvol: Some(0.0), chg: Some(0.0), ..Default::default() };
        assert_eq!(squeeze(&quiet, &w), Some(0));
    }

    #[test]
    fn dilution_halves_and_catalyst_fades() {
        let w = SqzWeights::default();
        let base = SqzInput { short_pct: Some(0.3), float: Some(1e6), rvol: Some(10.0), chg: Some(50.0), catalyst_age: Some(Some(0)), ..Default::default() };
        assert_eq!(squeeze(&base, &w), Some(100));
        assert_eq!(squeeze(&SqzInput { dilution: true, ..base }, &w), Some(50));
        let old = squeeze(&SqzInput { catalyst_age: Some(Some(4)), ..base }, &w).unwrap();
        let none = squeeze(&SqzInput { catalyst_age: Some(None), ..base }, &w).unwrap();
        assert!(old < 100 && old == none); // a 4-day-old catalyst no longer counts
        let unknown = squeeze(&SqzInput { catalyst_age: None, ..base }, &w).unwrap();
        assert_eq!(unknown, 100); // no filing data at all: the catalyst input is simply left out
    }

    #[test]
    fn row_info_combines_sources() {
        let m = Merged {
            conid: 1,
            symbol: "ABC".into(),
            score: 1.0,
            scans: vec![0],
            quote: ScanQuote { last: 2.0, close: 1.0, volume: 1000.0, avg_volume: 100.0, shortable: 100_000.0, shortable_known: true },
            vol_rate: None,
            rate_rel: None,
        };
        let tag = |t: &str, tone, age| Tag { text: t.into(), tone, age_days: age };
        let w = SqzWeights::default();
        let sd = SymbolData { shares_out: Some(10_000_000.0), tags: vec![tag("EARN", Tone::Info, 0)] };
        let short = ShortRec { short_shares: 3_000_000.0, days_to_cover: 4.0, date: "2026-12-15".into() };
        let r = row_info(&m, Some(&sd), Some(&short), None, &w);
        assert_eq!((r.float, r.float_approx, r.mcap), (Some(10_000_000.0), true, Some(20_000_000.0)));
        assert_eq!(r.short_pct, Some(0.3));
        let good = r.sqz.unwrap();
        assert!(good > 60);
        // the same stock with a fresh offering scores lower
        let sd2 = SymbolData { shares_out: Some(10_000_000.0), tags: vec![tag("EARN", Tone::Info, 0), tag("OFFER", Tone::Bad, 1)] };
        assert!(row_info(&m, Some(&sd2), Some(&short), None, &w).sqz.unwrap() < good);
        let r2 = row_info(&m, Some(&sd), None, Some(4_000_000.0), &w);
        assert_eq!((r2.float, r2.float_approx), (Some(4_000_000.0), false));
        let r3 = row_info(&m, None, None, None, &w);
        assert_eq!((r3.float, r3.mcap), (None, None));
    }

    #[test]
    fn settlement_candidates_are_recent_business_days() {
        let c = settlement_candidates(today());
        assert_eq!(c[0], "2026-12-15"); // 15th was a Tuesday
        assert!(c.contains(&"2026-11-30".to_string())); // last business day of November (Monday)
        assert!(!c.contains(&"2026-11-29".to_string())); // a Sunday
        assert!(c.windows(2).all(|w| w[0] > w[1]));
    }

    #[test]
    fn float_file() {
        let m = parse_float_csv("# my floats\nABCD, 18.4M\nxyz;2500000 # note\nBRK.B|1.2B\nbad,abc\n,5\n");
        assert_eq!(m["ABCD"], 18_400_000.0);
        assert_eq!(m["XYZ"], 2_500_000.0);
        assert_eq!(m["BRK-B"], 1_200_000_000.0);
        assert_eq!(m.len(), 3);
    }

}
