//! Background download of the public data behind the scanner's INTEL, FLOAT, MCAP and SQZ columns:
//! SEC EDGAR (shares outstanding, recent filings) and FINRA (twice-monthly short interest).
//! Runs on its own thread, independent of the TWS connection, and caches what it fetches on disk.

use crate::intel::{parse_day, settlement_candidates, tags_from_filings, Filing, ShortRec, SymbolData};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{mpsc, Arc};
use std::time::Duration;

pub enum Event {
    Symbol(String, SymbolData),
    Short(Arc<HashMap<String, ShortRec>>),
    Status(String),
}

pub struct Enricher {
    tx: mpsc::Sender<Vec<String>>,
}

impl Enricher {
    /// `sec_contact` is the e-mail address sent to the SEC in the User-Agent (their fair-access rule).
    /// `wake` is called whenever an event was sent, to repaint the window.
    pub fn start(sec_contact: String, events: mpsc::Sender<Event>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let (ev, w) = (events.clone(), wake.clone());
        std::thread::spawn(move || short_interest_task(&ev, &*w));
        std::thread::spawn(move || sec_task(sec_contact, rx, &events, &*wake));
        Enricher { tx }
    }

    /// Symbols that need data now (replaces the previous list).
    pub fn want(&self, symbols: Vec<String>) {
        let _ = self.tx.send(symbols);
    }
}

// ---------------------------------------------------------------- parsing (unit-tested)

/// SEC writes class shares with a dash (BRK-B), brokers with a space or dot.
pub fn norm_symbol(s: &str) -> String {
    s.trim().to_uppercase().replace([' ', '.', '/'], "-")
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().replace(',', "").parse().ok()))
}

/// `company_tickers.json`: `{"0":{"cik_str":320193,"ticker":"AAPL","title":"Apple Inc."}, ...}`.
pub fn parse_tickers(json: &str) -> HashMap<String, u64> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(json) else { return HashMap::new() };
    map.values().filter_map(|e| Some((norm_symbol(e.get("ticker")?.as_str()?), e.get("cik_str")?.as_u64()?))).collect()
}

/// `companyconcept/.../dei/EntityCommonStockSharesOutstanding.json`: the newest reported value.
pub fn parse_shares(json: &str) -> Option<f64> {
    let v: Value = serde_json::from_str(json).ok()?;
    let list = v.get("units")?.get("shares")?.as_array()?;
    list.iter()
        .filter_map(|e| Some((e.get("end")?.as_str()?.to_string(), e.get("filed").and_then(|f| f.as_str()).unwrap_or("").to_string(), num(e.get("val")?)?)))
        .max_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)))
        .map(|(_, _, val)| val)
        .filter(|v| *v > 0.0)
}

/// `submissions/CIK##########.json`: parallel arrays under `filings.recent`.
pub fn parse_filings(json: &str) -> Vec<Filing> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    let Some(recent) = v.get("filings").and_then(|f| f.get("recent")) else { return vec![] };
    let col = |k: &str| recent.get(k).and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let (forms, dates, items) = (col("form"), col("filingDate"), col("items"));
    (0..forms.len().min(dates.len()).min(80))
        .filter_map(|i| {
            Some(Filing { form: forms[i].as_str()?.to_string(), date: dates[i].as_str()?.to_string(), items: items.get(i).and_then(|x| x.as_str()).unwrap_or("").to_string() })
        })
        .collect()
}

/// A page of FINRA's EquityShortInterest JSON.
pub fn parse_short_page(json: &str) -> Vec<(String, ShortRec)> {
    let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(json) else { return vec![] };
    rows.iter()
        .filter_map(|r| {
            Some((
                norm_symbol(r.get("issueSymbolIdentifier")?.as_str()?),
                ShortRec {
                    short_shares: num(r.get("currentShortShareNumber")?)?,
                    days_to_cover: r.get("daysToCoverNumber").and_then(num).unwrap_or(0.0),
                    date: r.get("settlementDate").and_then(|d| d.as_str()).unwrap_or("").to_string(),
                },
            ))
        })
        .collect()
}

