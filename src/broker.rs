//! TWS / IB Gateway connection, run on background threads.
//!
//! The UI never blocks on the network: it sends `Command`s and reads `BrokerEvent`s.
//! Only read-only requests are made (accounts, P&L, market data). No orders are placed.

use crate::book::{Book, Level, Op};
use crate::cache::Cache;
use crate::config::{Config, DataKind};
use crate::market::{Quote, Tf};
use crate::scan::{ScanQuote, ScanRow, KINDS};
use crate::model::Candle;
use ibapi::accounts::{AccountSummaryResult, AccountSummaryTags};
use ibapi::client::blocking::Client;
use ibapi::contracts::Contract;
use ibapi::market_data::historical::{BarSize, BarTimestamp, ToDuration, WhatToShow};
use ibapi::contracts::tick_types::TickType;
use ibapi::market_data::realtime::{DepthOperation, DepthSide, MarketDepths, TickTypes};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::market_data::{IgnoreSize, MarketDataType, SmartDepth, TradingHours};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub enum BrokerEvent {
    Connecting,
    Connected { accounts: Vec<String>, account: String, server_time: String },
    Failed(String),
    Disconnected(String),
    NetLiquidation(f64),
    BuyingPower(f64),
    Pnl { daily: Option<f64>, unrealized: Option<f64>, realized: Option<f64> },
    Log(String),
    /// A new symbol feed started; later events with this id belong to it.
    FeedStarted { id: u64, symbol: String },
    Bars { id: u64, tf: Tf, bars: Vec<Candle> },
    Trade { id: u64, ts: u64, price: f64, size: f64 },
    Quote { id: u64, quote: Quote },
    Depth { id: u64, book: Book },
    /// Top-of-book quote of one exchange (for exchanges the depth stream does not cover).
    ExchQuote { id: u64, exch: String, quote: Quote },
    /// A full new result list of one scan (index into `scan::KINDS`).
    Scan { kind: usize, rows: Vec<ScanRow> },
    /// Price / previous close / volume of a scanner symbol.
    ScanQuote { symbol: String, quote: ScanQuote },
    /// State of an order placed by this client.
    OrderStatus { id: i32, symbol: String, status: String, filled: f64, remaining: f64, avg_price: Option<f64>, terminal: bool },
    /// Shares held in a symbol (0 = flat) and the average cost per share.
    Position { symbol: String, qty: f64, avg_cost: f64 },
    /// What an order is (sent once, when it is placed or first reported).
    OrderInfo { id: i32, symbol: String, side: String, qty: f64, limit: Option<f64>, kind: String, parent: i32 },
    /// A bracket was sent: the ids and prices of its legs, so the charts can keep its lines and move them.
    BracketSent(BracketLegs),
    /// Commission and fees of one execution (the id lets the app count each only once).
    /// `realized` is TWS's own realized P&L (net of commissions) on a closing execution.
    Commission { exec_id: String, amount: f64, realized: Option<f64> },
    /// One execution (a fill, or part of one) of an order: what the Orders tab needs for its P&L and commission columns.
    Fill { order_id: i32, exec_id: String, symbol: String, sell: bool, shares: f64, price: f64, exchange: String, time: u64, perm_id: i64, replay: bool },
}

pub enum Command {
    SetSymbol(String),
    /// Stream quotes for these scanner symbols (replaces the previous list).
    WatchScan(Vec<String>),
    /// Timeframes the charts currently show; only these are downloaded.
    SetTfs(Vec<Tf>),
    /// Place a limit order.
    Order(OrderRequest),
    /// Cancel this client's open orders in a symbol.
    CancelOrders(String),
    /// A ticket: a first order with an optional take-profit and stop-loss.
    Bracket(BracketRequest),
    /// Move one leg of a sent bracket (entry, target or stop) to a new price.
    /// Change a working order: its price (limit, or a stop's trigger), its quantity, or both.
    ModifyOrder { id: i32, price: Option<f64>, qty: Option<f64> },
    /// Cancel one order.
    CancelOrder(i32),
}

/// The legs of a bracket that was sent.
#[derive(Clone, Debug)]
pub struct BracketLegs {
    pub symbol: String,
    pub side: crate::orders::Side,
    pub qty: f64,
    pub entry: (i32, f64),
    pub target: Option<(i32, f64)>,
    /// The stop's trigger price.
    pub stop: Option<(i32, f64)>,
}

/// The orders sent as brackets, kept so a leg can be re-sent with a new price.
fn legs() -> &'static std::sync::Mutex<std::collections::HashMap<i32, (Contract, ibapi::orders::Order)>> {
    static LEGS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<i32, (Contract, ibapi::orders::Order)>>> = std::sync::OnceLock::new();
    LEGS.get_or_init(Default::default)
}

/// `order` with its price moved to `price` (a limit's limit, a stop's trigger; a stop-limit keeps the
/// distance between its trigger and its limit) and/or its quantity set to `qty`.
fn revised(order: &ibapi::orders::Order, price: Option<f64>, qty: Option<f64>) -> Option<ibapi::orders::Order> {
    use ibapi::orders::OrderType;
    let mut o = order.clone();
    if let Some(price) = price {
        match order.order_type.as_ref()? {
            OrderType::Limit => o.limit_price = Some(price),
            OrderType::Stop => o.aux_price = Some(price),
            OrderType::StopLimit => {
                let gap = order.limit_price.unwrap_or(price) - order.aux_price.unwrap_or(price);
                o.aux_price = Some(price);
                o.limit_price = Some((price + gap).max(0.0001));
            }
            _ => return None,
        }
    }
    if let Some(q) = qty {
        o.total_quantity = q;
    }
    o.transmit = true;
    Some(o)
}

#[derive(Clone, Debug)]
pub struct OrderRequest {
    pub symbol: String,
    pub side: crate::orders::Side,
    pub qty: f64,
    pub limit: f64,
    pub ioc: bool,
}

/// One ticket: a first order and, optionally, a take-profit and a stop-loss linked to it
/// (they only become active when the first order fills).
#[derive(Clone, Debug)]
pub struct BracketRequest {
    pub symbol: String,
    pub side: crate::orders::Side,
    pub qty: f64,
    pub kind: crate::orders::EntryKind,
    pub target: Option<f64>,
    pub stop: Option<f64>,
    /// The stop is a stop-limit; its limit is this far beyond the stop price.
    pub stop_slack: f64,
}

/// Handle to a running connection. Dropping it asks the workers to stop.
pub struct BrokerHandle {
    stop: Arc<AtomicBool>,
    pub events: Receiver<BrokerEvent>,
    pub commands: Sender<Command>,
}

impl BrokerHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for BrokerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
struct Out {
    tx: Sender<BrokerEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Out {
    fn send(&self, e: BrokerEvent) {
        let _ = self.tx.send(e);
        (self.wake)();
    }
    fn log(&self, m: impl Into<String>) {
        self.send(BrokerEvent::Log(m.into()));
    }
}

/// Start connecting in the background. `wake` is called after every event so the UI can repaint.
pub fn connect(cfg: Config, wake: impl Fn() + Send + Sync + 'static) -> BrokerHandle {
    let (tx, rx) = mpsc::channel();
    let (ctx, crx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let out = Out { tx, wake: Arc::new(wake) };
    std::thread::spawn(move || run(&cfg, &stop2, &out, crx));
    BrokerHandle { stop, events: rx, commands: ctx }
}

fn parse(v: &str) -> Option<f64> {
    v.trim().parse::<f64>().ok()
}

fn run(cfg: &Config, stop: &Arc<AtomicBool>, out: &Out, commands: Receiver<Command>) {
    if let Some(p) = cfg.problem() {
        out.send(BrokerEvent::Failed(p));
        return;
    }
    out.send(BrokerEvent::Connecting);
    let client = match Client::connect(&cfg.address(), cfg.client_id) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            out.send(BrokerEvent::Failed(format!(
                "Could not connect to {}: {e}. Is TWS running, with API sockets enabled and this client allowed?",
                cfg.address()
            )));
            return;
        }
    };

