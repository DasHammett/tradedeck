//! Breaking news from the press-wire RSS feeds (PR Newswire, GlobeNewswire, anything else the user adds).
//! A company press release usually names its ticker, "(Nasdaq: ABCD)", so each item is matched to the
//! symbols it mentions. Runs on its own thread, independent of the TWS connection, and keeps the last
//! day of items on disk.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{mpsc, Arc};
use std::time::Duration;

pub const POLL_SECS: u64 = 60;
/// Items older than this are dropped.
const KEEP_SECS: u64 = 24 * 3600;
const MAX_PER_SYMBOL: usize = 8;

pub const DEFAULT_FEEDS: [&str; 3] = [
    "https://www.prnewswire.com/rss/news-releases-list.rss",
    "https://www.prnewswire.com/rss/financial-services-latest-news/financial-services-latest-news-list.rss",
    "https://www.globenewswire.com/RssFeed/orgclass/1/feedTitle/GlobeNewswire%20-%20News%20about%20Public%20Companies",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewsItem {
    pub title: String,
    pub link: String,
    /// Unix seconds.
    pub ts: u64,
    /// Host of the feed it came from, e.g. "prnewswire.com".
    pub source: String,
}

/// Newest first, per normalised symbol.
pub type NewsMap = HashMap<String, Vec<NewsItem>>;

pub enum Event {
    News(Arc<NewsMap>),
    Status(String),
}

pub struct Feed {
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Feed {
    /// `contact` goes into the User-Agent (an e-mail, or empty). `wake` repaints the window.
    pub fn start(urls: Vec<String>, contact: String, events: mpsc::Sender<Event>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::spawn(move || run(urls, contact, events, &wake, &flag));
        Feed { stop }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn cache_path() -> Option<std::path::PathBuf> {
    let d = dirs::cache_dir()?.join("tradedeck");
    std::fs::create_dir_all(&d).ok()?;
    Some(d.join("news.json"))
}

fn host(url: &str) -> String {
    url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("").trim_start_matches("www.").to_string()
}

fn run(urls: Vec<String>, contact: String, events: mpsc::Sender<Event>, wake: &(dyn Fn() + Send + Sync), stop: &std::sync::atomic::AtomicBool) {
    use std::sync::atomic::Ordering::Relaxed;
    let ua = if contact.trim().is_empty() { "Tradedeck/0.1".to_string() } else { format!("Tradedeck/0.1 ({})", contact.trim()) };
    let agent = ureq::Agent::new_with_config(ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(25))).build());
    let mut map: NewsMap = cache_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    prune(&mut map, now_secs());
    let send = |m: &NewsMap| {
        let _ = events.send(Event::News(Arc::new(m.clone())));
        wake();
    };
    send(&map);
    let mut failing: HashMap<String, bool> = HashMap::new();
    while !stop.load(Relaxed) {
        let mut changed = false;
        for url in &urls {
            if stop.load(Relaxed) {
                return;
            }
            let result = agent.get(url).header("User-Agent", &ua).header("Accept", "application/rss+xml, application/xml, text/xml, */*").call().map_err(|e| e.to_string()).and_then(|mut r| r.body_mut().read_to_string().map_err(|e| e.to_string()));
            match result {
                Ok(xml) => {
                    if failing.insert(url.clone(), false) == Some(true) {
                        let _ = events.send(Event::Status(format!("News feed {} is back", host(url))));
                    }
                    let items = parse_feed(&xml, &host(url));
                    changed |= merge(&mut map, items);
                }
                Err(e) => {
                    // Say it once per outage, not every minute.
                    if failing.insert(url.clone(), true) != Some(true) {
                        let _ = events.send(Event::Status(format!("News feed {url}: {e}")));
                        wake();
                    }
                }
            }
        }
        if prune(&mut map, now_secs()) {
            changed = true;
        }
        if changed {
            if let (Some(p), Ok(t)) = (cache_path(), serde_json::to_string(&map)) {
                let _ = std::fs::write(p, t);
            }
            send(&map);
        }
        for _ in 0..POLL_SECS {
            if stop.load(Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// Add the items; true if anything new came in.
pub fn merge(map: &mut NewsMap, items: Vec<(Vec<String>, NewsItem)>) -> bool {
    let mut changed = false;
    for (symbols, item) in items {
        for s in symbols {
            let list = map.entry(s).or_default();
            if list.iter().any(|i| i.link == item.link) {
                continue;
            }
            list.push(item.clone());
            list.sort_by(|a, b| b.ts.cmp(&a.ts));
            list.truncate(MAX_PER_SYMBOL);
            changed = true;
        }
    }
    changed
}

/// Drop what is older than a day; true if anything was dropped.
pub fn prune(map: &mut NewsMap, now: u64) -> bool {
    let before: usize = map.values().map(|v| v.len()).sum();
    for v in map.values_mut() {
        v.retain(|i| now.saturating_sub(i.ts) <= KEEP_SECS);
    }
    map.retain(|_, v| !v.is_empty());
    before != map.values().map(|v| v.len()).sum::<usize>()
}

// ---------------------------------------------------------------- parsing (unit-tested)

/// Every `<item>` of an RSS feed that names at least one ticker.
pub fn parse_feed(xml: &str, source: &str) -> Vec<(Vec<String>, NewsItem)> {
    let mut out = vec![];
    let mut rest = xml;
    while let Some(start) = rest.find("<item") {
        let after = &rest[start..];
        let Some(end) = after.find("</item>") else { break };
        let block = &after[..end];
        rest = &after[end + 7..];
        let (Some(title), Some(link)) = (tag_text(block, "title"), tag_text(block, "link")) else { continue };
        let desc = tag_text(block, "description").unwrap_or_default();
        let cats = all_tag_text(block, "category").join(" ");
        let mut symbols = tickers(&format!("{title} {desc} {cats}"));
        symbols.sort();
        symbols.dedup();
        if symbols.is_empty() {
            continue;
        }
        let ts = tag_text(block, "pubDate").and_then(|d| parse_rfc2822(&d)).unwrap_or_else(now_secs);
        out.push((symbols, NewsItem { title, link: link.trim().to_string(), ts, source: source.to_string() }));
    }
    out
}

/// The text of the first `<name>...</name>`, with CDATA and entities decoded.
fn tag_text(block: &str, name: &str) -> Option<String> {
    all_tag_text(block, name).into_iter().next()
}

fn all_tag_text(block: &str, name: &str) -> Vec<String> {
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut out = vec![];
    let mut rest = block;
    while let Some(p) = rest.find(&open) {
        let after = &rest[p + open.len()..];
        // `<link` must not match `<linkfoo`.
        if !after.starts_with('>') && !after.starts_with(' ') {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        if after[..gt].ends_with('/') {
            rest = &after[gt..];
            continue;
        }
        let body = &after[gt + 1..];
        let Some(e) = body.find(&close) else { break };
        out.push(clean(&body[..e]));
        rest = &body[e + close.len()..];
    }
    out
}

fn clean(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix("<![CDATA[").and_then(|t| t.strip_suffix("]]>")).unwrap_or(s);
    let plain = strip_tags(&decode(s));
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#39;", "'").replace("&#x27;", "'").replace("&nbsp;", " ").replace("&amp;", "&")
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// US exchange labels that precede a ticker: "(Nasdaq: ABCD)", "(NYSE American: XYZ)", "OTCQB: ABCD".
fn is_us_exchange(label: &str) -> bool {
    let l: String = label.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
    matches!(
        l.as_str(),
        "NASDAQ" | "NASDAQGS" | "NASDAQGM" | "NASDAQCM" | "NASDAQCAPITALMARKET" | "NYSE" | "NYSEAMERICAN" | "NYSEARCA" | "NYSEMKT" | "NYSEAMEX" | "AMEX" | "OTC" | "OTCQB" | "OTCQX" | "OTCPINK" | "OTCPK" | "OTCMARKETS" | "OTCMKTS" | "OTCBB" | "CBOE" | "BATS"
    )
}

fn is_ticker(t: &str) -> bool {
    !t.is_empty() && t.len() <= 6 && t.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && t.chars().all(|c| c.is_ascii_uppercase() || c == '.' || c == '-')
}

/// All tickers named as "Exchange: TICKER" (several may follow one label: "Nasdaq: ABCD, EFGH").
pub fn tickers(text: &str) -> Vec<String> {
    let mut out = vec![];
    for (bi, c) in text.char_indices() {
        if c != ':' {
            continue;
        }
        // The one or two words before the colon.
        let before = &text[..bi];
        let words: Vec<&str> = before.split(|ch: char| ch.is_whitespace() || ch == '(' || ch == '[').filter(|w| !w.is_empty()).collect();
        let Some(last) = words.last() else { continue };
        let two = if words.len() >= 2 { format!("{} {}", words[words.len() - 2], last) } else { String::new() };
        if !(is_us_exchange(last) || (!two.is_empty() && is_us_exchange(&two))) {
            continue;
        }
        // The tickers after it, separated by commas, slashes, "and", "&" or ";".
        let mut rest = text[bi + 1..].trim_start();
        loop {
            let end = rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')).unwrap_or(rest.len());
            let tok = &rest[..end];
            let next = &rest[end..];
            // A new "Exchange:" label ends the list; the loop above handles it on its own colon.
            if next.starts_with(':') || !is_ticker(tok.trim_end_matches(['.', '-'])) {
                break;
            }
            out.push(crate::enrich::norm_symbol(tok.trim_end_matches(['.', '-'])));
            let n = next.trim_start_matches([' ', '\t']);
            let n2 = if let Some(r) = n.strip_prefix(',').or_else(|| n.strip_prefix('/')).or_else(|| n.strip_prefix('&')).or_else(|| n.strip_prefix(';')) {
                r
            } else if let Some(r) = n.strip_prefix("and ") {
                r
            } else {
                break;
            };
            rest = n2.trim_start();
        }
    }
    out
}

/// "Wed, 30 Dec 2026 14:05:00 GMT" / "-0500" / "EST" to unix seconds.
pub fn parse_rfc2822(s: &str) -> Option<u64> {
    let s = s.trim();
    let s = s.split_once(',').map(|(_, r)| r).unwrap_or(s).trim();
    let mut it = s.split_whitespace();
    let day: u32 = it.next()?.parse().ok()?;
    let mon = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| it.clone().next().is_some_and(|x| x.get(..3).is_some_and(|y| y.eq_ignore_ascii_case(m))))? as u32 + 1;
    it.next();
    let mut year: i32 = it.next()?.parse().ok()?;
    if year < 100 {
        year += 2000;
    }
    let mut t = it.next()?.split(':');
    let (h, m, sec): (u32, u32, u32) = (t.next()?.parse().ok()?, t.next()?.parse().ok()?, t.next().and_then(|x| x.parse().ok()).unwrap_or(0));
    let zone = it.next().unwrap_or("GMT");
    let off_min: i64 = match zone {
        "GMT" | "UT" | "UTC" | "Z" => 0,
        "EST" => -300,
        "EDT" => -240,
        "CST" => -360,
        "CDT" => -300,
        "MST" => -420,
        "MDT" => -360,
        "PST" => -480,
        "PDT" => -420,
        z if (z.starts_with('+') || z.starts_with('-')) && z.len() == 5 => {
            let v: i64 = z[1..].parse().ok()?;
            let mins = (v / 100) * 60 + v % 100;
            if z.starts_with('-') { -mins } else { mins }
        }
        _ => 0,
    };
    let d = chrono::NaiveDate::from_ymd_opt(year, mon, day)?.and_hms_opt(h, m, sec)?;
    let secs = d.and_utc().timestamp() - off_min * 60;
    u64::try_from(secs).ok()
}

/// "12 min ago", "3 h ago".
pub fn age(ts: u64, now: u64) -> String {
    let d = now.saturating_sub(ts);
    if d < 90 {
        "just now".into()
    } else if d < 3600 {
        format!("{} min ago", d / 60)
    } else {
        format!("{} h ago", d / 3600)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tickers_after_exchange_labels() {
        assert_eq!(tickers("ACME Corp. (Nasdaq: ACME) announces"), vec!["ACME"]);
        assert_eq!(tickers("Foo Inc. (NYSE American: FOO) and Bar (NYSE: BAR)"), vec!["FOO", "BAR"]);
        assert_eq!(tickers("(Nasdaq: ABCD, EFGH)"), vec!["ABCD", "EFGH"]);
        assert_eq!(tickers("(NASDAQ:XYZ)"), vec!["XYZ"]);
        assert_eq!(tickers("Widgets (OTCQB: WDGT) today"), vec!["WDGT"]);
        assert_eq!(tickers("Berkshire (NYSE: BRK.B)"), vec!["BRK-B"]);
        assert_eq!(tickers("(Nasdaq: AAA and NYSE: BBB)"), vec!["AAA", "BBB"]);
    }

    #[test]
    fn ignores_what_is_not_a_us_ticker() {
        assert!(tickers("Maple Corp. (TSX: MPL)").is_empty());
        assert!(tickers("Contact: John Smith").is_empty());
        assert!(tickers("Nasdaq: the exchange said").is_empty());
        assert!(tickers("Dual listed (TSX: MPL, Nasdaq: MPLX)") == vec!["MPLX"]);
    }

    #[test]
    fn rfc2822_dates() {
        assert_eq!(parse_rfc2822("Wed, 30 Dec 2026 14:05:00 GMT"), Some(1_798_639_500));
        assert_eq!(parse_rfc2822("Wed, 30 Dec 2026 09:05:00 -0500"), Some(1_798_639_500));
        assert_eq!(parse_rfc2822("Wed, 30 Dec 2026 09:05:00 EST"), Some(1_798_639_500));
        assert_eq!(parse_rfc2822("30 Dec 2026 14:05 GMT"), Some(1_798_639_500));
        assert_eq!(parse_rfc2822("nonsense"), None);
    }

    const FEED: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>x</title><link>https://x</link>
<item><title><![CDATA[ACME Announces FDA Approval &amp; Launch (Nasdaq: ACME)]]></title>
<link>https://www.prnewswire.com/news-releases/acme-1.html</link>
<description>&lt;p&gt;CITY, Dec. 30 /PRNewswire/ -- ACME (NASDAQ: ACME) said&lt;/p&gt;</description>
<pubDate>Wed, 30 Dec 2026 14:05:00 GMT</pubDate></item>
<item><title>No ticker in this one</title><link>https://x/2</link><description>nothing</description></item>
<item><title>Two names</title><link>https://x/3</link><description>Foo (NYSE: FOO) and Bar (OTCQB: BAR)</description><pubDate>Wed, 30 Dec 2026 14:06:00 +0000</pubDate></item>
</channel></rss>"#;

    #[test]
    fn parses_items_and_skips_the_ones_without_ticker() {
        let items = parse_feed(FEED, "prnewswire.com");
        assert_eq!(items.len(), 2);
        let (syms, it) = &items[0];
        assert_eq!(syms, &vec!["ACME".to_string()]);
        assert_eq!(it.title, "ACME Announces FDA Approval & Launch (Nasdaq: ACME)");
        assert_eq!(it.link, "https://www.prnewswire.com/news-releases/acme-1.html");
        assert_eq!(it.ts, 1_798_639_500);
        assert_eq!(items[1].0, vec!["BAR".to_string(), "FOO".to_string()]);
    }

    #[test]
    fn merge_dedupes_and_prune_drops_old() {
        let mut map = NewsMap::new();
        let items = parse_feed(FEED, "p");
        assert!(merge(&mut map, items.clone()));
        assert!(!merge(&mut map, items));
        assert_eq!(map["ACME"].len(), 1);
        assert!(!prune(&mut map, 1_798_639_500 + 60));
        assert!(prune(&mut map, 1_798_639_500 + 2 * KEEP_SECS));
        assert!(map.is_empty());
    }
}