// ---------------------------------------------------------------- disk cache

fn cache_dir() -> Option<std::path::PathBuf> {
    let d = dirs::cache_dir()?.join("tradedeck");
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Default, Serialize, Deserialize)]
struct SymbolCache {
    shares: Option<f64>,
    shares_at: u64,
    filings: Vec<Filing>,
    filings_at: u64,
}

#[derive(Serialize, Deserialize)]
struct ShortCache {
    date: String,
    checked_at: u64,
    recs: HashMap<String, ShortRec>,
}

// ---------------------------------------------------------------- network

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(40))).build())
}

fn get(agent: &ureq::Agent, url: &str, ua: &str) -> Result<String, String> {
    let mut r = agent.get(url).header("User-Agent", ua).header("Accept", "application/json").call().map_err(|e| format!("{url}: {e}"))?;
    r.body_mut().read_to_string().map_err(|e| format!("{url}: {e}"))
}

fn post_json(agent: &ureq::Agent, url: &str, body: &Value) -> Result<String, String> {
    let mut r = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", "Tradedeck/0.1")
        .send(body.to_string())
        .map_err(|e| format!("{url}: {e}"))?;
    r.body_mut().read_to_string().map_err(|e| format!("{url}: {e}"))
}

const FINRA: &str = "https://api.finra.org/data/group/otcMarket/name/EquityShortInterest";

fn finra_query(date: &str, limit: u32, offset: u32) -> Value {
    json!({"compareFilters": [{"compareType": "EQUAL", "fieldName": "settlementDate", "fieldValue": date}], "limit": limit, "offset": offset})
}

fn short_interest_task(events: &mpsc::Sender<Event>, wake: &(dyn Fn() + Send + Sync)) {
    let say = |m: String| {
        let _ = events.send(Event::Status(m));
        wake();
    };
    let path = cache_dir().map(|d| d.join("short-interest.json"));
    let cached: Option<ShortCache> = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok());
    let today = now_secs() / 86_400;
    if let Some(c) = &cached {
        let _ = events.send(Event::Short(Arc::new(c.recs.clone())));
        wake();
        if now_secs().saturating_sub(c.checked_at) < 86_400 {
            return; // checked within the last day
        }
    }
    let agent = agent();
    // Newest settlement date that has data (published about 7 business days after the settlement date).
    let mut found: Option<String> = None;
    for d in settlement_candidates(today as i64 + 1).into_iter().take(10) {
        if cached.as_ref().is_some_and(|c| c.date >= d) {
            found = Some(d); // we already hold this one or a newer one
            break;
        }
        match post_json(&agent, FINRA, &finra_query(&d, 1, 0)) {
            Ok(t) if !parse_short_page(&t).is_empty() => {
                found = Some(d);
                break;
            }
            Ok(_) => {}
            Err(e) => {
                say(format!("FINRA short interest unavailable: {e}"));
                return;
            }
        }
    }
    let Some(date) = found else {
        say("FINRA short interest: no recent file found.".into());
        return;
    };
    if cached.as_ref().is_some_and(|c| c.date >= date) {
        if let (Some(p), Some(c)) = (&path, cached) {
            let _ = std::fs::write(p, serde_json::to_string(&ShortCache { checked_at: now_secs(), ..c }).unwrap_or_default());
        }
        return;
    }
    let mut recs: HashMap<String, ShortRec> = HashMap::new();
    for page in 0..30 {
        match post_json(&agent, FINRA, &finra_query(&date, 5000, page * 5000)) {
            Ok(t) => {
                let rows = parse_short_page(&t);
                let n = rows.len();
                recs.extend(rows);
                if n < 5000 {
                    break;
                }
            }
            Err(e) => {
                say(format!("FINRA short interest download failed: {e}"));
                break;
            }
        }
    }
    if recs.is_empty() {
        return;
    }
    say(format!("FINRA short interest {date}: {} symbols.", recs.len()));
    if let Some(p) = path {
        let _ = std::fs::write(p, serde_json::to_string(&ShortCache { date, checked_at: now_secs(), recs: recs.clone() }).unwrap_or_default());
    }
    let _ = events.send(Event::Short(Arc::new(recs)));
    wake();
}