    let accounts = client.managed_accounts().unwrap_or_default();
    let account = if cfg.account.trim().is_empty() {
        accounts.first().cloned().unwrap_or_default()
    } else {
        cfg.account.trim().to_string()
    };
    if account.is_empty() {
        out.send(BrokerEvent::Failed("TWS did not report any account.".into()));
        return;
    }
    if !cfg.account.trim().is_empty() && !accounts.is_empty() && !accounts.contains(&account) {
        out.send(BrokerEvent::Failed(format!(
            "Account {account} is not one of the accounts TWS reports: {}.",
            accounts.join(", ")
        )));
        return;
    }
    let server_time = client.server_time().map(|t| t.to_string()).unwrap_or_else(|_| "unknown".into());
    out.send(BrokerEvent::Connected { accounts, account: account.clone(), server_time });

    let kind = match cfg.data_kind {
        DataKind::Live => MarketDataType::Realtime,
        DataKind::Delayed => MarketDataType::Delayed,
        DataKind::Frozen => MarketDataType::Frozen,
        DataKind::DelayedFrozen => MarketDataType::DelayedFrozen,
    };
    if let Err(e) = client.switch_market_data_type(kind) {
        out.log(format!("Could not set the market data type: {e}"));
    }

    let tags = &[AccountSummaryTags::NET_LIQUIDATION, AccountSummaryTags::BUYING_POWER];
    let summary = client.account_summary("All", tags);
    let pnl = client.pnl(account.as_str()).subscribe();
    if let Err(e) = &summary {
        out.log(format!("Account summary request failed: {e}"));
    }
    if let Err(e) = &pnl {
        out.log(format!("P&L request failed: {e}"));
    }

    let mut feed_id = 0u64;
    let mut feed_stop = Arc::new(AtomicBool::new(false));
    let start_feed = |symbol: &str, feed_stop: &mut Arc<AtomicBool>, feed_id: &mut u64, tfs: &[Tf]| {
        feed_stop.store(true, Ordering::SeqCst); // stop the previous feed
        *feed_stop = Arc::new(AtomicBool::new(false));
        *feed_id += 1;
        let (id, sym) = (*feed_id, symbol.trim().to_uppercase());
        out.send(BrokerEvent::FeedStarted { id, symbol: sym.clone() });
        let contract = Contract::stock(&sym).build();
        let flags = (stop.clone(), feed_stop.clone());
        let (c1, o1, k1, s1) = (client.clone(), out.clone(), contract.clone(), flags.clone());
        let ext = cfg.extended_hours;
        let (tf_list, sy1) = (tfs.to_vec(), sym.clone());
        std::thread::spawn(move || history_feed(&c1, &o1, &k1, &sy1, id, &s1, ext, &tf_list));
        let (c2, o2, k2, s2) = (client.clone(), out.clone(), contract.clone(), flags.clone());
        std::thread::spawn(move || tick_feed(&c2, &o2, &k2, id, &s2));
        let (c3, o3, k3, s3) = (client.clone(), out.clone(), contract, flags.clone());
        std::thread::spawn(move || depth_feed(&c3, &o3, &k3, id, &s3));
        // Top-of-book quotes straight from the exchanges the depth stream refuses (label, routing name).
        for (label, route) in EXCH_QUOTES {
            let (c, o, f, sy) = (client.clone(), out.clone(), flags.clone(), sym.clone());
            std::thread::spawn(move || exchange_quote_feed(&c, &o, &sy, label, route, id, &f));
        }
    };
    let mut wanted: Vec<Tf> = vec![];
    let mut fetched: Vec<Tf> = vec![];
    let mut cur_symbol = cfg.symbol.trim().to_uppercase();
    start_feed(&cfg.symbol, &mut feed_stop, &mut feed_id, &wanted);

    // One subscription per scan code; each answers with a full replacement list now and then.
    for (k, kind) in KINDS.iter().enumerate() {
        let (c, o, f) = (client.clone(), out.clone(), stop.clone());
        let (lo, hi, rows) = (cfg.scan_min_price, cfg.scan_max_price, cfg.scan_rows);
        std::thread::spawn(move || scan_feed(&c, &o, k, kind.code, lo, hi, rows, &f));
    }
    // Order updates and positions of this account.
    let orders: OrderBook = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    {
        let (c, o, f, b) = (client.clone(), out.clone(), stop.clone(), orders.clone());
        std::thread::spawn(move || order_feed(&c, &o, &f, &b));
        let (c, o, f, a) = (client.clone(), out.clone(), stop.clone(), account.clone());
        std::thread::spawn(move || position_feed(&c, &o, &f, &a));
        let (c, o, a) = (client.clone(), out.clone(), account.clone());
        std::thread::spawn(move || todays_commissions(&c, &o, &a));
    }
    // One stop flag per watched scanner symbol, so changing the list only starts / stops the difference.
    let mut watched: std::collections::HashMap<String, Arc<AtomicBool>> = std::collections::HashMap::new();