const SHARES_TTL: u64 = 3 * 86_400;
const FILINGS_TTL: u64 = 600;
const SEC_PAUSE: Duration = Duration::from_millis(130); // well under the SEC's 10 requests/second

fn sec_task(contact: String, rx: mpsc::Receiver<Vec<String>>, events: &mpsc::Sender<Event>, wake: &(dyn Fn() + Send + Sync)) {
    let say = |m: String| {
        let _ = events.send(Event::Status(m));
        wake();
    };
    let contact = contact.trim().to_string();
    if !contact.contains('@') {
        say("SEC data is off: enter your e-mail in Settings (the SEC requires contact details in requests).".into());
        // keep draining so senders never block, but do nothing
        while rx.recv().is_ok() {}
        return;
    }
    let ua = format!("Tradedeck/0.1 {contact}");
    let agent = agent();
    let dir = cache_dir();
    let cache_path = dir.as_ref().map(|d| d.join("sec-cache.json"));
    let mut cache: HashMap<String, SymbolCache> = cache_path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut tickers: Option<HashMap<String, u64>> = None;
    let mut last_error = String::new();
    let mut next: Option<Vec<String>> = None;
    loop {
        let mut wanted = match next.take() {
            Some(w) => w,
            None => match rx.recv() {
                Ok(w) => w,
                Err(_) => return,
            },
        };
        while let Ok(w) = rx.try_recv() {
            wanted = w;
        }
        if tickers.is_none() {
            let file = dir.as_ref().map(|d| d.join("company_tickers.json"));
            let fresh = file.as_ref().and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age < Duration::from_secs(7 * 86_400));
            let text = match (&file, fresh) {
                (Some(f), true) => std::fs::read_to_string(f).ok(),
                _ => None,
            };
            let text = text.or_else(|| match get(&agent, "https://www.sec.gov/files/company_tickers.json", &ua) {
                Ok(t) => {
                    if let Some(f) = &file {
                        let _ = std::fs::write(f, &t);
                    }
                    std::thread::sleep(SEC_PAUSE);
                    Some(t)
                }
                Err(e) => {
                    say(format!("SEC ticker list unavailable: {e}"));
                    file.as_ref().and_then(|f| std::fs::read_to_string(f).ok())
                }
            });
            match text.map(|t| parse_tickers(&t)).filter(|m| !m.is_empty()) {
                Some(m) => tickers = Some(m),
                None => {
                    std::thread::sleep(Duration::from_secs(20));
                    next = Some(wanted);
                    continue;
                }
            }
        }
        let map = tickers.as_ref().unwrap();
        let today = (now_secs() / 86_400) as i64;
        for sym in &wanted {
            if let Ok(w) = rx.try_recv() {
                next = Some(w);
                break;
            }
            let key = norm_symbol(sym);
            let Some(&cik) = map.get(&key) else {
                let _ = events.send(Event::Symbol(sym.clone(), SymbolData::default()));
                continue;
            };
            let entry = cache.entry(key.clone()).or_default();
            let now = now_secs();
            let mut failed = false;
            if now.saturating_sub(entry.shares_at) > SHARES_TTL {
                let url = format!("https://data.sec.gov/api/xbrl/companyconcept/CIK{cik:010}/dei/EntityCommonStockSharesOutstanding.json");
                match get(&agent, &url, &ua) {
                    Ok(t) => {
                        entry.shares = parse_shares(&t);
                        entry.shares_at = now;
                    }
                    Err(e) => {
                        // 404 simply means the company reports no such fact; anything else is worth showing
                        if !e.contains("404") {
                            failed = true;
                            if e != last_error {
                                say(format!("SEC: {e}"));
                                last_error = e;
                            }
                        } else {
                            entry.shares_at = now;
                        }
                    }
                }
                std::thread::sleep(SEC_PAUSE);
            }
            if now.saturating_sub(entry.filings_at) > FILINGS_TTL {
                match get(&agent, &format!("https://data.sec.gov/submissions/CIK{cik:010}.json"), &ua) {
                    Ok(t) => {
                        entry.filings = parse_filings(&t);
                        entry.filings_at = now;
                    }
                    Err(e) => {
                        failed = true;
                        if e != last_error {
                            say(format!("SEC: {e}"));
                            last_error = e;
                        }
                    }
                }
                std::thread::sleep(SEC_PAUSE);
            }
            let _ = failed;
            let data = SymbolData { shares_out: entry.shares, tags: tags_from_filings(&entry.filings, today) };
            let _ = events.send(Event::Symbol(sym.clone(), data));
            wake();
        }
        if let Some(p) = &cache_path {
            // keep the file small: drop entries that have not been refreshed for a month
            cache.retain(|_, c| now_secs().saturating_sub(c.shares_at.max(c.filings_at)) < 30 * 86_400);
            let _ = std::fs::write(p, serde_json::to_string(&cache).unwrap_or_default());
        }
    }
}

#[allow(dead_code)]
fn _uses(_: &str) -> Option<i64> {
    parse_day("2026-01-01")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticker_list() {
        let j = r#"{"0":{"cik_str":320193,"ticker":"AAPL","title":"Apple Inc."},"1":{"cik_str":1067983,"ticker":"BRK-B","title":"Berkshire"}}"#;
        let m = parse_tickers(j);
        assert_eq!(m["AAPL"], 320193);
        assert_eq!(m[&norm_symbol("BRK B")], 1067983);
        assert_eq!(m[&norm_symbol("brk.b")], 1067983);
        assert!(parse_tickers("not json").is_empty());
    }

    #[test]
    fn shares_outstanding_takes_the_newest_report() {
        let j = r#"{"cik":1,"taxonomy":"dei","tag":"EntityCommonStockSharesOutstanding","units":{"shares":[
            {"end":"2024-04-19","val":15500000000,"accn":"a","fy":2024,"fp":"Q2","form":"10-Q","filed":"2024-05-02"},
            {"end":"2024-10-18","val":15115823000,"accn":"b","fy":2024,"fp":"FY","form":"10-K","filed":"2024-11-01"},
            {"end":"2024-07-19","val":15300000000,"accn":"c","fy":2024,"fp":"Q3","form":"10-Q","filed":"2024-08-02"}]}}"#;
        assert_eq!(parse_shares(j), Some(15_115_823_000.0));
        assert_eq!(parse_shares("{}"), None);
    }

    #[test]
    fn filing_list() {
        let j = r#"{"filings":{"recent":{"accessionNumber":["x","y"],"filingDate":["2026-12-22","2026-12-01"],"form":["8-K","424B5"],"items":["2.02,9.01",""],"primaryDocument":["a.htm","b.htm"]}}}"#;
        let f = parse_filings(j);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].form.as_str(), f[0].items.as_str()), ("8-K", "2.02,9.01"));
        assert_eq!(f[1].date, "2026-12-01");
        assert!(parse_filings("{}").is_empty());
    }

    #[test]
    fn short_interest_page() {
        let j = r#"[{"issueSymbolIdentifier":"ABCD","currentShortShareNumber":3000000,"daysToCoverNumber":2.5,"settlementDate":"2026-12-15"},
                    {"issueSymbolIdentifier":"WXYZ","currentShortShareNumber":"1,200","settlementDate":"2026-12-15"},{"issueName":"no symbol"}]"#;
        let r = parse_short_page(j);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].1.short_shares, 3_000_000.0);
        assert_eq!(r[1].1.short_shares, 1200.0);
        assert_eq!(r[1].1.days_to_cover, 0.0);
    }
}