    while !stop.load(Ordering::SeqCst) {
        while let Ok(cmd) = commands.try_recv() {
            match cmd {
                Command::SetSymbol(s) if !s.trim().is_empty() => {
                    cur_symbol = s.trim().to_uppercase();
                    fetched = wanted.clone();
                    start_feed(&s, &mut feed_stop, &mut feed_id, &wanted);
                }
                Command::SetTfs(tfs) => {
                    // Download only timeframes that this feed has not fetched yet.
                    let new: Vec<Tf> = tfs.iter().copied().filter(|t| !fetched.contains(t)).collect();
                    wanted = tfs;
                    if !new.is_empty() {
                        fetched.extend(new.iter().copied());
                        let (c, o, k) = (client.clone(), out.clone(), Contract::stock(&cur_symbol).build());
                        let flags = (stop.clone(), feed_stop.clone());
                        let (id, sy, ext) = (feed_id, cur_symbol.clone(), cfg.extended_hours);
                        std::thread::spawn(move || history_feed(&c, &o, &k, &sy, id, &flags, ext, &new));
                    }
                }
                Command::SetSymbol(_) => {}
                Command::Order(req) => place_order(&client, out, cfg, &account, &orders, &req),
                Command::Bracket(req) => place_bracket(&client, out, cfg, &account, &orders, &req),
                Command::ModifyOrder { id, price, qty } => {
                    if cfg.paper_only && !cfg.is_paper_port() {
                        out.log("ORDER  refused: paper-only mode is on but the port is not a paper port");
                    } else {
                        let sent = legs().lock().ok().and_then(|m| m.get(&id).cloned());
                        match sent.and_then(|(c, o)| revised(&o, price, qty).map(|n| (c, n))) {
                            Some((c, n)) => match client.place_order(id, &c, &n) {
                                Ok(sub) => {
                                    out.log(format!("ORDER  #{id} change sent: price {price:?} qty {qty:?}"));
                                    if let Ok(mut m) = legs().lock() {
                                        m.insert(id, (c, n));
                                    }
                                    // TWS answers a refused change with a notice: show it for a moment.
                                    let until = std::time::Instant::now() + Duration::from_millis(800);
                                    while std::time::Instant::now() < until {
                                        while let Some(item) = sub.try_next() {
                                            match item {
                                                Ok(SubscriptionItem::Notice(n)) => out.log(format!("ORDER  #{id} TWS: {n:?}")),
                                                Err(e) => out.log(format!("ORDER  #{id} change failed: {e}")),
                                                Ok(SubscriptionItem::Data(ibapi::orders::PlaceOrder::OpenOrder(d))) => {
                                                    out.log(format!("ORDER  #{id} now {:?} limit {:?} stop {:?} {} {}", d.order.order_type, d.order.limit_price, d.order.aux_price, d.order_state.warning_text, d.order_state.reject_reason));
                                                }
                                                _ => {}
                                            }
                                        }
                                        std::thread::sleep(Duration::from_millis(50));
                                    }
                                }
                                Err(e) => out.log(format!("ORDER  #{id} could not be moved: {e}")),
                            },
                            None => out.log(format!("ORDER  #{id} cannot be changed (TWS has not reported it as a working order of a type that can be edited here)")),
                        }
                    }
                }
                Command::CancelOrder(id) => match client.cancel_order(id) {
                    Ok(_) => out.log(format!("ORDER  cancel requested for #{id}")),
                    Err(e) => out.log(format!("ORDER  cancel of #{id} failed: {e}")),
                },
                Command::CancelOrders(symbol) => {
                    let ids: Vec<i32> = orders.lock().map(|m| m.iter().filter(|(_, (s, open))| *open && *s == symbol).map(|(id, _)| *id).collect()).unwrap_or_default();
                    if ids.is_empty() {
                        out.log(format!("ORDER  no open orders in {symbol} to cancel"));
                    }
                    for id in ids {
                        match client.cancel_order(id) {
                            Ok(_) => out.log(format!("ORDER  cancel requested for #{id} ({symbol})")),
                            Err(e) => out.log(format!("ORDER  cancel of #{id} failed: {e}")),
                        }
                    }
                }
                Command::WatchScan(symbols) => {
                    watched.retain(|sym, flag| {
                        let keep = symbols.contains(sym);
                        if !keep {
                            flag.store(true, Ordering::SeqCst);
                        }
                        keep
                    });
                    let mut started = 0u64;
                    for sym in symbols {
                        if watched.contains_key(&sym) {
                            continue;
                        }
                        let flag = Arc::new(AtomicBool::new(false));
                        watched.insert(sym.clone(), flag.clone());
                        let (c, o, f) = (client.clone(), out.clone(), (stop.clone(), flag));
                        // stagger the subscriptions: TWS accepts about 50 messages per second
                        let delay = Duration::from_millis(40 * started);
                        started += 1;
                        std::thread::spawn(move || {
                            std::thread::sleep(delay);
                            if !stopped(&f) {
                                scan_quote_feed(&c, &o, &sym, &f);
                            }
                        });
                    }
                }
            }
        }
        if !client.is_connected() {
            feed_stop.store(true, Ordering::SeqCst);
            for f in watched.values() {
                f.store(true, Ordering::SeqCst);
            }
            out.send(BrokerEvent::Disconnected("Connection to TWS was lost.".into()));
            return;
        }
        if let Ok(sub) = &summary {
            for item in sub.try_iter_data() {
                match item {
                    Ok(AccountSummaryResult::Summary(s)) if s.account == account => match s.tag.as_str() {
                        AccountSummaryTags::NET_LIQUIDATION => {
                            if let Some(v) = parse(&s.value) {
                                out.send(BrokerEvent::NetLiquidation(v));
                            }
                        }
                        AccountSummaryTags::BUYING_POWER => {
                            if let Some(v) = parse(&s.value) {
                                out.send(BrokerEvent::BuyingPower(v));
                            }
                        }
                        _ => {}
                    },
                    Ok(_) => {}
                    Err(e) => out.log(format!("Account summary: {e}")),
                }
            }
        }
        if let Ok(sub) = &pnl {
            for item in sub.try_iter_data() {
                match item {
                    Ok(p) => out.send(BrokerEvent::Pnl { daily: p.daily_pnl, unrealized: p.unrealized_pnl, realized: p.realized_pnl }),
                    Err(e) => out.log(format!("P&L: {e}")),
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    feed_stop.store(true, Ordering::SeqCst);
    for f in watched.values() {
        f.store(true, Ordering::SeqCst);
    }
    std::thread::sleep(Duration::from_millis(300)); // let feed threads drop their subscriptions
    client.disconnect();
    out.send(BrokerEvent::Disconnected("Disconnected.".into()));
}

/// (name shown in the depth panel, routing exchange used for the request)
const EXCH_QUOTES: [(&str, &str); 5] = [("NASDAQ", "ISLAND"), ("ARCA", "ARCA"), ("BATS", "BATS"), ("NYSE", "NYSE"), ("BEX", "BEX")];

type Flags = (Arc<AtomicBool>, Arc<AtomicBool>);

fn stopped(f: &Flags) -> bool {
    f.0.load(Ordering::SeqCst) || f.1.load(Ordering::SeqCst)
}

fn bar_time(t: &BarTimestamp) -> u64 {
    match t {
        BarTimestamp::DateTime(dt) => dt.unix_timestamp().max(0) as u64,
        BarTimestamp::Date(d) => d.midnight().assume_utc().unix_timestamp().max(0) as u64,
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn bar_size(tf: Tf) -> BarSize {
    match tf {
        Tf::S10 => BarSize::Sec10,
        Tf::M1 => BarSize::Min,
        Tf::M5 => BarSize::Min5,
        Tf::M15 => BarSize::Min15,
        Tf::H1 => BarSize::Hour,
        Tf::D1 => BarSize::Day,
    }
}

/// How far back to ask TWS for. `cached_age` is how old the newest cached bar is, when there is a usable cache.
fn history_duration(tf: Tf, cached_age: Option<u64>) -> ibapi::market_data::historical::Duration {
    let full = || match tf {
        Tf::S10 => 3600.seconds(),
        Tf::M1 => 1.days(),
        Tf::M5 => 3.days(),
        Tf::M15 => 5.days(),
        Tf::H1 => 2.weeks(),
        Tf::D1 => 3.months(),
    };
    let Some(age) = cached_age else { return full() };
    if age >= tf.window() {
        return full();
    }
    // Start one bar before the newest cached bar (it may have been unfinished), plus a margin.
    let secs = age + 2 * tf.secs();
    if tf == Tf::D1 {
        ((age / 86_400 + 2) as i32).days()
    } else if secs <= 86_400 {
        (secs.max(60) as i32).seconds()
    } else {
        (secs.div_ceil(86_400) as i32).days()
    }
}

/// Download history for the given timeframes. Bars already in the local cache are shown first and only
/// the missing recent part is requested from TWS.
fn history_feed(client: &Client, out: &Out, contract: &Contract, symbol: &str, id: u64, flags: &Flags, extended: bool, tfs: &[Tf]) {
    let hours = if extended { TradingHours::Extended } else { TradingHours::Regular };
    let mut cache = match Cache::open() {
        Ok(c) => Some(c),
        Err(e) => {
            out.log(format!("Bar cache unavailable ({e}); downloading everything."));
            None
        }
    };
    for &tf in tfs {
        if stopped(flags) {
            return;
        }
        let now = unix_now();
        let since = now.saturating_sub(tf.window());
        // Usable only if an earlier complete download reached back at least as far as we need now.
        let mut newest_cached = None;
        if let Some(db) = &cache {
            if db.covered_from(symbol, tf, extended).is_some_and(|from| from <= since) {
                let bars = db.load(symbol, tf, extended, since);
                newest_cached = bars.last().map(|b| b.t);
                if !bars.is_empty() {
                    out.send(BrokerEvent::Bars { id, tf, bars });
                }
            }
        }
        let age = newest_cached.map(|t| now.saturating_sub(t));
        let res = client
            .historical_data(contract, bar_size(tf))
            .duration(history_duration(tf, age))
            .what_to_show(WhatToShow::Trades)
            .trading_hours(hours)
            .fetch();
        match res {
            Ok(h) => {
                let bars: Vec<Candle> = h
                    .bars
                    .iter()
                    .map(|b| Candle { t: bar_time(&b.date), o: b.open, h: b.high, l: b.low, c: b.close, v: b.volume.unwrap_or(0.0) })
                    .collect();
                match cache.as_mut() {
                    Some(db) => {
                        if let Err(e) = db.store(symbol, tf, extended, &bars) {
                            out.log(format!("Bar cache write failed: {e}"));
                        }
                        if age.is_none_or(|a| a >= tf.window()) {
                            db.set_covered(symbol, tf, extended, since);
                        }
                        db.prune(symbol, tf, extended, now.saturating_sub(3 * tf.window()));
                        out.log(format!("{symbol} {}: {} bars downloaded{}", tf.label(), bars.len(), if age.is_some() { " (rest from cache)" } else { "" }));
                        out.send(BrokerEvent::Bars { id, tf, bars: db.load(symbol, tf, extended, since) });
                    }
                    None => out.send(BrokerEvent::Bars { id, tf, bars }),
                }
            }
            Err(e) => out.log(format!("{} history: {e}", tf.label())),
        }
    }
}

fn tick_feed(client: &Client, out: &Out, contract: &Contract, id: u64, flags: &Flags) {
    let trades = client.tick_by_tick(contract).all_last();
    let quotes = client.tick_by_tick(contract).bid_ask(IgnoreSize::No);
    if let Err(e) = &trades {
        out.log(format!("Trades stream: {e}"));
    }
    if let Err(e) = &quotes {
        out.log(format!("Quotes stream: {e}"));
    }
    while !stopped(flags) {
        if let Ok(sub) = &trades {
            for t in sub.try_iter_data() {
                match t {
                    Ok(t) => out.send(BrokerEvent::Trade { id, ts: t.time.unix_timestamp().max(0) as u64, price: t.price, size: t.size }),
                    Err(e) => out.log(format!("Trades stream: {e}")),
                }
            }
        }
        if let Ok(sub) = &quotes {
            for q in sub.try_iter_data() {
                match q {
                    Ok(q) => out.send(BrokerEvent::Quote {
                        id,
                        quote: Quote { bid: q.price_bid, ask: q.price_ask, bid_size: q.size_bid, ask_size: q.size_ask },
                    }),
                    Err(e) => out.log(format!("Quotes stream: {e}")),
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn exchange_quote_feed(client: &Client, out: &Out, symbol: &str, label: &str, route: &str, id: u64, flags: &Flags) {
    let contract = Contract::stock(symbol).on_exchange(route).build();
    let sub = match client.market_data(&contract).subscribe() {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("{label} quote: {e}"));
            return;
        }
    };
    let mut q = Quote::default();
    while !stopped(flags) {
        let mut changed = false;
        while let Some(item) = sub.try_next() {
            match item {
                Ok(SubscriptionItem::Data(t)) => {
                    let mut set = |tt: &TickType, v: f64, size: bool| {
                        match (tt, size) {
                            (TickType::Bid, false) => q.bid = v,
                            (TickType::Ask, false) => q.ask = v,
                            (TickType::BidSize, true) => q.bid_size = v,
                            (TickType::AskSize, true) => q.ask_size = v,
                            _ => return,
                        }
                        changed = true;
                    };
                    match &t {
                        TickTypes::Price(p) => set(&p.tick_type, p.price, false),
                        TickTypes::Size(z) => set(&z.tick_type, z.size, true),
                        TickTypes::PriceSize(ps) => {
                            set(&ps.price_tick_type, ps.price, false);
                            set(&ps.size_tick_type, ps.size, true);
                        }
                        _ => {}
                    }
                }
                Ok(SubscriptionItem::Notice(n)) => out.log(format!("{label} quote notice {}: {}", n.code, n.message)),
                Ok(_) => {}
                Err(e) => out.log(format!("{label} quote: {e}")),
            }
        }
        if changed {
            out.send(BrokerEvent::ExchQuote { id, exch: label.to_string(), quote: q });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One market scan (e.g. top % gainers on US stocks). Each Data item is the complete current list.
fn scan_feed(client: &Client, out: &Out, kind: usize, code: &str, min_price: f64, max_price: f64, rows: u16, stop: &Arc<AtomicBool>) {
    let mut sub = ibapi::scanner::ScannerSubscription::new("STK", code);
    sub.location_code = Some("STK.US.MAJOR".to_string());
    sub.number_of_rows = Some(rows.max(1));
    sub.above_price = Some(min_price);
    sub.below_price = Some(max_price);
    let subscription = match client.scanner_subscription(&sub) {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("Scan {code}: {e}"));
            return;
        }
    };
    while !stop.load(Ordering::SeqCst) {
        while let Some(item) = subscription.try_next() {
            match item {
                Ok(SubscriptionItem::Data(list)) => {
                    let rows = list
                        .iter()
                        .map(|d| ScanRow { rank: d.rank + 1, conid: d.contract.contract_id, symbol: d.contract.symbol.to_string() })
                        .collect();
                    out.send(BrokerEvent::Scan { kind, rows });
                }
                Ok(SubscriptionItem::Notice(n)) => out.log(format!("Scan {code} notice {}: {}", n.code, n.message)),
                Ok(_) => {}
                Err(e) => out.log(format!("Scan {code}: {e}")),
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Last price, previous close and volume of one scanner symbol (SMART routing).
fn scan_quote_feed(client: &Client, out: &Out, symbol: &str, flags: &Flags) {
    let contract = Contract::stock(symbol).build();
    let sub = match client.market_data(&contract).generic_ticks([ibapi::market_data::realtime::GenericTick::MISC_STATS, ibapi::market_data::realtime::GenericTick::SHORTABLE]).subscribe() {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("Scanner quote {symbol}: {e}"));
            return;
        }
    };
    let mut q = ScanQuote::default();
    while !stopped(flags) {
        let mut changed = false;
        while let Some(item) = sub.try_next() {
            if let Ok(SubscriptionItem::Data(t)) = item {
                let mut set = |tt: &TickType, v: f64| {
                    match tt {
                        TickType::Last | TickType::DelayedLast => q.last = v,
                        TickType::Close | TickType::DelayedClose => q.close = v,
                        TickType::Volume | TickType::DelayedVolume => q.volume = v,
                        TickType::AvgVolume => q.avg_volume = v,
                        TickType::ShortableShares => {
                            q.shortable = v;
                            q.shortable_known = true;
                        }
                        _ => return,
                    }
                    changed = true;
                };
                match &t {
                    TickTypes::Price(p) => set(&p.tick_type, p.price),
                    TickTypes::Size(z) => set(&z.tick_type, z.size),
                    TickTypes::PriceSize(ps) => set(&ps.price_tick_type, ps.price),
                    _ => {}
                }
            }
        }
        if changed {
            out.send(BrokerEvent::ScanQuote { symbol: symbol.to_string(), quote: q });
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Order id -> (symbol, still open).
type OrderBook = Arc<std::sync::Mutex<std::collections::HashMap<i32, (String, bool)>>>;

fn place_order(client: &Client, out: &Out, cfg: &Config, account: &str, book: &OrderBook, req: &OrderRequest) {
    // Last line of defence: orders only go to the paper port unless paper-only mode was switched off.
    if cfg.paper_only && !cfg.is_paper_port() {
        out.log("ORDER  refused: paper-only mode is on but the port is not a paper port");
        return;
    }
    let contract = Contract::stock(&req.symbol).build();
    let b = client.order(&contract);
    let b = match req.side {
        crate::orders::Side::Buy => b.buy(req.qty),
        crate::orders::Side::Sell => b.sell(req.qty),
    };
    let b = b.limit(req.limit).outside_rth().account(account.to_string());
    let b = if req.ioc { b.time_in_force(ibapi::orders::TimeInForce::ImmediateOrCancel) } else { b.day_order() };
    match b.submit() {
        Ok(id) => {
            if let Ok(mut m) = book.lock() {
                m.insert(id, (req.symbol.clone(), true));
            }
            out.send(BrokerEvent::OrderInfo { id, symbol: req.symbol.clone(), side: req.side.word().to_string(), qty: req.qty, limit: Some(req.limit), kind: if req.ioc { "LMT IOC".into() } else { "LMT".into() }, parent: 0 });
            out.log(format!("ORDER  #{id} {} {} {} @ {} limit{} sent to account {account}", req.side.word(), req.qty, req.symbol, req.limit, if req.ioc { " (IOC)" } else { "" }));
        }
        Err(e) => out.log(format!("ORDER  {} {} {} was not sent: {e}", req.side.word(), req.qty, req.symbol)),
    }
}

/// The first order (limit, stop, stop-limit or trailing stop) with an optional take-profit limit
/// and stop-limit linked to it, sent in one go.
fn place_bracket(client: &Client, out: &Out, cfg: &Config, account: &str, book: &OrderBook, req: &BracketRequest) {
    use crate::orders::EntryKind;
    use ibapi::orders::{Action, Order, OrderType, TimeInForce};
    if cfg.paper_only && !cfg.is_paper_port() {
        out.log("ORDER  refused: paper-only mode is on but the port is not a paper port");
        return;
    }
    let long = req.side == crate::orders::Side::Buy;
    let entry = req.kind.price();
    // Sanity: the stop must be on the losing side of the entry and the target on the winning side.
    let ok = req.qty >= 1.0
        && req.target.is_none_or(|t| if long { t > entry } else { t < entry })
        && req.stop.is_none_or(|s| if long { s < entry } else { s > entry });
    if !ok {
        out.log("ORDER  refused: the target or stop is on the wrong side of the entry");
        return;
    }
    let contract = Contract::stock(&req.symbol).build();
    let (entry_action, exit_action) = if long { (Action::Buy, Action::Sell) } else { (Action::Sell, Action::Buy) };
    let base = |action: Action| Order { action, total_quantity: req.qty, outside_rth: true, tif: TimeInForce::Day, account: account.to_string(), ..Default::default() };
    let has_children = req.target.is_some() || req.stop.is_some();
    let parent_id = client.next_order_id();
    let mut parent = Order { order_id: parent_id, transmit: !has_children, ..base(entry_action) };
    match req.kind {
        EntryKind::Limit(p) => {
            parent.order_type = Some(OrderType::Limit);
            parent.limit_price = Some(p);
        }
        EntryKind::Stop(p) => {
            parent.order_type = Some(OrderType::Stop);
            parent.aux_price = Some(p);
        }
        EntryKind::StopLimit { trigger, limit } => {
            parent.order_type = Some(OrderType::StopLimit);
            parent.aux_price = Some(trigger);
            parent.limit_price = Some(limit);
        }
        EntryKind::Trail { amount, initial } => {
            parent.order_type = Some(OrderType::TrailingStop);
            parent.aux_price = Some(amount);
            parent.trail_stop_price = Some(initial);
        }
    }
    let mut batch: Vec<(i32, Order)> = vec![(parent_id, parent)];
    let mut infos: Vec<BrokerEvent> = Vec::new();
    let exit_side = if long { crate::orders::Side::Sell } else { crate::orders::Side::Buy };
    let first_limit = match req.kind {
        EntryKind::Limit(p) => Some(p),
        EntryKind::StopLimit { limit, .. } => Some(limit),
        _ => None,
    };
    infos.push(BrokerEvent::OrderInfo { id: parent_id, symbol: req.symbol.clone(), side: req.side.word().to_string(), qty: req.qty, limit: first_limit.or(Some(entry)), kind: req.kind.label().to_string(), parent: 0 });
    let mut stop_limit = None;
    // Both exits sit in one OCA group that reduces the other when one fills, with the block that routes one
    // at a time. TWS would put them in a group by itself, but a non-blocking one: a target and a stop that
    // trigger together can both execute and leave a short position.
    let oca = if req.target.is_some() && req.stop.is_some() { Some(format!("TD{parent_id}")) } else { None };
    let in_oca = |mut o: Order| {
        if let Some(g) = &oca {
            o.oca_group = g.clone();
            o.oca_type = ibapi::orders::OcaType::ReduceWithBlock;
        }
        o
    };
    let mut leg_ids: (Option<(i32, f64)>, Option<(i32, f64)>) = (None, None);
    if let Some(t) = req.target {
        let id = client.next_order_id();
        batch.push((id, in_oca(Order { order_id: id, parent_id, order_type: Some(OrderType::Limit), limit_price: Some(t), transmit: false, ..base(exit_action) })));
        leg_ids.0 = Some((id, t));
        infos.push(BrokerEvent::OrderInfo { id, symbol: req.symbol.clone(), side: exit_side.word().to_string(), qty: req.qty, limit: Some(t), kind: "LMT TARGET".into(), parent: parent_id });
    }
    if let Some(sp) = req.stop {
        let id = client.next_order_id();
        let slack = req.stop_slack.max(0.0);
        let lim = (if long { sp - slack } else { sp + slack }).max(0.0001);
        stop_limit = Some(lim);
        batch.push((id, in_oca(Order { order_id: id, parent_id, order_type: Some(OrderType::StopLimit), aux_price: Some(sp), limit_price: Some(lim), transmit: false, ..base(exit_action) })));
        leg_ids.1 = Some((id, sp));
        infos.push(BrokerEvent::OrderInfo { id, symbol: req.symbol.clone(), side: exit_side.word().to_string(), qty: req.qty, limit: Some(sp), kind: "STP LMT".into(), parent: parent_id });
    }
    // The last order of the batch releases the whole group.
    if has_children {
        if let Some(last) = batch.last_mut() {
            last.1.transmit = true;
        }
    }
    let ids: Vec<i32> = batch.iter().map(|b| b.0).collect();
    let refs: Vec<(i32, &Contract, &Order)> = batch.iter().map(|(id, o)| (*id, &contract, o)).collect();
    match client.submit_orders(refs) {
        Ok(()) => {
            if let Ok(mut m) = book.lock() {
                for id in &ids {
                    m.insert(*id, (req.symbol.clone(), true));
                }
            }
            if let Ok(mut m) = legs().lock() {
                for (id, o) in &batch {
                    m.insert(*id, (contract.clone(), o.clone()));
                }
            }
            for i in infos {
                out.send(i);
            }
            out.send(BrokerEvent::BracketSent(BracketLegs { symbol: req.symbol.clone(), side: req.side, qty: req.qty, entry: (parent_id, entry), target: leg_ids.0, stop: leg_ids.1 }));
            out.log(format!("ORDER  #{:?} {} {} {} {} target {:?} stop {:?} (stop limit {:?}) sent to account {account}", ids, req.side.word(), req.qty, req.symbol, req.kind.label(), req.target, req.stop, stop_limit));
        }
        Err(e) => out.log(format!("ORDER  {} was not sent: {e}", req.symbol)),
    }
}

fn order_feed(client: &Client, out: &Out, stop: &Arc<AtomicBool>, book: &OrderBook) {
    use ibapi::orders::OrderUpdate;
    let sub = match client.order_update_stream() {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("Order updates unavailable: {e}"));
            return;
        }
    };
    while !stop.load(Ordering::SeqCst) {
        while let Some(item) = sub.try_next() {
            match item {
                Ok(SubscriptionItem::Data(OrderUpdate::OrderStatus(st))) => {
                    let terminal = st.status.is_terminal();
                    let symbol = match book.lock() {
                        Ok(mut m) => match m.get_mut(&st.order_id) {
                            Some(e) => {
                                e.1 = !terminal;
                                e.0.clone()
                            }
                            None => String::new(),
                        },
                        Err(_) => String::new(),
                    };
                    out.send(BrokerEvent::OrderStatus { id: st.order_id, symbol, status: format!("{:?}", st.status), filled: st.filled, remaining: st.remaining, avg_price: st.average_fill_price, terminal });
                }
                Ok(SubscriptionItem::Data(OrderUpdate::OpenOrder(d))) => {
                    if !d.order_state.warning_text.is_empty() || !d.order_state.reject_reason.is_empty() {
                        out.log(format!("ORDER  #{} {} TWS says: {} {}", d.order.order_id, d.contract.symbol, d.order_state.warning_text, d.order_state.reject_reason));
                    }
                    if let Ok(mut m) = book.lock() {
                        m.entry(d.order.order_id).or_insert((d.contract.symbol.to_string(), true));
                    }
                    // Keep TWS's own copy of an order (its OCA group and type as TWS holds them): a change
                    // must be sent back with the group unchanged, or TWS refuses it ("OCA group revision is not allowed").
                    // Every working order is kept, so any of them can be changed from the Orders tab.
                    if let Ok(mut m) = legs().lock() {
                        m.insert(d.order.order_id, (d.contract.clone(), d.order.clone()));
                    }
                    let side = format!("{:?}", d.order.action).to_uppercase();
                    let side = if side.starts_with("BUY") { "BUY".to_string() } else { "SELL".to_string() };
                    let kind = d.order.order_type.as_ref().map(|t| format!("{t:?}")).unwrap_or_default();
                    let kind = if kind.to_uppercase().starts_with("LIMIT") { "LMT".to_string() } else { kind.to_uppercase() };
                    // A stop's price is its trigger, not the limit behind it.
                    let shown = match d.order.order_type.as_ref() {
                        Some(ibapi::orders::OrderType::Stop) | Some(ibapi::orders::OrderType::StopLimit) => d.order.aux_price,
                        _ => d.order.limit_price,
                    };
                    out.send(BrokerEvent::OrderInfo { id: d.order.order_id, symbol: d.contract.symbol.to_string(), side, qty: d.order.total_quantity, limit: shown, kind, parent: d.order.parent_id });
                }
                Ok(SubscriptionItem::Data(OrderUpdate::ExecutionData(e))) => {
                    out.log(format!("FILL   #{} {} {} {} @ {}  exec {}", e.execution.order_id, e.contract.symbol, if matches!(e.execution.side, ibapi::orders::ExecutionSide::Sold) { "SOLD" } else { "BOUGHT" }, e.execution.shares, e.execution.price, e.execution.execution_id));
                    out.send(fill_event(&e, false))
                }
                Ok(SubscriptionItem::Data(OrderUpdate::CommissionAndFeesReport(c))) => {
                    out.log(format!("FEES   exec {} ${:.2} realized {:?}", c.execution_id, c.commission_and_fees, c.realized_pnl));
                    out.send(BrokerEvent::Commission { exec_id: c.execution_id, amount: c.commission_and_fees, realized: c.realized_pnl.filter(|v| v.is_finite() && v.abs() < 1e12) });
                }
                Ok(SubscriptionItem::Notice(n)) => out.log(format!("ORDER  TWS notice: {n:?}")),
                Err(e) => out.log(format!("ORDER  update stream: {e}")),
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Commissions of the executions already done today (so the banner is right after a restart).
fn todays_commissions(client: &Client, out: &Out, account: &str) {
    use ibapi::orders::{ExecutionFilter, Executions};
    let filter = ExecutionFilter { account: account.to_string(), ..Default::default() };
    let sub = match client.executions(filter) {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("Today's executions unavailable: {e}"));
            return;
        }
    };
    for item in sub.iter() {
        match item {
            Ok(SubscriptionItem::Data(Executions::ExecutionData(e))) => out.send(fill_event(&e, true)),
            Ok(SubscriptionItem::Data(Executions::CommissionAndFeesReport(c))) => {
                out.send(BrokerEvent::Commission { exec_id: c.execution_id, amount: c.commission_and_fees, realized: c.realized_pnl.filter(|v| v.is_finite() && v.abs() < 1e12) });
            }
            _ => {}
        }
    }
}

fn fill_event(e: &ibapi::orders::ExecutionData, replay: bool) -> BrokerEvent {
    BrokerEvent::Fill {
        order_id: e.execution.order_id,
        exec_id: e.execution.execution_id.clone(),
        symbol: e.contract.symbol.to_string(),
        sell: matches!(e.execution.side, ibapi::orders::ExecutionSide::Sold),
        shares: e.execution.shares,
        price: e.execution.price,
        exchange: e.execution.exchange.clone(),
        time: exec_time(&e.execution),
        perm_id: e.execution.perm_id,
        replay,
    }
}

/// When an execution happened, as unix seconds (the time of receipt if TWS's text cannot be read).
fn exec_time(x: &ibapi::orders::Execution) -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match x.time_parsed() {
        Some(ibapi::WireTime::Utc(t)) => u64::try_from(t.unix_timestamp()).unwrap_or(now),
        Some(ibapi::WireTime::Zoned { local, zone }) => crate::timefmt::wall_to_unix(local.assume_utc().unix_timestamp(), &zone).unwrap_or(now),
        _ => now,
    }
}

fn position_feed(client: &Client, out: &Out, stop: &Arc<AtomicBool>, account: &str) {
    use ibapi::accounts::PositionUpdate;
    let sub = match client.positions() {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("Positions unavailable: {e}"));
            return;
        }
    };
    while !stop.load(Ordering::SeqCst) {
        while let Some(item) = sub.try_next() {
            if let Ok(SubscriptionItem::Data(PositionUpdate::Position(p))) = item {
                if p.account == account {
                    out.send(BrokerEvent::Position { symbol: p.contract.symbol.to_string(), qty: p.position, avg_cost: p.average_cost });
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn op(o: &DepthOperation) -> Option<Op> {
    match o {
        DepthOperation::Insert => Some(Op::Insert),
        DepthOperation::Update => Some(Op::Update),
        DepthOperation::Delete => Some(Op::Delete),
        DepthOperation::Unknown(_) => None,
    }
}

/// With TRADEDECK_TRACE=1, every depth message is appended to `depth-trace.log` in the
/// config directory (first 20,000 lines), so a missing exchange can be diagnosed from the raw stream.
struct Trace(Option<std::fs::File>, usize);

impl Trace {
    fn new() -> Self {
        if std::env::var_os("TRADEDECK_TRACE").is_none() {
            return Trace(None, 0);
        }
        let path = dirs::config_dir().map(|d| d.join("tradedeck").join("depth-trace.log"));
        let file = path.and_then(|p| {
            std::fs::create_dir_all(p.parent()?).ok()?;
            std::fs::OpenOptions::new().create(true).append(true).open(p).ok()
        });
        Trace(file, 0)
    }
    fn line(&mut self, text: String) {
        use std::io::Write;
        if let Some(f) = &mut self.0 {
            if self.1 < 20_000 {
                self.1 += 1;
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
                let _ = writeln!(f, "{t} {text}");
            }
        }
    }
}

fn depth_feed(client: &Client, out: &Out, contract: &Contract, id: u64, flags: &Flags) {
    let sub = match client.market_depth(contract, 10).smart_depth(SmartDepth::Yes).subscribe() {
        Ok(s) => s,
        Err(e) => {
            out.log(format!("Market depth: {e}"));
            return;
        }
    };
    let mut book = Book::default();
    let mut trace = Trace::new();
    trace.line(format!("--- depth feed start id={id} contract={} ---", contract.symbol));
    while !stopped(flags) {
        let mut changed = false;
        while let Some(item) = sub.try_next() {
            let item = match item {
                Ok(i) => i,
                Err(e) => {
                    out.log(format!("Market depth: {e}"));
                    continue;
                }
            };
            match item {
                SubscriptionItem::Data(MarketDepths::MarketDepthL2(r)) => {
                    trace.line(format!("L2 {:?} {:?} pos={} {} {} {} smart={}", r.operation, r.side, r.position, r.market_maker, r.price, r.size, r.is_smart_depth));
                    if let Some(o) = op(&r.operation) {
                        book.apply(r.side == DepthSide::Bid, o, r.position.max(0) as usize, Level { price: r.price, size: r.size, exch: r.market_maker });
                        changed = true;
                    }
                }
                SubscriptionItem::Data(MarketDepths::MarketDepth(r)) => {
                    trace.line(format!("L1 {:?} {:?} pos={} {} {}", r.operation, r.side, r.position, r.price, r.size));
                    if let Some(o) = op(&r.operation) {
                        book.apply(r.side == DepthSide::Bid, o, r.position.max(0) as usize, Level { price: r.price, size: r.size, exch: String::new() });
                        changed = true;
                    }
                }
                SubscriptionItem::Data(MarketDepths::Reset) => {
                    book.clear();
                    changed = true;
                }
                SubscriptionItem::Data(MarketDepths::Reroute(_)) => out.log("Depth: TWS asked to reroute this request (not supported yet)."),
                // TWS names the exchanges that feed the depth stream in a notice (code 2152).
                SubscriptionItem::Notice(n) => {
                    trace.line(format!("NOTICE {} {}", n.code, n.message));
                    out.log(format!("Depth notice {}: {}", n.code, n.message))
                }
                // Items were dropped: the book may be stale, so start it again from the next updates.
                SubscriptionItem::Gap(_) => {
                    trace.line("GAP".into());
                    out.log("Depth: updates were missed, book cleared.");
                    book.clear();
                    changed = true;
                }
                #[allow(unreachable_patterns)]
                _ => {}
            }
        }
        if changed {
            out.send(BrokerEvent::Depth { id, book: book.clone() });
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

// ---------------------------------------------------------------------------
// Simulated feed (set TRADEDECK_SIM=1). Produces the same events as the real broker
// so the charts, depth and tape can be judged when the market is closed or TWS is
// not available. Data is random and has nothing to do with any real instrument.
// ---------------------------------------------------------------------------

pub fn simulate(cfg: Config, wake: impl Fn() + Send + Sync + 'static) -> BrokerHandle {
    use crate::demo::Rng;
    let (tx, rx) = mpsc::channel();
    let (ctx, crx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let out = Out { tx, wake: Arc::new(wake) };
    std::thread::spawn(move || {
        out.send(BrokerEvent::Connecting);
        out.send(BrokerEvent::Connected { accounts: vec!["DUSIM000".into()], account: "DUSIM000".into(), server_time: "simulated".into() });
        out.send(BrokerEvent::NetLiquidation(52_480.25));
        out.send(BrokerEvent::BuyingPower(209_921.0));
        out.send(BrokerEvent::Pnl { daily: Some(312.4), unrealized: Some(180.0), realized: Some(132.4) });
        out.log("SIMULATED feed: data is random.");
        let mut id = 0u64;
        let mut symbol = cfg.symbol.clone();
        let mut rng = Rng::new(99);
        let mut price = 5.70_f64;
        let mut scale = 1.0_f64;
        let mut started = true;
        let mut scan_t = 0u32;
        let mut sim_n = 0u64;
        let mut sim_order_id = 0i32;
        let mut sim_working: Vec<(i32, String, f64)> = Vec::new();
        let mut sim_pos: std::collections::HashMap<String, (f64, f64)> = std::collections::HashMap::new();
        let mut sim_burst: Option<(usize, u32)> = None;
        let mut sim_px: Vec<f64> = crate::demo::SCAN.iter().map(|(_, chg, _, _)| 2.0 * (1.0 + chg / 100.0)).collect();
        let mut sim_vol: Vec<f64> = crate::demo::SCAN.iter().map(|(_, _, rvol, _)| rvol * 400_000.0).collect();
        let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        while !stop2.load(Ordering::SeqCst) {
            while let Ok(cmd) = crx.try_recv() {
                match cmd {
                    Command::SetSymbol(s) => {
                        symbol = s.trim().to_uppercase();
                        started = true;
                    }
                    // Simulated broker: every order fills at once at its limit price.
                    Command::Order(req) => {
                        sim_order_id += 1;
                        let signed = if req.side == crate::orders::Side::Buy { req.qty } else { -req.qty };
                        let e = sim_pos.entry(req.symbol.clone()).or_insert((0.0, 0.0));
                        let new_qty = e.0 + signed;
                        if signed > 0.0 && new_qty > 0.0 {
                            e.1 = (e.0 * e.1 + signed * req.limit) / new_qty;
                        }
                        e.0 = new_qty;
                        let (q, a) = *e;
                        out.log(format!("ORDER  #{sim_order_id} {} {} {} @ {} limit sent (simulated)", req.side.word(), req.qty, req.symbol, req.limit));
                        out.send(BrokerEvent::OrderInfo { id: sim_order_id, symbol: req.symbol.clone(), side: req.side.word().to_string(), qty: req.qty, limit: Some(req.limit), kind: if req.ioc { "LMT IOC".into() } else { "LMT".into() }, parent: 0 });
                        // The simulator fills in three parts on different exchanges, like a real order often does.
                        let comm = (req.qty * 0.005).max(1.0);
                        let realized = (req.side == crate::orders::Side::Sell).then(|| (req.limit - a) * req.qty - comm);
                        let part = (req.qty / 3.0).floor().max(1.0);
                        let mut left = req.qty;
                        for (k, ex) in ["ARCA", "DRCTEDGE", "BYX"].iter().enumerate() {
                            let n = if k == 2 { left } else { part.min(left) };
                            if n <= 0.0 {
                                break;
                            }
                            left -= n;
                            let eid = format!("sim{sim_order_id}.{k}.01.01");
                            out.send(BrokerEvent::Fill { order_id: sim_order_id, exec_id: eid.clone(), symbol: req.symbol.clone(), sell: req.side == crate::orders::Side::Sell, shares: n, price: req.limit, exchange: ex.to_string(), time: crate::burst::now_secs() as u64, perm_id: 0, replay: false });
                            out.send(BrokerEvent::Commission { exec_id: eid, amount: comm * n / req.qty, realized: realized.map(|r| r * n / req.qty) });
                        }
                        out.send(BrokerEvent::OrderStatus { id: sim_order_id, symbol: req.symbol.clone(), status: "Filled".into(), filled: req.qty, remaining: 0.0, avg_price: Some(req.limit), terminal: true });
                        out.send(BrokerEvent::Position { symbol: req.symbol, qty: q, avg_cost: a });
                    }
                    Command::Bracket(req) => {
                        use crate::orders::{EntryKind, Side};
                        let exit = if req.side == Side::Buy { Side::Sell } else { Side::Buy };
                        let pid = sim_order_id + 1;
                        sim_order_id += 1;
                        let entry = req.kind.price();
                        out.send(BrokerEvent::OrderInfo { id: pid, symbol: req.symbol.clone(), side: req.side.word().to_string(), qty: req.qty, limit: Some(entry), kind: req.kind.label().to_string(), parent: 0 });
                        let mut kids = Vec::new();
                        for (px, kind) in [(req.target, "LMT TARGET"), (req.stop, "STP LMT")] {
                            if let Some(px) = px {
                                sim_order_id += 1;
                                out.send(BrokerEvent::OrderInfo { id: sim_order_id, symbol: req.symbol.clone(), side: exit.word().to_string(), qty: req.qty, limit: Some(px), kind: kind.into(), parent: pid });
                                kids.push(sim_order_id);
                            }
                        }
                        out.log(format!("ORDER  #{pid} {} {} {} {} target {:?} stop {:?} sent (simulated)", req.side.word(), req.qty, req.symbol, req.kind.label(), req.target, req.stop));
                        out.send(BrokerEvent::BracketSent(BracketLegs {
                            symbol: req.symbol.clone(),
                            side: req.side,
                            qty: req.qty,
                            entry: (pid, entry),
                            target: req.target.map(|t| (kids[0], t)),
                            stop: req.stop.map(|s| (*kids.last().unwrap(), s)),
                        }));
                        // Limit entries fill at once; other types stay working in the simulator.
                        if matches!(req.kind, EntryKind::Limit(_)) {
                            let signed = if req.side == Side::Buy { req.qty } else { -req.qty };
                            let e = sim_pos.entry(req.symbol.clone()).or_insert((0.0, 0.0));
                            let new_qty = e.0 + signed;
                            if signed > 0.0 && new_qty > 0.0 {
                                e.1 = (e.0 * e.1 + signed * entry) / new_qty;
                            }
                            e.0 = new_qty;
                            let (q, a) = *e;
                            out.send(BrokerEvent::Fill { order_id: pid, exec_id: format!("sim{pid}"), symbol: req.symbol.clone(), sell: req.side == Side::Sell, shares: req.qty, price: entry, exchange: "SIM".into(), time: crate::burst::now_secs() as u64, perm_id: 0, replay: false });
                            out.send(BrokerEvent::Commission { exec_id: format!("sim{pid}"), amount: (req.qty * 0.005).max(1.0), realized: None });
                            out.send(BrokerEvent::OrderStatus { id: pid, symbol: req.symbol.clone(), status: "Filled".into(), filled: req.qty, remaining: 0.0, avg_price: Some(entry), terminal: true });
                            out.send(BrokerEvent::Position { symbol: req.symbol.clone(), qty: q, avg_cost: a });
                        } else {
                            out.send(BrokerEvent::OrderStatus { id: pid, symbol: req.symbol.clone(), status: "Submitted".into(), filled: 0.0, remaining: req.qty, avg_price: None, terminal: false });
                            sim_working.push((pid, req.symbol.clone(), req.qty));
                        }
                        for id in kids {
                            out.send(BrokerEvent::OrderStatus { id, symbol: req.symbol.clone(), status: "Submitted".into(), filled: 0.0, remaining: req.qty, avg_price: None, terminal: false });
                            sim_working.push((id, req.symbol.clone(), req.qty));
                        }
                    }
                    Command::ModifyOrder { id, price, qty } => {
                        out.log(format!("ORDER  #{id} changed: price {price:?} qty {qty:?} (simulated)"));
                    }
                    Command::CancelOrder(id) => {
                        if let Some(i) = sim_working.iter().position(|w| w.0 == id) {
                            let (id, s, q) = sim_working.remove(i);
                            out.send(BrokerEvent::OrderStatus { id, symbol: s, status: "Cancelled".into(), filled: 0.0, remaining: q, avg_price: None, terminal: true });
                        }
                    }
                    Command::CancelOrders(sym) => {
                        let (mine, rest): (Vec<_>, Vec<_>) = sim_working.drain(..).partition(|(_, s, _)| *s == sym);
                        sim_working = rest;
                        if mine.is_empty() {
                            out.log(format!("ORDER  no open orders in {sym} to cancel (simulated)"));
                        }
                        for (id, s, q) in mine {
                            out.send(BrokerEvent::OrderStatus { id, symbol: s, status: "Cancelled".into(), filled: 0.0, remaining: q, avg_price: None, terminal: true });
                        }
                    }
                    _ => {}
                }
            }
            if scan_t == 0 {
                for (k, off) in [0usize, 3, 7, 11, 15].iter().enumerate() {
                    let names = crate::demo::SCAN;
                    let rows = (0..8).map(|r| { let (sy, _, _, _) = names[(off + r * 2) % names.len()]; ScanRow { rank: r as i32 + 1, conid: ((off + r * 2) % names.len()) as i32 + 100, symbol: sy.to_string() } }).collect();
                    out.send(BrokerEvent::Scan { kind: k, rows });
                }
            }
            // Quotes for every scanner symbol each loop: slow drift and steady volume, plus a
            // short burst in one symbol every so often so the burst detector has something to find.
            sim_n += 1;
            let nsym = crate::demo::SCAN.len();
            if sim_n >= 120 && (sim_n - 120) % 130 == 0 {
                sim_burst = Some(((sim_n as usize / 130) % nsym, 60));
            }
            for (i, (sy, chg, rvol, _)) in crate::demo::SCAN.iter().enumerate() {
                let _ = (chg, rvol);
                let bursting = matches!(sim_burst, Some((bi, left)) if bi == i && left > 0);
                sim_px[i] *= 1.0 + (rng.next() - 0.5) * 0.0004 + if bursting { 0.0012 } else { 0.0 };
                sim_vol[i] += (10.0 + (i % 6) as f64 * 400.0) * 0.35 + if bursting { 20_000.0 } else { 0.0 };
                out.send(BrokerEvent::ScanQuote { symbol: sy.to_string(), quote: ScanQuote { last: sim_px[i], close: 2.0, volume: sim_vol[i], avg_volume: 400_000.0, shortable: 150_000.0 * (1.0 + rvol), shortable_known: true } });
            }
            if let Some((bi, left)) = sim_burst {
                sim_burst = if left > 1 { Some((bi, left - 1)) } else { None };
            }
            scan_t = (scan_t + 1) % 40;
            if started {
                started = false;
                id += 1;
                // OMSW reproduces a sub-dollar stock whose best bid/ask come from exchanges without depth.
                (price, scale) = if symbol == "OMSW" { (0.8750, 0.875 / 5.70) } else { (5.70, 1.0) };
                out.send(BrokerEvent::FeedStarted { id, symbol: symbol.clone() });
                for (tf, n, vol, drift) in [(Tf::M1, 90, 0.05, 0.002), (Tf::M5, 60, 0.09, 0.004), (Tf::M15, 80, 0.12, 0.005), (Tf::H1, 80, 0.2, 0.008), (Tf::D1, 60, 0.35, 0.01), (Tf::S10, 120, 0.02, 0.0008)] {
                    let mut bars = crate::demo::candles(n, 11 + n as u64, price, vol * scale, drift * scale);
                    let end = now() / tf.secs() * tf.secs();
                    let len = bars.len() as u64;
                    for (i, b) in bars.iter_mut().enumerate() {
                        b.t = end - (len - i as u64) * tf.secs();
                        b.v *= 10_000.0;
                    }
                    out.send(BrokerEvent::Bars { id, tf, bars });
                }
            }
            // a burst of trades, then a refreshed quote and book
            let tick = if scale < 1.0 { 0.0001 } else { 0.01 };
            for _ in 0..(1 + (rng.next() * 3.0) as usize) {
                price = ((price + (rng.next() - 0.5) * 0.02 * scale) / tick).round() * tick;
                let big = rng.next() > 0.93;
                let size = if big { 2000.0 + rng.next() * 3000.0 } else { 100.0 * (1.0 + (rng.next() * 6.0).floor()) };
                out.send(BrokerEvent::Quote { id, quote: Quote { bid: price - tick, ask: price + tick, bid_size: if scale < 1.0 { 23_200.0 } else { 1500.0 }, ask_size: 900.0 } });
                let side_price = if rng.next() > 0.5 { price + tick } else { price - tick };
                out.send(BrokerEvent::Trade { id, ts: now(), price: side_price, size });
            }
            let mut book = Book::default();
            let exch: &[&str] = if scale < 1.0 { &["DRCTEDGE", "MEMX", "T24X"] } else { &["NSDQ", "ARCA", "IEX", "EDGX", "BATS", "MEMX"] };
            let n_rows = if scale < 1.0 { 3 } else { 8 };
            for i in 0..n_rows {
                let lvl = (i / 2) as f64 * 0.01 * if scale < 1.0 { 0.1 } else { 1.0 } + if scale < 1.0 { 0.0003 } else { 0.0 };
                let e = |r: f64| exch[(r * exch.len() as f64) as usize % exch.len()].to_string();
                book.apply(true, Op::Insert, i, Level { price: price - tick - lvl, size: 100.0 * (1.0 + (rng.next() * 20.0).floor()), exch: e(rng.next()) });
                book.apply(false, Op::Insert, i, Level { price: price + tick + lvl, size: 100.0 * (1.0 + (rng.next() * 20.0).floor()), exch: e(rng.next()) });
            }
            if scale < 1.0 {
                out.send(BrokerEvent::ExchQuote { id, exch: "ARCA".into(), quote: Quote { bid: price - tick, ask: price + tick, bid_size: 100.0, ask_size: 800.0 } });
                out.send(BrokerEvent::ExchQuote { id, exch: "NASDAQ".into(), quote: Quote { bid: price - tick * 6.0, ask: price + tick * 52.0, bid_size: 500.0, ask_size: 1000.0 } });
            }
            out.send(BrokerEvent::Depth { id, book });
            std::thread::sleep(Duration::from_millis(350));
        }
        out.send(BrokerEvent::Disconnected("Disconnected.".into()));
    });
    BrokerHandle { stop, events: rx, commands: ctx }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_request_is_only_the_missing_part_when_cached() {
        assert_eq!(history_duration(Tf::M1, None).to_string(), "1 D");
        assert_eq!(history_duration(Tf::M1, Some(600)).to_string(), "720 S"); // 10 min old + 2 bars
        assert_eq!(history_duration(Tf::M1, Some(3 * 3600)).to_string(), "10920 S");
        assert_eq!(history_duration(Tf::M5, Some(2 * 86_400)).to_string(), "3 D");
        assert_eq!(history_duration(Tf::D1, Some(3 * 86_400)).to_string(), "5 D");
        // cache older than the window: download the whole window again
        assert_eq!(history_duration(Tf::M1, Some(2 * 86_400)).to_string(), "1 D");
        assert_eq!(history_duration(Tf::D1, Some(200 * 86_400)).to_string(), "3 M");
    }
}

#[cfg(test)]
mod leg_tests {
    use super::*;
    use ibapi::orders::{Order, OrderType};

    #[test]
    fn moving_a_stop_limit_keeps_its_gap() {
        let o = Order { order_type: Some(OrderType::StopLimit), aux_price: Some(5.00), limit_price: Some(4.95), transmit: false, ..Default::default() };
        let n = revised(&o, Some(5.20), None).unwrap();
        assert_eq!(n.aux_price, Some(5.20));
        assert!((n.limit_price.unwrap() - 5.15).abs() < 1e-9);
        assert!(n.transmit);
    }

    #[test]
    fn moving_a_limit_changes_only_the_limit() {
        let o = Order { order_type: Some(OrderType::Limit), limit_price: Some(6.0), ..Default::default() };
        assert_eq!(revised(&o, Some(6.3), None).unwrap().limit_price, Some(6.3));
        let t = Order { order_type: Some(OrderType::TrailingStop), ..Default::default() };
        assert!(revised(&t, Some(1.0), None).is_none());
    }
}
