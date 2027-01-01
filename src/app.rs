//! Window layout and the settings screen.

use crate::orders::Side;
use crate::broker::{self, BrokerEvent, BrokerHandle};
use crate::config::{Config, DataKind, PRESETS};
use crate::chart::{chart_card, panel_header, Annot, ChartCtl, ChartView, Draft, Pending, Tool, TradeEnv, TradeUi};
use crate::demo;
use crate::layout::Layout;
use crate::market::{Market, Quote, TapeSide, Tf};
use crate::model::Candle;
use crate::theme::*;
use eframe::egui;
use egui::{Align2, FontId, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};

#[derive(PartialEq, Clone, Copy)]
enum SettingsPage {
    Connection,
    MarketData,
    Scanner,
    Bursts,
    Orders,
    Keymaps,
    Interface,
}

impl SettingsPage {
    const ALL: [(SettingsPage, &'static str); 7] = [
        (SettingsPage::Connection, "Connection"),
        (SettingsPage::MarketData, "Market data"),
        (SettingsPage::Scanner, "Scanner"),
        (SettingsPage::Bursts, "Bursts"),
        (SettingsPage::Orders, "Orders"),
        (SettingsPage::Keymaps, "Keymaps"),
        (SettingsPage::Interface, "Interface"),
    ];
}

#[derive(PartialEq, Clone, Copy)]
enum Screen {
    Workspace,
    Settings,
}

#[derive(PartialEq, Clone, Copy)]
enum BottomTab {
    Trades,
    Summary,
    Log,
}

#[derive(Clone, PartialEq)]
enum Conn {
    Off,
    Connecting,
    On,
    Failed(String),
}

#[derive(Default)]
struct Account {
    id: String,
    net_liq: Option<f64>,
    buying_power: Option<f64>,
    /// Cash moved by fills since TWS last reported buying power (buys spend it, sells give it back at once).
    cash_delta: f64,
    daily: Option<f64>,
    unrealized: Option<f64>,
    realized: Option<f64>,
    /// Commissions and fees of today's executions, and the total.
    commissions: f64,
    /// Per-order figures for the Orders tab, taken from TWS's own execution reports: the commission and the
    /// realized P&L (net of commissions) of each execution, and the order each execution belongs to.
    exec_comm: std::collections::HashMap<String, f64>,
    exec_pnl: std::collections::HashMap<String, f64>,
    exec_order: std::collections::HashMap<String, i32>,
    /// Shares and exact price of each execution of this session, for the average price of an order.
    exec_fill: std::collections::HashMap<String, (f64, f64)>,
    order_pnl: std::collections::HashMap<i32, f64>,
    order_comm: std::collections::HashMap<i32, f64>,
}

/// Executions are identified without their revision suffix: TWS re-sends a corrected execution under the same id
/// with a higher revision (`0000e0d5.6761a3b2.01.01` -> `...01.02`), and it must count once.
fn exec_key(id: &str) -> String {
    let parts: Vec<&str> = id.split('.').collect();
    if parts.len() >= 4 { parts[..parts.len() - 1].join(".") } else { id.to_string() }
}

impl Account {
    /// Adds up the executions of one order. Figures come from TWS; nothing is calculated here.
    fn refresh_order(&mut self, oid: i32) {
        let execs: Vec<&String> = self.exec_order.iter().filter(|(_, o)| **o == oid).map(|(e, _)| e).collect();
        let comm: f64 = execs.iter().filter_map(|e| self.exec_comm.get(*e)).sum();
        self.order_comm.insert(oid, comm);
        let pnls: Vec<f64> = execs.iter().filter_map(|e| self.exec_pnl.get(*e).copied()).collect();
        if pnls.is_empty() {
            self.order_pnl.remove(&oid);
        } else {
            self.order_pnl.insert(oid, pnls.iter().sum());
        }
    }

    /// Commission and fees (and, on a closing execution, the realized P&L) of one execution. A later report for the
    /// same execution replaces the earlier one.
    fn on_commission(&mut self, exec_id: &str, amount: f64, realized: Option<f64>) {
        let key = exec_key(exec_id);
        self.exec_comm.insert(key.clone(), amount);
        self.commissions = self.exec_comm.values().sum();
        match realized {
            Some(v) => {
                self.exec_pnl.insert(key.clone(), v);
            }
            None => {
                self.exec_pnl.remove(&key);
            }
        }
        if let Some(&oid) = self.exec_order.get(&key) {
            self.refresh_order(oid);
        }
    }

    /// Records which order an execution of this session belongs to.
    fn on_fill(&mut self, order_id: i32, exec_id: &str, shares: f64, price: f64) {
        let key = exec_key(exec_id);
        // A corrected execution replaces the first report of it.
        self.exec_fill.insert(key.clone(), (shares, price));
        if self.exec_order.contains_key(&key) {
            return;
        }
        self.exec_order.insert(key, order_id);
        self.refresh_order(order_id);
    }

    /// Shares filled and their average price (no commissions), from the order's own executions.
    fn order_fill(&self, oid: i32) -> Option<(f64, f64)> {
        let (mut sh, mut notional) = (0.0, 0.0);
        for (e, o) in &self.exec_order {
            if *o == oid {
                if let Some((s, p)) = self.exec_fill.get(e) {
                    sh += s;
                    notional += s * p;
                }
            }
        }
        (sh > 0.0).then(|| (sh, notional / sh))
    }

    /// The average price of an order's fills with its commissions in it: higher than the fills for a buy, lower for a
    /// sell (what the shares really cost or brought in). Falls back on TWS's order-status average.
    fn order_avg_net(&self, oid: i32, sell: bool, filled: f64, status_avg: Option<f64>) -> Option<f64> {
        let (sh, px) = self.order_fill(oid).or_else(|| status_avg.filter(|_| filled > 0.0).map(|a| (filled, a)))?;
        let comm = self.order_comm.get(&oid).copied().unwrap_or(0.0);
        Some(if sell { px - comm / sh } else { px + comm / sh })
    }
}

/// A bracket's exits protect what the entry has filled so far. When the entry fills (partly or in full) every working
/// exit is sized to the filled quantity; returns the exits whose size is not that yet, as (order id, shares).
fn exits_to_resize(brackets: &[crate::broker::BracketLegs], orders: &[OrderRow], entry: i32, filled: f64) -> Vec<(i32, f64)> {
    let q = filled.round();
    if q < 1.0 {
        return Vec::new();
    }
    let Some(b) = brackets.iter().find(|b| b.entry.0 == entry) else { return Vec::new() };
    [b.target.map(|t| t.0), b.stop.map(|s| s.0)]
        .into_iter()
        .flatten()
        .filter(|id| orders.iter().find(|o| o.id == *id).is_some_and(|o| o.open && (o.qty - q).abs() >= 0.5))
        .map(|id| (id, q))
        .collect()
}

/// The lines to draw for `symbol`: the working legs of every bracket, and one POSITION line drawn from the actual
/// position (its size and average cost, however it was built up: bracket, plain order, TWS). An entry that is
/// still working has its own line; one that filled has none, the position line stands for it.
fn live_lines_for(brackets: &[crate::broker::BracketLegs], orders: &[OrderRow], staged: &[Staged], symbol: &str, position: Option<(f64, f64)>, last: f64) -> Vec<crate::chart::LiveLine> {
    use crate::chart::{LegKind, LiveLine};
    let row = |id: i32| orders.iter().find(|o| o.id == id);
    let open = |id: i32| row(id).is_none_or(|o| o.open);
    let mut v = Vec::new();
    for b in brackets.iter().filter(|b| b.symbol == symbol) {
        let entry_open = open(b.entry.0);
        let entry_filled = row(b.entry.0).is_some_and(|o| o.filled > 0.0);
        if !entry_open && !entry_filled {
            continue;
        }
        let kids: Vec<(LegKind, (i32, f64))> = [(LegKind::Target, b.target), (LegKind::Stop, b.stop)].into_iter().filter_map(|(k, l)| l.map(|l| (k, l))).filter(|(_, l)| open(l.0)).collect();
        if !entry_open && kids.is_empty() {
            continue;
        }
        let (avg, dir) = match position.filter(|(q, a)| q.abs() >= 1.0 && *a > 0.0) {
            Some((q, a)) => (a, q.signum()),
            None => (0.0, 1.0),
        };
        let leg_qty = |id: i32, kind: crate::chart::LegKind| if kind == crate::chart::LegKind::Entry { b.qty } else { row(id).map(|o| o.qty).filter(|q| *q > 0.0).unwrap_or(b.qty) };
        let mk = |id, kind, price| LiveLine { id, kind, price, entry: b.entry.1, qty: leg_qty(id, kind), side: b.side, filled: !entry_open, avg, last, dir, staged: false };
        if entry_open {
            v.push(mk(b.entry.0, LegKind::Entry, b.entry.1));
        }
        for (k, l) in kids {
            v.push(mk(l.0, k, l.1));
        }
    }
    // Planned orders: always drawn until they are sent or discarded.
    for st in staged.iter().filter(|s| s.req.symbol == symbol) {
        let r = &st.req;
        let entry = r.kind.price();
        let mk = |id: i32, kind: LegKind, price: f64| LiveLine { id, kind, price, entry, qty: r.qty, side: r.side, filled: false, avg: 0.0, last: 0.0, dir: 1.0, staged: true };
        v.push(mk(st.id, LegKind::Entry, entry));
        if let Some(p) = r.target {
            v.push(mk(st.id - 1, LegKind::Target, p));
        }
        if let Some(p) = r.stop {
            v.push(mk(st.id - 2, LegKind::Stop, p));
        }
    }
    // The position itself: a line at its average price with its size. It has no order behind it, so it cannot be dragged.
    if let Some((qty, avg)) = position.filter(|(q, a)| q.abs() >= 1.0 && *a > 0.0) {
        v.push(LiveLine { id: 0, kind: crate::chart::LegKind::Entry, price: avg, entry: avg, qty: qty.abs(), side: if qty > 0.0 { Side::Buy } else { Side::Sell }, filled: true, avg, last, dir: qty.signum(), staged: false });
    }
    v
}

/// One line of the Orders tab.
struct OrderRow {
    id: i32,
    time: u64,
    symbol: String,
    side: String,
    kind: String,
    qty: f64,
    limit: Option<f64>,
    status: String,
    filled: f64,
    avg: Option<f64>,
    open: bool,
    /// The order this one hangs off (a bracket's target and stop have the entry as parent), 0 for none.
    parent: i32,
}

/// An order that is planned and waits for Transmit; `id` is the entry's (negative), the target is `id - 1`, the stop `id - 2`.
struct Staged {
    id: i32,
    req: crate::broker::BracketRequest,
    time: u64,
}

/// A cell of the Orders tab being edited (Qty or Price of a working order).
struct OrderEdit {
    id: i32,
    price: bool,
    text: String,
    fresh: bool,
}

pub struct App {
    layout: Layout,
    saved_layout: Layout,
    saved_win: Option<WinState>,
    docks: crate::dock::Layouts,
    new_layout_name: String,
    layout_gen: u32, // bumped by "Reset layout" so the panels forget their remembered sizes
    cfg: Config,      // saved settings
    edit: Config,     // settings being edited
    screen: Screen,
    tab: BottomTab,
    conn: Conn,
    handle: Option<BrokerHandle>,
    acct: Account,
    known_accounts: Vec<String>,
    server_time: String,
    log: Vec<String>,
    note: String, // feedback in the settings screen
    keymap_note: String,
    font_note: String,
    order_edit: Option<OrderEdit>,
    system_fonts: Option<Vec<(String, String)>>,
    font_filter: [String; 2],
    // live market data
    market: Market,
    feed_id: u64,
    symbol_input: String,
    scanner: crate::scan::Scanner,
    scan_view: Vec<crate::scan::Merged>,
    scan_watched: Vec<String>,
    detector: crate::burst::Detector,
    /// Shares held and average cost per share, by symbol.
    positions: std::collections::HashMap<String, (f64, f64)>,
    orders: Vec<OrderRow>,
    brackets: Vec<crate::broker::BracketLegs>,
    ord: OrderUi,
    /// Detected bursts, newest first.
    bursts: Vec<crate::burst::Burst>,
    last_refresh: f64,
    /// Letters typed while the mouse is over a chart (a ticker being entered).
    typing: String,
    chart_hover: bool,
    /// Which scans are included in the merged list (the chips above the scanner).
    scan_on: [bool; 5],
    views: [ChartView; 4],
    view_keys: [(String, Tf); 4],
    annots: std::collections::HashMap<String, Vec<Annot>>,
    tool: Tool,
    pending: Option<Pending>,
    trade: TradeUi,
    ec1: crate::ecchart::EcChart, // experiment: 1m chart from egui-charts
    /// A hotkey order waiting for a click on a chart price.
    key_wait: Option<crate::keymap::KeyMap>,
    /// A hotkey order waiting for Enter (or Esc): the ticket and its description.
    key_confirm: Option<(crate::broker::BracketRequest, String)>,
    /// Chart buys planned but not transmitted, shown at the top of the Open positions window.
    staged: Vec<Staged>,
    /// Ids of staged orders count down from -1 (three per order: entry, target, stop) so they never meet a TWS id.
    stage_next: i32,
    /// Settings screen: the open category, and the keymap row whose key is being recorded.
    settings_page: SettingsPage,
    recording: Option<usize>,
    scan_info: Vec<crate::intel::RowInfo>,
    enricher: Option<crate::enrich::Enricher>,
    enrich_rx: Option<std::sync::mpsc::Receiver<crate::enrich::Event>>,
    enrich_contact: Option<String>,
    enrich_watched: Vec<String>,
    /// Every execution of the day, as TWS reported it.
    trades: Vec<crate::ledger::Trade>,
    /// Trades-tab groups that are opened into their fills.
    trades_open: std::collections::HashSet<String>,
    /// A symbol clicked in a table, loaded after the table is drawn.
    pending_goto: Option<String>,
    news_feed: Option<crate::news::Feed>,
    news_rx: Option<std::sync::mpsc::Receiver<crate::news::Event>>,
    news_key: Option<(Vec<String>, String)>,
    news: std::sync::Arc<crate::news::NewsMap>,
    intel: std::collections::HashMap<String, crate::intel::SymbolData>,
    short: std::sync::Arc<std::collections::HashMap<String, crate::intel::ShortRec>>,
    float_over: std::collections::HashMap<String, f64>,
    // demo data, shown until a connection delivers real data
    charts: Vec<(String, Vec<Candle>)>,
    tape: Vec<(f64, u32)>,
}

fn annotations_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("tradedeck").join("annotations.json"))
}

impl App {
    fn save_annotations(&self) {
        if let Some(p) = annotations_path() {
            let mut map = self.annots.clone();
            map.retain(|_, v| !v.is_empty());
            let _ = std::fs::write(p, serde_json::to_string(&map).unwrap_or_default());
        }
    }

    /// A line of a sent order was dropped on a new price: check it still brackets the entry, then move the order.
    /// Changes a working order from the Orders tab: a new price and/or quantity. A bracket's quantity is
    /// changed on all of its orders that still work, so the exits keep matching the entry.
    fn change_order(&mut self, id: i32, price: Option<f64>, qty: Option<f64>) {
        if self.cfg.paper_only && !self.cfg.is_paper_port() {
            self.log("ORDER  not changed: paper-only mode is on but the port is not a paper port");
            return;
        }
        if let Some(px) = price.filter(|p| p.is_finite() && *p > 0.0) {
            if self.brackets.iter().any(|b| b.entry.0 == id || b.target.is_some_and(|t| t.0 == id) || b.stop.is_some_and(|s| s.0 == id)) {
                self.modify_leg(id, px);
            } else {
                if let Some(o) = self.orders.iter_mut().find(|o| o.id == id) {
                    o.limit = Some(px);
                }
                if let Some(h) = &self.handle {
                    let _ = h.commands.send(crate::broker::Command::ModifyOrder { id, price: Some(px), qty: None });
                }
            }
        }
        if let Some(q) = qty.map(f64::round).filter(|q| q.is_finite() && *q >= 1.0) {
            let filled = self.orders.iter().find(|o| o.id == id).map(|o| o.filled).unwrap_or(0.0);
            if q <= filled {
                self.log(&format!("ORDER  #{id} not changed: {} shares already filled", fmt_size(filled)));
                return;
            }
            // A sell that closes a position cannot be larger than what is held (an exit of an entry that has not filled
            // yet is sized to the entry instead).
            let mut q = q;
            if let Some(o) = self.orders.iter().find(|o| o.id == id).filter(|o| o.side == "SELL" && !self.cfg.orders.allow_short) {
                let entry_open = self.orders.iter().any(|p| p.id == o.parent && o.parent != 0 && p.filled == 0.0 && p.open);
                let held = self.positions.get(&o.symbol).map(|p| p.0).unwrap_or(0.0).max(0.0);
                if !entry_open && q > held + 0.5 {
                    self.log(&format!("ORDER  #{id} capped at the open quantity: {} shares", fmt_size(held)));
                    self.ord.msg = format!("Capped at the open quantity ({})", fmt_size(held));
                    if held < 1.0 || held <= filled {
                        return;
                    }
                    q = held;
                }
            }
            // Raising a working buy takes more buying power: only the added shares are checked.
            if let Some(o) = self.orders.iter().find(|o| o.id == id).filter(|o| o.side == "BUY" && o.open && q > o.qty) {
                let added = (q - o.qty) * o.limit.unwrap_or(0.0);
                if let Err(e) = crate::orders::check_room(added, self.buying_room()) {
                    self.log(&format!("ORDER  #{id} not changed: {e}"));
                    self.ord.msg = e;
                    return;
                }
            }
            let mut ids = vec![id];
            if let Some(b) = self.brackets.iter_mut().find(|b| b.entry.0 == id || b.target.is_some_and(|t| t.0 == id) || b.stop.is_some_and(|s| s.0 == id)) {
                b.qty = q;
                ids = [Some(b.entry.0), b.target.map(|t| t.0), b.stop.map(|s| s.0)].into_iter().flatten().collect();
            }
            for lid in ids {
                let working = self.orders.iter().find(|o| o.id == lid).is_none_or(|o| o.open);
                if !working {
                    continue;
                }
                if let Some(o) = self.orders.iter_mut().find(|o| o.id == lid) {
                    o.qty = q;
                }
                if let Some(h) = &self.handle {
                    let _ = h.commands.send(crate::broker::Command::ModifyOrder { id: lid, price: None, qty: Some(q) });
                }
            }
        }
    }

    /// Sizes the working target and stop of the bracket whose entry is `entry` to the `filled` shares.
    fn resize_exits(&mut self, entry: i32, filled: f64) {
        let todo = exits_to_resize(&self.brackets, &self.orders, entry, filled);
        if todo.is_empty() {
            return;
        }
        if self.cfg.paper_only && !self.cfg.is_paper_port() {
            self.log("ORDER  exits not resized: paper-only mode is on but the port is not a paper port");
            return;
        }
        for (id, q) in todo {
            if let Some(o) = self.orders.iter_mut().find(|o| o.id == id) {
                o.qty = q;
            }
            self.log(&format!("ORDER  #{id} resized to {} shares: the entry #{entry} has filled {}", fmt_size(q), fmt_size(filled)));
            if let Some(h) = &self.handle {
                let _ = h.commands.send(crate::broker::Command::ModifyOrder { id, price: None, qty: Some(q) });
            }
        }
    }

    /// Drags the line of a planned order: its entry, target or stop (the target stays beyond the entry, the stop short of it).
    fn modify_staged(&mut self, id: i32, px: f64) {
        let Some(st) = self.staged.iter_mut().find(|s| (0..=2).any(|k| s.id - k == id)) else { return };
        let long = st.req.side == Side::Buy;
        let k = st.id - id;
        let mut entry = st.req.kind.price();
        let (mut target, mut stop) = (st.req.target, st.req.stop);
        match k {
            0 => entry = px,
            1 => target = Some(px),
            _ => stop = Some(px),
        }
        let ok = target.is_none_or(|t| if long { t > entry } else { t < entry }) && stop.is_none_or(|s| if long { s < entry } else { s > entry });
        if !ok {
            self.log("ORDER  not moved: the target and stop must stay on either side of the entry");
            return;
        }
        st.req.kind = crate::orders::EntryKind::Limit(entry);
        st.req.target = target;
        st.req.stop = stop;
    }

    fn modify_leg(&mut self, id: i32, px: f64) {
        if id < 0 {
            return self.modify_staged(id, px);
        }
        let last = self.market.last.filter(|p| *p > 0.0);
        let entry_id = self.brackets.iter().find(|b| b.entry.0 == id || b.target.is_some_and(|t| t.0 == id) || b.stop.is_some_and(|s| s.0 == id)).map(|b| b.entry.0);
        let entry_filled = entry_id.is_some_and(|e| self.orders.iter().any(|o| o.id == e && o.filled > 0.0));
        let Some(b) = self.brackets.iter_mut().find(|b| b.entry.0 == id || b.target.is_some_and(|t| t.0 == id) || b.stop.is_some_and(|s| s.0 == id)) else { return };
        let long = b.side == Side::Buy;
        let (mut entry, mut target, mut stop) = (b.entry.1, b.target.map(|t| t.1), b.stop.map(|s| s.1));
        if b.entry.0 == id {
            entry = px;
        } else if b.target.is_some_and(|t| t.0 == id) {
            target = Some(px);
        } else {
            stop = Some(px);
        }
        // Before the entry fills the exits must stay on either side of it. Once it has filled they are measured against
        // the market instead, so a stop can trail up past the entry to lock gains (still below the price for a long).
        let pivot = if entry_filled { last.unwrap_or(entry) } else { entry };
        let ok = target.is_none_or(|t| if long { t > pivot } else { t < pivot }) && stop.is_none_or(|s| if long { s < pivot } else { s > pivot });
        let msg = if ok {
            None
        } else if entry_filled {
            Some("ORDER  not moved: the target must stay above the price and the stop below it (reverse for a short)")
        } else {
            Some("ORDER  not moved: the target and stop must stay on either side of the entry")
        };
        if let Some(m) = msg {
            self.log(m);
            return;
        }
        if b.entry.0 == id {
            b.entry.1 = px;
        } else if let Some(t) = b.target.as_mut().filter(|t| t.0 == id) {
            t.1 = px;
        } else if let Some(s) = b.stop.as_mut().filter(|s| s.0 == id) {
            s.1 = px;
        }
        if let Some(o) = self.orders.iter_mut().find(|o| o.id == id) {
            o.limit = Some(px);
        }
        if let Some(h) = &self.handle {
            let _ = h.commands.send(crate::broker::Command::ModifyOrder { id, price: Some(px), qty: None });
        }
    }

    /// Buying power still free: TWS's figure less what the buys already working would take. `None` until TWS has
    /// reported it.
    fn buying_room(&self) -> Option<f64> {
        let committed: f64 = self.orders.iter().filter(|o| o.open && o.side == "BUY").map(|o| (o.qty - o.filled).max(0.0) * o.limit.unwrap_or(0.0)).sum();
        self.acct.buying_power.map(|bp| (bp + self.acct.cash_delta - committed).max(0.0))
    }

    /// The hard cap, checked again at the moment anything is sent: an order that opens or adds to a position (all of
    /// a buy, the part of a sell beyond what is held) must fit in the buying power that is free.
    fn check_buying_power(&self, symbol: &str, side: Side, qty: f64, price: f64) -> Result<(), String> {
        let held = self.positions.get(symbol).map(|p| p.0).unwrap_or(0.0);
        let opening = if side == Side::Buy { qty } else { (qty - held.max(0.0)).max(0.0) };
        crate::orders::check_room(opening * price, self.buying_room())
    }

    fn order_action(&mut self, a: OrderAction) {
        let symbol = self.market.symbol.clone();
        match a {
            OrderAction::Place(plan) => {
                if let Err(e) = self.check_buying_power(&symbol, plan.side, plan.qty, plan.limit) {
                    self.ord.msg = e.clone();
                    self.log(&format!("ORDER  refused: {e}"));
                    return;
                }
                let line = format!("ORDER  requested: {} {} {} @ {} limit", plan.side.word(), plan.qty, symbol, plan.limit);
                self.log(&line);
                self.ord.status = "sending...".into();
                if let Some(h) = &self.handle {
                    let _ = h.commands.send(crate::broker::Command::Order(crate::broker::OrderRequest { symbol, side: plan.side, qty: plan.qty, limit: plan.limit, ioc: self.cfg.orders.ioc }));
                }
            }
            OrderAction::Cancel => {
                if let Some(h) = &self.handle {
                    let _ = h.commands.send(crate::broker::Command::CancelOrders(symbol));
                }
            }
        }
    }

    /// Sell on a chart: one limit order for the whole position at `px`, no stop or target.
    fn sell_position_at(&mut self, px: f64) {
        let symbol = self.market.symbol.clone();
        if self.conn != Conn::On || symbol.is_empty() {
            self.ord.msg = "Connect to TWS first".into();
            return;
        }
        if !self.cfg.orders.enabled {
            self.ord.msg = "Order entry is off (Settings > Orders)".into();
            return;
        }
        if self.cfg.paper_only && !self.cfg.is_paper_port() {
            self.ord.msg = "Paper only is on and the port is not a paper port".into();
            return;
        }
        let held = self.positions.get(&symbol).map(|p| p.0).unwrap_or(0.0).floor();
        if held < 1.0 {
            self.ord.msg = format!("No {symbol} position to sell");
            self.log(&format!("ORDER  sell {symbol}: no position"));
            return;
        }
        let req = crate::broker::BracketRequest { symbol: symbol.clone(), side: Side::Sell, qty: held, kind: crate::orders::EntryKind::Limit(px), target: None, stop: None, stop_slack: self.cfg.orders.stop_slack };
        let text = format!("Sell {held} {symbol} @ {}", fmt_price(px));
        if self.cfg.orders.confirm || !self.cfg.is_paper_port() {
            self.key_confirm = Some((req, text));
        } else {
            self.send_keymap(req, text);
        }
    }

    /// Puts a buy on the list of planned orders instead of sending it.
    fn stage(&mut self, req: crate::broker::BracketRequest) {
        let id = self.stage_next;
        self.stage_next -= 3;
        self.log(&format!("ORDER  staged: {}", Self::staged_text(&req)));
        self.ord.msg.clear();
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        self.staged.push(Staged { id, req, time });
    }

    fn staged_text(r: &crate::broker::BracketRequest) -> String {
        let mut t = format!("{} {} {} {}", r.side.word(), fmt_size(r.qty), r.symbol, match r.kind {
            crate::orders::EntryKind::Limit(p) => format!("@ {}", fmt_price(p)),
            k => format!("@ {}", fmt_price(k.price())),
        });
        if let Some(s) = r.stop {
            t += &format!(" stop {}", fmt_price(s));
        }
        if let Some(p) = r.target {
            t += &format!(" target {}", fmt_price(p));
        }
        t
    }

    /// Sends a planned order with the size it has now. The same limits as any order apply, on the size as edited.
    fn transmit_staged(&mut self, id: i32) {
        let Some(i) = self.staged.iter().position(|s| s.id == id) else { return };
        let req = self.staged[i].req.clone();
        let o = self.cfg.orders.clone();
        let price = req.kind.price();
        let refuse = |app: &mut Self, e: String| {
            app.ord.msg = e.clone();
            app.log(&format!("ORDER  not transmitted: {e}"));
        };
        if self.conn != Conn::On {
            return refuse(self, "Connect to TWS first".into());
        }
        if !o.enabled {
            return refuse(self, "Order entry is off (Settings > Orders)".into());
        }
        if self.cfg.paper_only && !self.cfg.is_paper_port() {
            return refuse(self, "Paper only is on and the port is not a paper port".into());
        }
        if req.qty > o.max_shares || req.qty * price > o.max_dollars * 1.0001 {
            return refuse(self, format!("{} shares at {price:.2} is over the size limits (Settings > Orders)", fmt_size(req.qty)));
        }
        self.staged.remove(i);
        let text = Self::staged_text(&req);
        if !self.cfg.is_paper_port() {
            self.key_confirm = Some((req, text));
        } else {
            self.send_keymap(req, text);
        }
    }

    fn send_bracket(&mut self, d: Draft, qty: f64) {
        if let Err(e) = self.check_buying_power(&d.symbol, d.side, qty, d.entry) {
            self.ord.msg = e.clone();
            self.log(&format!("ORDER  bracket refused: {e}"));
            return;
        }
        let line = format!("ORDER  bracket requested: {} {} {} @ {} stop {} target {}", d.side.word(), qty, d.symbol, fmt_price(d.entry), fmt_price(d.stop), fmt_price(d.tp));
        self.log(&line);
        self.ord.status = "bracket sent...".into();
        if let Some(h) = &self.handle {
            let _ = h.commands.send(crate::broker::Command::Bracket(crate::broker::BracketRequest {
                symbol: d.symbol,
                side: d.side,
                qty,
                kind: crate::orders::EntryKind::Limit(d.entry),
                stop: Some(d.stop),
                target: Some(d.tp),
                stop_slack: self.cfg.orders.stop_slack,
            }));
        }
    }

    /// Fires the keymap whose key combination was just pressed.
    fn handle_keymaps(&mut self, ctx: &egui::Context) {
        if self.screen != Screen::Workspace || self.cfg.keymaps.is_empty() || (ctx.egui_wants_keyboard_input() && !self.ec1.focused) {
            return;
        }
        let hit = ctx.input(|i| {
            self.cfg.keymaps.iter().enumerate().find_map(|(n, k)| {
                if !k.enabled {
                    return None;
                }
                let h = crate::keymap::Hotkey::parse(&k.hotkey)?;
                (i.key_pressed(h.key) && i.modifiers.ctrl == h.ctrl && i.modifiers.shift == h.shift && i.modifiers.alt == h.alt).then_some(n)
            })
        });
        let Some(n) = hit else { return };
        let km = self.cfg.keymaps[n].clone();
        if self.conn != Conn::On || self.market.symbol.is_empty() {
            self.ord.msg = "Connect to TWS first".into();
            return;
        }
        if !self.cfg.orders.enabled {
            self.ord.msg = "Order entry is off (Settings > Orders)".into();
            return;
        }
        self.tool = Tool::None;
        self.pending = None;
        self.key_confirm = None;
        match km.action {
            crate::keymap::Action::Draft => {
                self.trade.armed = if self.trade.armed == Some(km.side) { None } else { Some(km.side) };
                self.trade.draft_size = km.draft_size();
                self.trade.draft = None;
                self.trade.key_wait = None;
                self.key_wait = None;
                return;
            }
            crate::keymap::Action::Cancel => {
                self.trade.armed = None;
                self.trade.draft = None;
                self.trade.key_wait = None;
                self.key_wait = None;
                self.order_action(OrderAction::Cancel);
                return;
            }
            crate::keymap::Action::Order => {}
        }
        self.trade.armed = None;
        self.trade.draft = None;
        if km.needs_chart() {
            self.trade.key_wait = Some(km.name.clone());
            self.key_wait = Some(km);
        } else {
            self.complete_keymap(&km, None);
        }
    }

    /// Builds and sends (or asks to confirm) the order of a keymap.
    fn complete_keymap(&mut self, km: &crate::keymap::KeyMap, chart: Option<f64>) {
        use crate::orders::SizeMode;
        let symbol = self.market.symbol.clone();
        let (bid, ask) = self.market.quote.map(|q| (q.bid, q.ask)).unwrap_or((0.0, 0.0));
        let quotes = crate::keymap::Quotes { bid, ask, chart };
        let o = self.cfg.orders.clone();
        let room = self.buying_room();
        let result = km.resolve(&quotes, o.stop_slack).and_then(|r| {
            let price = r.kind.price();
            let held = self.positions.get(&symbol).map(|p| p.0).unwrap_or(0.0);
            let panel = match o.mode {
                SizeMode::Shares => (false, o.shares),
                SizeMode::Dollars => (true, o.dollars),
            };
            let qty = km.quantity(price, panel, held);
            if qty < 1.0 {
                return Err(if km.size == crate::keymap::SizeKind::Percent { "No position to size from".to_string() } else { "Size is less than one share".to_string() });
            }
            if qty > o.max_shares || qty * price > o.max_dollars * 1.0001 {
                return Err(format!("{qty} shares at {price:.2} is over the size limits (Settings > Orders)"));
            }
            if r.side == Side::Sell && !o.allow_short && held < qty {
                return Err("Short selling is off and the position is smaller than the order".to_string());
            }
            let opening = if r.side == Side::Buy { qty } else { (qty - held.max(0.0)).max(0.0) };
            crate::orders::check_room(opening * price, room)?;
            Ok((r, qty))
        });
        match result {
            Err(e) => {
                self.ord.msg = format!("{}: {e}", km.name);
                self.log(&format!("ORDER  {}: {e}", km.name));
            }
            Ok((r, qty)) => {
                let req = crate::broker::BracketRequest { symbol: symbol.clone(), side: r.side, qty, kind: r.kind, target: r.take_profit, stop: r.stop_loss, stop_slack: o.stop_slack };
                let text = format!("{} ({}): {} {qty} {symbol} {}", km.name, km.hotkey, r.side.word(), r.describe());
                if chart.is_some() && r.side == Side::Buy && o.stage_chart {
                    self.stage(req);
                } else if o.confirm || !self.cfg.is_paper_port() {
                    self.key_confirm = Some((req, text));
                } else {
                    self.send_keymap(req, text);
                }
            }
        }
    }

    fn send_keymap(&mut self, req: crate::broker::BracketRequest, text: String) {
        if let Err(e) = self.check_buying_power(&req.symbol, req.side, req.qty, req.kind.price()) {
            self.ord.msg = e.clone();
            self.log(&format!("ORDER  refused: {e}"));
            return;
        }
        self.log(&format!("ORDER  requested: {text}"));
        self.ord.status = "sending...".into();
        self.ord.msg.clear();
        if let Some(h) = &self.handle {
            let _ = h.commands.send(crate::broker::Command::Bracket(req));
        }
    }

    /// The confirmation box for a hotkey order.
    fn key_confirm_box(&mut self, ctx: &egui::Context) {
        let Some((req, text)) = self.key_confirm.clone() else { return };
        let col = if req.side == Side::Buy { GREEN } else { RED };
        let (enter, esc) = ctx.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        let mut send = enter;
        let mut cancel = esc;
        egui::Area::new(egui::Id::new("key_confirm")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -50.0]).show(ctx, |ui| {
            card_frame().stroke(Stroke::new(1.5, AMBER)).show(ui, |ui| {
                ui.label(RichText::new("Send this order?").size(ui_sz(12.0)).color(MUTED));
                ui.label(RichText::new(&text).font(mono(15.0)));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new("Send  (Enter)").strong().color(BG)).fill(col).min_size(Vec2::new(150.0, 32.0))).clicked() {
                        send = true;
                    }
                    if ui.add(egui::Button::new("Cancel  (Esc)").min_size(Vec2::new(110.0, 32.0))).clicked() {
                        cancel = true;
                    }
                });
            });
        });
        if send {
            if let Some((req, text)) = self.key_confirm.take() {
                self.send_keymap(req, text);
            }
        } else if cancel {
            self.key_confirm = None;
        }
    }

    fn handle_chart_keys(&mut self, ctx: &egui::Context, symbol: &str) {
        let (esc, ctrl_h, ctrl_t, ctrl_del) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.modifiers.ctrl && i.key_pressed(egui::Key::H),
                i.modifiers.ctrl && i.key_pressed(egui::Key::T),
                i.modifiers.ctrl && i.key_pressed(egui::Key::Delete),
            )
        });
        if esc && (self.tool != Tool::None || self.pending.is_some()) {
            self.tool = Tool::None;
            self.pending = None;
        }
        if ctrl_h {
            self.tool = if self.tool == Tool::HLine { Tool::None } else { Tool::HLine };
            self.pending = None;
        }
        if ctrl_t {
            self.tool = if self.tool == Tool::Trend { Tool::None } else { Tool::Trend };
            self.pending = None;
        }
        if ctrl_del {
            if let Some(v) = self.annots.get_mut(symbol) {
                v.clear();
            }
            self.save_annotations();
        }
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let first_run = !Config::load_exists();
        let cfg = Config::load();
        let font_note = install(&cc.egui_ctx, &cfg.font).unwrap_or_default();
        let layout = Layout::load();
        let mut app = Self {
            saved_layout: layout.clone(),
            saved_win: WinState::load(),
            layout,
            docks: crate::dock::Layouts::load(),
            new_layout_name: String::new(),
            layout_gen: 0,
            symbol_input: cfg.symbol.clone(),
            scanner: Default::default(),
            scan_view: vec![],
            scan_watched: vec![],
            detector: Default::default(),
            positions: std::collections::HashMap::new(),
            orders: Vec::new(),
            brackets: Vec::new(),
            ord: OrderUi::default(),
            bursts: vec![],
            last_refresh: 0.0,
            typing: String::new(),
            chart_hover: false,
            scan_on: [true; 5],
            views: [ChartView::default(); 4],
            view_keys: std::array::from_fn(|_| (String::new(), Tf::M1)),
            annots: annotations_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
            tool: Tool::None,
            pending: None,
            trade: TradeUi::default(),
            ec1: crate::ecchart::EcChart::new(),
            key_wait: None,
            key_confirm: None,
            staged: Vec::new(),
            stage_next: -1,
            settings_page: SettingsPage::Connection,
            recording: None,
            scan_info: vec![],
            enricher: None,
            enrich_rx: None,
            enrich_contact: None,
            enrich_watched: vec![],
            trades: Vec::new(),
            trades_open: Default::default(),
            pending_goto: None,
            news_feed: None,
            news_rx: None,
            news_key: None,
            news: Default::default(),
            intel: Default::default(),
            short: Default::default(),
            float_over: dirs::config_dir().map(|d| d.join("tradedeck").join("float.csv")).and_then(|p| std::fs::read_to_string(p).ok()).map(|t| crate::intel::parse_float_csv(&t)).unwrap_or_default(),
            edit: cfg.clone(),
            cfg,
            screen: if first_run { Screen::Settings } else { Screen::Workspace },
            tab: BottomTab::Trades,
            conn: Conn::Off,
            handle: None,
            acct: Account::default(),
            known_accounts: vec![],
            server_time: String::new(),
            log: vec![],
            note: String::new(),
            keymap_note: String::new(),
            font_note,
            order_edit: None,
            system_fonts: None,
            font_filter: Default::default(),
            market: Market::default(),
            feed_id: 0,
            charts: vec![
                ("1m".into(), demo::candles(90, 11, 5.70, 0.05, 0.002)),
                ("5m".into(), demo::candles(48, 23, 5.70, 0.09, 0.004)),
                ("1D".into(), demo::candles(60, 7, 5.70, 0.35, 0.01)),
                ("10s".into(), demo::candles(100, 31, 5.70, 0.02, 0.0008)),
            ],
            tape: demo::tape(),
        };
        if app.cfg.auto_connect && app.cfg.problem().is_none() {
            app.connect(&cc.egui_ctx);
        }
        app
    }

    fn connect(&mut self, ctx: &egui::Context) {
        self.disconnect();
        self.acct = Account::default();
        self.conn = Conn::Connecting;
        let ctx = ctx.clone();
        let wake = move || ctx.request_repaint();
        self.handle = Some(if std::env::var_os("TRADEDECK_SIM").is_some() {
            broker::simulate(self.cfg.clone(), wake)
        } else {
            broker::connect(self.cfg.clone(), wake)
        });
    }

    fn disconnect(&mut self) {
        self.handle = None; // dropping the handle stops the worker
        if self.conn != Conn::Off {
            self.conn = Conn::Off;
        }
    }

    fn float_of(&self, symbol: &str) -> Option<f64> {
        let key = crate::enrich::norm_symbol(symbol);
        self.float_over.get(&key).copied().or_else(|| self.intel.get(symbol).and_then(|s| s.shares_out))
    }

    /// Feeds one quote to the burst detector and records / logs a burst when it fires.
    fn detect_burst(&mut self, symbol: &str) {
        if !self.cfg.burst.enabled {
            return;
        }
        let Some(q) = self.scanner.quote(symbol) else { return };
        let now = crate::burst::now_secs();
        self.detector.push(symbol, now, q.last, q.volume);
        let float = self.float_of(symbol);
        let params = self.cfg.burst.clone();
        if let Some(b) = self.detector.check(symbol, now, q.avg_volume, float, &params) {
            let listed = match self.scanner.first_seen(symbol) {
                Some(t) if now - t >= 1.0 => format!("on a scan list for {:.0} s", now - t),
                Some(_) => "just listed".to_string(),
                None => "not on any scan list".to_string(),
            };
            let line = format!(
                "BURST {}  {:+.1}% in 60 s to {}  volume {} ({:.1}x normal, ${})  {}  [{listed}]",
                b.symbol,
                b.move_pct,
                fmt_price(b.price),
                compact(b.vol60),
                b.vol_ratio,
                compact(b.dollars()),
                b.move_ratio.map(|r| format!("move {r:.1}x typical")).unwrap_or_else(|| "typical move unknown".into()),
            );
            self.log(&line);
            self.bursts.insert(0, b);
            self.bursts.truncate(40);
        }
        if self.detector.tracked() > 200 {
            self.detector.prune(now);
        }
    }

    /// Rebuild the merged scanner list and tell the broker which symbols need live quotes.
    fn refresh_scan(&mut self) {
        let tuning = crate::scan::Tuning { vol_weight: self.cfg.scan_vol_weight, min_dollar_per_min: self.cfg.scan_min_dollar_min, sticky: self.scan_view.iter().map(|m| m.symbol.clone()).collect() };
        let all = self.scanner.merged(&self.cfg.scan_weights, &tuning);
        let on = self.scan_on;
        // The best `scan_pool` candidates get live quotes (that is where the volume rate and the burst
        // detector get their data); only the top `scan_show` of them are listed.
        let mut cand: Vec<crate::scan::Merged> = all.into_iter().filter(|m| m.scans.iter().any(|&k| on[k])).collect();
        let pool = (self.cfg.scan_pool as usize).clamp(20, 80);
        let ranked: Vec<String> = cand.iter().take(pool).map(|m| m.symbol.clone()).collect();
        let mut top = ranked.clone();
        cand.truncate(self.cfg.scan_show.clamp(5, 20) as usize);
        self.scan_view = cand;
        self.scan_info = self
            .scan_view
            .iter()
            .map(|m| crate::intel::row_info(m, self.intel.get(&m.symbol), self.short.get(&crate::enrich::norm_symbol(&m.symbol)), self.float_over.get(&crate::enrich::norm_symbol(&m.symbol)).copied(), &self.cfg.sqz))
            .collect();
        top.sort();
        if top != self.scan_watched {
            self.scan_watched = top.clone();
            if let Some(h) = &self.handle {
                let _ = h.commands.send(crate::broker::Command::WatchScan(top));
            }
        }
        // SEC data for the whole pool (the burst detector needs the float), in ranking order
        let wanted: Vec<String> = ranked.into_iter().take(ENRICH_TOP).collect();
        if wanted != self.enrich_watched {
            self.enrich_watched = wanted.clone();
            if let Some(e) = &self.enricher {
                e.want(wanted);
            }
        }
    }

    /// (Re)start the SEC / FINRA download thread when enabled or when the contact address changed.
    fn manage_enrich(&mut self, ctx: &egui::Context) {
        let sim = std::env::var("TRADEDECK_SIM").is_ok();
        if sim && self.intel.is_empty() {
            // Made-up SEC / FINRA data so the columns can be seen without network access.
            let mut short = std::collections::HashMap::new();
            for (i, (sym, _, _, tag)) in crate::demo::SCAN.iter().enumerate() {
                let shares = 4.0e6 + (i as f64 * 7.3e6) % 90.0e6;
                let tags = if tag.is_empty() { vec![] } else {
                    let tone = if matches!(*tag, "OFFER" | "RSPLIT") { crate::intel::Tone::Bad } else { crate::intel::Tone::Info };
                    vec![crate::intel::Tag { text: tag.to_string(), tone, age_days: 0 }]
                };
                self.intel.insert(sym.to_string(), crate::intel::SymbolData { shares_out: Some(shares), tags });
                if i % 3 != 2 {
                    short.insert(sym.to_string(), crate::intel::ShortRec { short_shares: shares * (0.05 + (i as f64 * 0.037) % 0.35), days_to_cover: 2.0, date: "2026-12-15".into() });
                }
            }
            self.short = std::sync::Arc::new(short);
            self.refresh_scan();
        }
        let want = if self.cfg.enrich && !sim { Some(self.cfg.sec_contact.clone()) } else { None };
        if want == self.enrich_contact && (self.enricher.is_some() || want.is_none()) {
            return;
        }
        self.enricher = None;
        self.enrich_rx = None;
        self.enrich_contact = want.clone();
        self.enrich_watched.clear();
        if let Some(contact) = want {
            let (tx, rx) = std::sync::mpsc::channel();
            let c = ctx.clone();
            self.enricher = Some(crate::enrich::Enricher::start(contact, tx, move || c.request_repaint()));
            self.enrich_rx = Some(rx);
            self.refresh_scan();
        }
    }

    /// Start, restart or stop the press-wire poller when its settings change.
    fn manage_news(&mut self, ctx: &egui::Context) {
        let sim = std::env::var("TRADEDECK_SIM").is_ok();
        if sim && self.news.is_empty() {
            // The simulator has no network: a few made-up items so the icon can be seen.
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let mut map = crate::news::NewsMap::new();
            for (i, (sym, title, ago)) in [("ABCD", "Example Corp. announces FDA approval of its lead drug (Nasdaq: ABCD)", 120u64), ("NRVX", "Sample Inc. enters a merger agreement (NYSE: NRVX)", 2400), ("KLMP", "An older headline (Nasdaq: KLMP)", 7200)].iter().enumerate() {
                map.insert(sym.to_string(), vec![crate::news::NewsItem { title: title.to_string(), link: format!("https://example.com/news/{i}"), ts: now - ago, source: "prnewswire.com".into() }]);
            }
            self.news = std::sync::Arc::new(map);
        }
        let want = if self.cfg.news && !sim { Some((self.cfg.news_feeds.iter().map(|u| u.trim().to_string()).filter(|u| !u.is_empty()).collect::<Vec<_>>(), self.cfg.sec_contact.clone())) } else { None };
        if want == self.news_key && (self.news_feed.is_some() || want.is_none()) {
            return;
        }
        self.news_feed = None;
        self.news_rx = None;
        self.news_key = want.clone();
        if let Some((urls, contact)) = want {
            if urls.is_empty() {
                return;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let c = ctx.clone();
            self.news_feed = Some(crate::news::Feed::start(urls, contact, tx, move || c.request_repaint()));
            self.news_rx = Some(rx);
        }
    }

    fn pump_news(&mut self) {
        let Some(rx) = &self.news_rx else { return };
        let events: Vec<crate::news::Event> = rx.try_iter().collect();
        for e in events {
            match e {
                crate::news::Event::News(map) => self.news = map,
                crate::news::Event::Status(m) => self.log(&m),
            }
        }
    }

    fn pump_enrich(&mut self) {
        let Some(rx) = &self.enrich_rx else { return };
        let events: Vec<crate::enrich::Event> = rx.try_iter().collect();
        if events.is_empty() {
            return;
        }
        for e in events {
            match e {
                crate::enrich::Event::Symbol(sym, data) => {
                    self.intel.insert(sym, data);
                }
                crate::enrich::Event::Short(map) => self.short = map,
                crate::enrich::Event::Status(m) => self.log(&m),
            }
        }
        self.refresh_scan();
    }

    fn select_symbol(&mut self, sym: String) {
        self.symbol_input = sym.clone();
        self.cfg.symbol = sym.clone();
        if let Some(h) = &self.handle {
            let _ = h.commands.send(crate::broker::Command::SetSymbol(sym));
        }
    }

    /// Tell the broker which timeframes the charts show (only those are downloaded).
    fn send_tfs(&self) {
        let mut tfs: Vec<Tf> = vec![];
        for t in self.layout.chart_tfs {
            if !tfs.contains(&t) {
                tfs.push(t);
            }
        }
        if let Some(h) = &self.handle {
            let _ = h.commands.send(crate::broker::Command::SetTfs(tfs));
        }
    }

    /// Focus follows mouse: while the pointer is over a chart, typed letters build a ticker.
    fn handle_typing(&mut self, ctx: &egui::Context) {
        if self.screen != Screen::Workspace || self.conn != Conn::On || !self.chart_hover {
            self.typing.clear();
            return;
        }
        if ctx.egui_wants_keyboard_input() && !self.ec1.focused {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        for e in events {
            match e {
                egui::Event::Text(t) if !ctx.input(|i| i.modifiers.alt) => {
                    for ch in t.chars() {
                        if (ch.is_ascii_alphanumeric() || ch == '.' || ch == '-') && self.typing.len() < 10 {
                            self.typing.push(ch.to_ascii_uppercase());
                        }
                    }
                }
                egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => {
                    self.typing.pop();
                }
                egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } => self.typing.clear(),
                egui::Event::Key { key: egui::Key::Enter, pressed: true, .. } => {
                    let sym = std::mem::take(&mut self.typing);
                    if !sym.is_empty() {
                        self.select_symbol(sym);
                    }
                }
                _ => {}
            }
        }
    }

    fn pump(&mut self) {
        let mut events = vec![];
        if let Some(h) = &self.handle {
            while let Ok(e) = h.events.try_recv() {
                events.push(e);
            }
        }
        for e in events {
            match e {
                BrokerEvent::Connecting => self.conn = Conn::Connecting,
                BrokerEvent::Connected { accounts, account, server_time } => {
                    self.conn = Conn::On;
                    self.market = Market::default();
                    self.scanner = Default::default();
                    self.scan_view.clear();
                    self.scan_watched.clear();
                    self.send_tfs();
                    self.acct.id = account;
                    self.known_accounts = accounts;
                    self.server_time = server_time;
                    self.log("Connected.");
                }
                BrokerEvent::Failed(m) => {
                    self.log(&m);
                    self.conn = Conn::Failed(m);
                    self.handle = None;
                }
                BrokerEvent::Disconnected(m) => {
                    self.log(&m);
                    self.conn = Conn::Off;
                    self.handle = None;
                }
                BrokerEvent::NetLiquidation(v) => self.acct.net_liq = Some(v),
                BrokerEvent::BuyingPower(v) => {
                    self.acct.buying_power = Some(v);
                    self.acct.cash_delta = 0.0;
                }
                BrokerEvent::Pnl { daily, unrealized, realized } => {
                    self.acct.daily = daily.or(self.acct.daily);
                    self.acct.unrealized = unrealized.or(self.acct.unrealized);
                    self.acct.realized = realized.or(self.acct.realized);
                }
                BrokerEvent::Log(m) => self.log(&m),
                BrokerEvent::FeedStarted { id, symbol } => {
                    self.feed_id = id;
                    self.market.reset(&symbol);
                    self.symbol_input = symbol;
                }
                BrokerEvent::Bars { id, tf, bars } if id == self.feed_id => self.market.set_bars(tf, bars),
                BrokerEvent::Trade { id, ts, price, size } if id == self.feed_id => self.market.on_trade(ts, price, size),
                BrokerEvent::Quote { id, quote } if id == self.feed_id => self.market.on_quote(quote),
                BrokerEvent::Depth { id, book } if id == self.feed_id => self.market.set_book(book),
                BrokerEvent::ExchQuote { id, exch, quote } if id == self.feed_id => {
                    self.market.exch_quotes.insert(exch, quote);
                }
                BrokerEvent::Scan { kind, rows } => {
                    let fresh = self.scanner.set_scan(kind, rows);
                    for (sym, rank) in fresh {
                        self.log(&format!("SCAN  {sym} first listed in {} (rank {rank})", crate::scan::KINDS[kind].tag));
                    }
                    self.refresh_scan();
                }
                BrokerEvent::ScanQuote { symbol, quote } => {
                    self.scanner.set_quote(&symbol, quote);
                    self.detect_burst(&symbol);
                    // the list is rebuilt at most twice a second, however many ticks arrive
                    let now = crate::burst::now_secs();
                    if now - self.last_refresh >= 0.5 {
                        self.last_refresh = now;
                        self.refresh_scan();
                    }
                }
                BrokerEvent::Position { symbol, qty, avg_cost } => {
                    if qty.abs() < 0.5 {
                        self.positions.remove(&symbol);
                    } else {
                        self.positions.insert(symbol, (qty, avg_cost));
                    }
                }
                BrokerEvent::OrderStatus { id, symbol, status, filled, remaining, avg_price, terminal } => {
                    let avg = avg_price.filter(|p| *p > 0.0).map(|p| format!(" avg {}", fmt_price(p))).unwrap_or_default();
                    let line = format!("#{id} {symbol} {status}, filled {filled} of {}{avg}", filled + remaining);
                    self.log(&format!("ORDER  {line}"));
                    self.ord.status = line;
                    let now = crate::burst::now_secs() as u64;
                    let row = match self.orders.iter().position(|o| o.id == id) {
                        Some(i) => &mut self.orders[i],
                        None => {
                            self.orders.push(OrderRow { id, time: now, symbol: symbol.clone(), side: String::new(), kind: String::new(), qty: filled + remaining, limit: None, status: String::new(), filled: 0.0, avg: None, open: true, parent: 0 });
                            self.orders.last_mut().unwrap()
                        }
                    };
                    if row.symbol.is_empty() {
                        row.symbol = symbol;
                    }
                    let before = row.filled;
                    row.status = status;
                    row.filled = filled;
                    row.qty = row.qty.max(filled + remaining);
                    row.avg = avg_price.filter(|p| *p > 0.0);
                    row.open = !terminal;
                    // More of a bracket's entry filled: its target and stop follow the filled quantity.
                    if filled > before + 0.5 {
                        self.resize_exits(id, filled);
                    }
                }
                BrokerEvent::OrderInfo { id, symbol, side, qty, limit, kind, parent } => {
                    let now = crate::burst::now_secs() as u64;
                    let i = match self.orders.iter().position(|o| o.id == id) {
                        Some(i) => i,
                        None => {
                            self.orders.push(OrderRow { id, time: now, symbol: String::new(), side: String::new(), kind: String::new(), qty, limit: None, status: "Submitted".into(), filled: 0.0, avg: None, open: true, parent: 0 });
                            self.orders.len() - 1
                        }
                    };
                    let r = &mut self.orders[i];
                    r.symbol = symbol;
                    r.side = side;
                    r.kind = kind;
                    if parent != 0 {
                        r.parent = parent;
                    }
                    r.qty = qty.max(r.filled);
                    r.limit = limit.filter(|p| *p > 0.0 && *p < 1e12);
                    if self.orders.len() > 200 {
                        self.orders.remove(0);
                    }
                }
                BrokerEvent::BracketSent(b) => {
                    self.brackets.push(b);
                    if self.brackets.len() > 20 {
                        self.brackets.remove(0);
                    }
                }
                BrokerEvent::Commission { exec_id, amount, realized } => {
                    if amount.is_finite() && amount < 1e9 {
                        self.acct.on_commission(&exec_id, amount, realized);
                    }
                }
                BrokerEvent::Fill { order_id, exec_id, symbol, sell, shares, price, exchange, time, perm_id, replay } => {
                    // Every execution of the day is a trade. Those replayed at connect are not booked against
                    // orders: their order numbers can belong to orders of an earlier run.
                    let key = exec_key(&exec_id);
                    let group = if perm_id != 0 { format!("p{perm_id}") } else if order_id != 0 { format!("o{order_id}") } else { String::new() };
                    let t = crate::ledger::Trade { key: key.clone(), time, symbol, sell, shares, price, exchange, group };
                    match self.trades.iter_mut().find(|x| x.key == key) {
                        Some(x) => *x = t,
                        None => self.trades.push(t),
                    }
                    if !replay {
                        if !self.acct.exec_order.contains_key(&exec_key(&exec_id)) {
                            // Cash settles at once: a buy spends it and a sell frees it, without waiting for TWS's next summary.
                            let cash = shares * price;
                            self.acct.cash_delta += if sell { cash } else { -cash };
                        }
                        self.acct.on_fill(order_id, &exec_id, shares, price);
                    }
                }
                BrokerEvent::ExchQuote { .. } | BrokerEvent::Bars { .. } | BrokerEvent::Trade { .. } | BrokerEvent::Quote { .. } | BrokerEvent::Depth { .. } => {}
            }
        }
    }

    fn depth_view(&self) -> DepthView {
        let m = &self.market;
        let tops: Vec<(String, f64, f64, f64, f64)> =
            m.exch_quotes.iter().map(|(e, q)| (e.clone(), q.bid, q.bid_size, q.ask, q.ask_size)).collect();
        let merged = m.book.with_top_quotes(&tops);
        let book = merged;
        let top_only: Vec<String> = m.exch_quotes.iter().filter(|(e, q)| (q.bid > 0.0 || q.ask > 0.0) && !m.depth_exchanges.contains(e)).map(|(e, _)| e.clone()).collect();
        let row = |l: &crate::book::Level| Row { price: l.price, size: l.size, exch: l.exch.clone() };
        DepthView {
            bids: book.bids.iter().take(11).map(row).collect(),
            asks: book.asks.iter().take(11).map(row).collect(),
            quote: m.quote,
            imbalance: m.book.imbalance(5),
            deltas: [("10s", m.delta(10)), ("1m", m.delta(60)), ("5m", m.delta(300))],
            exchanges: m.depth_exchanges.clone(),
            top_only,
            position: self.positions.get(&m.symbol).and_then(|&(qty, avg)| {
                let px = m.last.or_else(|| m.quote.map(|q| (q.bid + q.ask) / 2.0)).filter(|p| *p > 0.0)?;
                let long = qty > 0.0;
                let pnl = (px - avg) * qty;
                let pct = if avg > 0.0 { (px / avg - 1.0) * 100.0 * if long { 1.0 } else { -1.0 } } else { 0.0 };
                Some((long, qty.abs() as u32, avg, pnl, pct))
            }),
        }
    }

    /// Writes the layout to disk once a change has settled (mouse button released).
    fn persist_layout(&mut self, ctx: &egui::Context) {
        let changed = |a: f32, b: f32| (a - b).abs() > 0.5;
        let l = &self.layout;
        let s = &self.saved_layout;
        let differs = changed(l.scanner_w, s.scanner_w)
            || changed(l.bottom_h, s.bottom_h)
            || (l.top_frac - s.top_frac).abs() > 0.002
            || l.top_cols.iter().zip(s.top_cols).any(|(a, b)| (a - b).abs() > 0.1)
            || l.mid_cols.iter().zip(s.mid_cols).any(|(a, b)| (a - b).abs() > 0.1)
            || l.scan_cols.iter().zip(s.scan_cols).any(|(a, b)| (a - b).abs() > 0.5)
            || l.book_cols.iter().zip(s.book_cols).any(|(a, b)| (a - b).abs() > 0.5)
            || l.trades_cols.iter().zip(s.trades_cols).any(|(a, b)| (a - b).abs() > 0.5)
            || l.summary_cols.iter().zip(s.summary_cols).any(|(a, b)| (a - b).abs() > 0.5)
            || l.burst_cols.iter().zip(s.burst_cols).any(|(a, b)| (a - b).abs() > 0.5)
            || l.depth_cols.iter().zip(s.depth_cols).any(|(a, b)| (a - b).abs() > 0.002)
            || (l.tape_cols[0] - s.tape_cols[0]).abs() > 0.002
            || l.chart_tfs != s.chart_tfs;
        if differs && !ctx.input(|i| i.pointer.any_down()) {
            self.layout.save();
            self.saved_layout = self.layout.clone();
        }
    }

    /// Remembers the window size, position and maximised state once a move or resize has settled.
    fn persist_window(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let Some(now) = ctx.input(|i| {
            let v = i.viewport();
            let inner = v.inner_rect?;
            let maximized = v.maximized.unwrap_or(false);
            let pos = v.outer_rect.map(|r| r.min);
            // A maximised window keeps the size and spot it had before, so un-maximising gives a sensible window.
            Some(match (maximized, &self.saved_win) {
                (true, Some(prev)) => WinState { maximized: true, ..prev.clone() },
                _ => WinState { w: inner.width().round(), h: inner.height().round(), x: pos.map(|p| p.x.round()), y: pos.map(|p| p.y.round()), maximized },
            })
        }) else {
            return;
        };
        if self.saved_win.as_ref() != Some(&now) {
            now.save();
            self.saved_win = Some(now);
        }
    }

    fn frame_ctx(&self, live: bool, symbol: String) -> FrameCtx {
        let note = if !live {
            "demo".to_string()
        } else if self.market.has_data() {
            String::new()
        } else {
            "waiting".to_string()
        };
        let order_env = {
            let m = &self.market;
            let (bid, ask) = m.quote.map(|q| (q.bid, q.ask)).unwrap_or((0.0, 0.0));
            let (pos, avg) = self.positions.get(&m.symbol).copied().unwrap_or((0.0, 0.0));
            OrderEnv { symbol: m.symbol.clone(), connected: live && !m.symbol.is_empty(), paper: self.cfg.is_paper_port(), bid, ask, last: m.last.unwrap_or(0.0), position: pos, avg, room: self.buying_room() }
        };
        let trade_env = {
            let o = &self.cfg.orders;
            let held = self.positions.get(&self.market.symbol).map(|p| p.0).unwrap_or(0.0);
            let blocked = if !live {
                Some("Connect to TWS first".to_string())
            } else if !o.enabled {
                Some("Order entry is off (Settings > Orders)".to_string())
            } else if self.cfg.paper_only && !self.cfg.is_paper_port() {
                Some("Paper-only mode is on but the port is not a paper port".to_string())
            } else if self.trade.draft.as_ref().is_some_and(|d| d.side == Side::Sell) && !o.allow_short && held < 1.0 {
                Some("Short selling is off (Settings > Orders): a sell bracket would open a short".to_string())
            } else {
                None
            };
            TradeEnv { risk: o.risk_dollars, max_shares: o.max_shares, max_dollars: o.max_dollars, room: self.buying_room(), blocked }
        };
        FrameCtx {
            live,
            note,
            tfs: self.layout.chart_tfs,
            typing: self.typing.clone(),
            depth_data: if live { Some(self.depth_view()) } else { None },
            order_env,
            trade_env,
            tape_data: if live { Some(self.market.tape.iter().take(120).map(|p| (p.price, p.size, p.side)).collect()) } else { None },
            live_lines: live_lines_for(&self.brackets, &self.orders, &self.staged, &symbol, self.positions.get(&symbol).copied(), self.market.last.unwrap_or(0.0)),
            symbol,
        }
    }

    /// The Layout menu in the banner: switch between saved arrangements, save the current one under a name.
    fn layout_menu(&mut self, ui: &mut Ui) {
        let cfg = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        egui::containers::menu::MenuButton::new(format!("Layout: {}", self.docks.current)).config(cfg).ui(ui, |ui| {
            for name in self.docks.names() {
                if ui.selectable_label(name == self.docks.current, &name).clicked() {
                    self.docks.select(&name);
                    self.docks.save_if_changed();
                    ui.close();
                }
            }
            ui.separator();
            if ui.checkbox(&mut self.docks.show_titles, "Show panel titles").changed() {
                self.docks.save_if_changed();
            }
            ui.separator();
            ui.label(RichText::new("Save current as").size(ui_sz(11.0)).color(MUTED));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.new_layout_name).desired_width(120.0).hint_text("name"));
                if ui.add_enabled(!self.new_layout_name.trim().is_empty(), egui::Button::new("Save")).clicked() {
                    let n = std::mem::take(&mut self.new_layout_name);
                    self.docks.save_as(&n);
                    self.docks.save_if_changed();
                    ui.close();
                }
            });
            ui.separator();
            if ui.button("Reset this layout").clicked() {
                self.docks.reset_current();
                self.docks.save_if_changed();
                ui.close();
            }
            if ui.add_enabled(self.docks.names().len() > 1, egui::Button::new("Delete this layout")).clicked() {
                self.docks.delete_current();
                self.docks.save_if_changed();
                ui.close();
            }
            ui.label(RichText::new("Drag a panel by its title (or the thin strip above it) to move it").size(ui_sz(11.0)).color(MUTED));
        });
    }

    fn log(&mut self, m: &str) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        self.log.push(format!("{}  {m}", crate::timefmt::et_hms(now)));
        if self.log.len() > 500 {
            self.log.remove(0);
        }
    }
}

/// Window size, position and maximised state, kept between runs.
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Debug)]
pub struct WinState {
    pub w: f32,
    pub h: f32,
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub maximized: bool,
}

impl WinState {
    fn path() -> Option<std::path::PathBuf> {
        crate::ecchart::store_dir().map(|d| d.join("window.json"))
    }

    pub fn load() -> Option<Self> {
        let w: Self = serde_json::from_str(&std::fs::read_to_string(Self::path()?).ok()?).ok()?;
        (w.w >= 400.0 && w.h >= 300.0 && w.w < 10000.0 && w.h < 10000.0).then_some(w)
    }

    fn save(&self) {
        if let Ok(s) = serde_json::to_string(self) {
            crate::ecchart::write_file(Self::path(), &s);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let ctx = &ctx;
        self.manage_enrich(ctx);
        self.manage_news(ctx);
        self.pump_news();
        self.pump();
        self.pump_enrich();
        self.handle_typing(ctx);
        let sym = if self.conn == Conn::On { self.market.symbol.clone() } else { "ABCD".to_string() };
        self.handle_chart_keys(ctx, &sym);
        self.handle_keymaps(ctx);
        self.persist_layout(ctx);
        self.persist_window(ctx);
        egui::Panel::top("banner")
            .exact_size(64.0)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(CARD).inner_margin(Margin::symmetric(14, 8)))
            .show_inside(root, |ui| self.banner(ui, ctx));

        match self.screen {
            Screen::Settings => {
                egui::CentralPanel::default().show_inside(root, |ui| self.settings(ui, ctx));
            }
            Screen::Workspace => {
                let live = self.conn == Conn::On;
                let symbol = if live { self.market.symbol.clone() } else { "ABCD".to_string() };
                // A chart starts from its default view again when its symbol or timeframe changes.
                for slot in 0..4 {
                    let key = (symbol.clone(), self.layout.chart_tfs[slot]);
                    if self.view_keys[slot] != key {
                        self.view_keys[slot] = key;
                        self.views[slot] = ChartView::default();
                    }
                }
                let fc = self.frame_ctx(live, symbol);
                let mut ds = self.docks.take();
                self.docks.apply_title_mode(&mut ds);
                let mut viewer = Viewer { app: &mut *self, fc: &fc, o: FrameOut::default() };
                let mut style = egui_dock::Style::from_egui(root.style());
                style.dock_area_padding = Some(Margin::same(3));
                style.main_surface_border_stroke = Stroke::NONE;
                style.separator.width = 4.0;
                style.separator.extra_interact_width = 4.0;
                style.separator.color_idle = BG;
                style.separator.color_hovered = BORDER;
                style.separator.color_dragged = BLUE;
                style.tab_bar.bg_fill = BG;
                style.tab_bar.height = 24.0;
                style.tab_bar.hline_color = BG;
                style.tab_bar.corner_radius = CornerRadius::ZERO;
                style.tab.tab_body.bg_fill = BG;
                style.tab.tab_body.stroke = Stroke::NONE;
                style.tab.tab_body.inner_margin = Margin::ZERO;
                style.tab.tab_body.corner_radius = CornerRadius::ZERO;
                style.tab.tab_body.hidden_tab_bar_drag_height = Some(6.0);
                // Titles are switched in the Layout menu, not per panel: no corner triangle.
                style.buttons.show_tab_bar_size = 0.0;
                style.buttons.show_tab_bar_hover_expand = 0.0;
                for (st, active) in [(&mut style.tab.active, true), (&mut style.tab.focused, true), (&mut style.tab.inactive, false), (&mut style.tab.hovered, false)] {
                    st.bg_fill = if active { CARD } else { BG };
                    st.text_color = if active { TEXT } else { MUTED };
                    st.outline_color = if active { BORDER } else { BG };
                    st.corner_radius = CornerRadius { nw: 6, ne: 6, sw: 0, se: 0 };
                }
                egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(root, |ui| {
                    egui_dock::DockArea::new(&mut ds)
                        .id(egui::Id::new("workspace_dock"))
                        .style(style)
                        .show_close_buttons(false)
                        .show_add_buttons(false)
                        .show_leaf_close_all_buttons(false)
                        .show_leaf_collapse_buttons(false)
                        .draggable_tabs(true)
                        .hidable_tab_bars(true)
                        .tab_context_menus(false)
                        .show_inside(ui, &mut viewer);
                });
                let o = std::mem::take(&mut viewer.o);
                self.docks.put(ds);
                if !ctx.input(|i| i.pointer.any_down()) {
                    self.docks.save_if_changed();
                }
                let FrameOut { picked, hover, annots_changed, mut order_act, save_orders_cfg, bracket_confirm, price_click, cancel_orders, modify_req, clicked_symbol, open_filters, toggled } = o;
                if cancel_orders && order_act.is_none() && live {
                    order_act = Some(OrderAction::Cancel);
                }
                if toggled {
                    self.refresh_scan();
                }
                if open_filters {
                    self.screen = Screen::Settings;
                }
                if let Some(sym) = clicked_symbol {
                    self.select_symbol(sym);
                }
                self.chart_hover = hover;
                if let Some(a) = order_act {
                    self.order_action(a);
                }
                if let Some((id, px)) = modify_req {
                    self.modify_leg(id, px);
                }
                if let Some((d, qty)) = bracket_confirm {
                    if self.cfg.orders.stage_chart && d.side == Side::Buy {
                        let req = crate::broker::BracketRequest { symbol: d.symbol, side: d.side, qty, kind: crate::orders::EntryKind::Limit(d.entry), stop: Some(d.stop), target: Some(d.tp), stop_slack: self.cfg.orders.stop_slack };
                        self.stage(req);
                    } else {
                        self.send_bracket(d, qty);
                    }
                }
                if let Some(px) = price_click {
                    self.trade.key_wait = None;
                    if let Some(km) = self.key_wait.take() {
                        self.complete_keymap(&km, Some(px));
                    }
                }
                if let Some(px) = self.trade.sell_at.take() {
                    self.sell_position_at(px);
                }
                if self.trade.key_wait.is_none() {
                    self.key_wait = None;
                }
                self.key_confirm_box(ctx);
                if save_orders_cfg {
                    let _ = self.cfg.save();
                }
                if annots_changed {
                    self.save_annotations();
                }
                for (slot, p) in picked.iter().enumerate() {
                    if let Some(t) = p {
                        if *t != self.layout.chart_tfs[slot] {
                            self.layout.chart_tfs[slot] = *t;
                            self.send_tfs();
                        }
                    }
                }
            }
        }
    }
}

/// Everything the panels need for one frame, computed once before the dock is drawn.
struct FrameCtx {
    live: bool,
    note: String,
    symbol: String,
    tfs: [Tf; 4],
    typing: String,
    depth_data: Option<DepthView>,
    order_env: OrderEnv,
    trade_env: TradeEnv,
    tape_data: Option<Vec<(f64, f64, TapeSide)>>,
    live_lines: Vec<crate::chart::LiveLine>,
}

/// What the panels report back during a frame.
#[derive(Default)]
struct FrameOut {
    picked: [Option<Tf>; 4],
    hover: bool,
    annots_changed: bool,
    order_act: Option<OrderAction>,
    save_orders_cfg: bool,
    bracket_confirm: Option<(Draft, f64)>,
    price_click: Option<f64>,
    cancel_orders: bool,
    modify_req: Option<(i32, f64)>,
    clicked_symbol: Option<String>,
    open_filters: bool,
    toggled: bool,
}

/// Draws the panels of the dock. It borrows the whole app so each panel can reach what it needs.
struct Viewer<'a> {
    app: &'a mut App,
    fc: &'a FrameCtx,
    o: FrameOut,
}

impl egui_dock::TabViewer for Viewer<'_> {
    type Tab = crate::dock::Tab;

    fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
        egui::Id::new(("dock-tab", *tab))
    }

    fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
        tab.title().into()
    }

    fn is_closeable(&self, _tab: &Self::Tab) -> bool {
        false
    }

    // Panels dock into the window; they do not float free of it.
    fn allowed_in_windows(&self, _tab: &mut Self::Tab) -> bool {
        false
    }

    fn scroll_bars(&self, _tab: &Self::Tab) -> [bool; 2] {
        [false, false]
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Self::Tab) {
        use crate::dock::Tab;
        let fc = self.fc;
        let app = &mut *self.app;
        let o = &mut self.o;
        match *tab {
            Tab::Scanner => card(ui, |ui| {
                let counts = app.scanner.counts();
                let burst_click = bursts_panel(ui, &app.bursts, &app.cfg.burst, app.scan_watched.len(), fc.live, &mut app.layout.burst_cols);
                ui.add_space(10.0);
                let s = scanner(ui, &app.scan_view, &app.scan_info, ScanCtx { connected: fc.live, received: app.scanner.received, current: &app.market.symbol, counts, on: &mut app.scan_on, cols: &mut app.layout.scan_cols, news: &app.news, news_window: if app.cfg.news { app.cfg.news_minutes as u64 * 60 } else { 0 } });
                o.clicked_symbol = s.clicked.or(burst_click);
                o.open_filters |= s.filters;
                o.toggled |= s.toggled;
            }),
            Tab::Chart(slot) => {
                let slot = slot as usize;
                let candles: &[Candle] = if fc.live { app.market.candles(fc.tfs[slot]) } else { &app.charts[slot].1[..] };
                card(ui, |ui| {
                    if slot == 0 {
                        let e = app.ec1.show(ui, &fc.symbol, fc.tfs[0], candles, &mut app.trade, &fc.trade_env, &fc.live_lines);
                        o.picked[0] = e.picked;
                        o.hover |= e.hover;
                        if e.confirm.is_some() {
                            o.bracket_confirm = e.confirm;
                        }
                        o.price_click = o.price_click.or(e.price_click);
                        o.cancel_orders |= e.cancel_orders;
                        o.modify_req = o.modify_req.or(e.modify);
                        return;
                    }
                    let mut annots = app.annots.entry(fc.symbol.clone()).or_default();
                    let mut ctl = ChartCtl { live: &fc.live_lines, trade: &mut app.trade, env: &fc.trade_env, views: &mut app.views, annots: &mut annots, tool: &mut app.tool, pending: &mut app.pending };
                    let c = chart_card(ui, slot, fc.tfs[slot], &fc.symbol, candles, &fc.note, &fc.typing, &mut ctl);
                    o.picked[slot] = c.picked;
                    o.hover |= c.hovered;
                    o.annots_changed |= c.annots_changed;
                    if c.confirm.is_some() {
                        o.bracket_confirm = c.confirm;
                    }
                    o.price_click = o.price_click.or(c.price_click);
                    o.modify_req = o.modify_req.or(c.modify);
                });
            }
            Tab::Depth => card(ui, |ui| depth(ui, fc.depth_data.as_ref(), &mut app.layout.depth_cols)),
            Tab::Order => card(ui, |ui| {
                if let Some(a) = order_entry(ui, &mut app.ord, &mut app.cfg.orders, &fc.order_env, &mut o.save_orders_cfg) {
                    o.order_act = Some(a);
                }
            }),
            Tab::Tape => card(ui, |ui| tape(ui, fc.tape_data.as_deref(), &app.tape, &fc.symbol)),
            Tab::Orders => card(ui, |ui| app.bottom_tabs(ui)),
            Tab::Positions => card(ui, |ui| app.book_window(ui)),
        }
    }
}

/// Ctrl, Shift, Alt and Super are reported as keys of their own; a hotkey is the key pressed with them.
fn is_modifier_key(k: egui::Key) -> bool {
    use egui::Key::*;
    matches!(k, ShiftLeft | ShiftRight | ControlLeft | ControlRight | AltLeft | AltRight | SuperLeft | SuperRight)
}

fn page_title(ui: &mut Ui, title: &str, text: &str) {
    ui.label(RichText::new(title).size(ui_sz(24.0)).strong());
    ui.add_space(2.0);
    ui.add(egui::Label::new(RichText::new(text).size(ui_sz(13.0)).color(MUTED)).wrap());
    ui.add_space(14.0);
}

/// A titled group of rows.
fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.label(RichText::new(title.to_uppercase()).size(ui_sz(11.0)).color(MUTED).strong());
    ui.add_space(4.0);
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    ui.add_space(14.0);
}

/// One setting: its name on the left (a short explanation under it), the controls on the right.
fn srow(ui: &mut Ui, label: &str, hint: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(Vec2::new(230.0, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(230.0);
            ui.label(RichText::new(label).size(ui_sz(14.0)));
        });
        add(ui);
    });
    if !hint.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(230.0 + ui.spacing().item_spacing.x);
            ui.add(egui::Label::new(RichText::new(hint).size(ui_sz(12.0)).color(MUTED)).wrap());
        });
    }
    ui.add_space(6.0);
}

fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(10))
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let h = ui.available_height();
    let w = ui.available_width();
    card_frame().show(ui, |ui| {
        ui.set_min_size(Vec2::new(w - 22.0, h - 22.0));
        ui.set_max_size(Vec2::new(w - 22.0, h - 22.0));
        add(ui)
    });
}

fn money(v: Option<f64>) -> (String, Color32) {
    match v {
        None => ("-".into(), MUTED),
        Some(v) => {
            let s = format!("{}${:.2}", if v < 0.0 { "-" } else { "" }, v.abs());
            (s, if v < 0.0 { RED } else if v > 0.0 { GREEN } else { TEXT })
        }
    }
}

fn kv(ui: &mut Ui, label: &str, value: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(label).size(ui_sz(11.0)).color(MUTED));
        ui.label(RichText::new(value).font(mono(15.0)).color(color));
    });
}

impl App {
    fn banner(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 26.0;
            ui.label(RichText::new("Tradedeck").strong().size(ui_sz(15.0)));
            let (dot, text) = match &self.conn {
                Conn::Off => (MUTED, "Not connected".to_string()),
                Conn::Connecting => (AMBER, "Connecting...".to_string()),
                Conn::On => (GREEN, format!("TWS connected ({})", self.cfg.address())),
                Conn::Failed(_) => (RED, "Connection failed (hover for details, or open Settings)".to_string()),
            };
            let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.5, dot);
            let status = ui.label(RichText::new(text).size(ui_sz(12.0)).color(MUTED));
            if let Conn::Failed(m) = &self.conn {
                status.on_hover_text(m.as_str());
            }
            if self.cfg.is_paper_port() {
                ui.label(RichText::new(" PAPER ").size(ui_sz(11.0)).strong().color(BG).background_color(BLUE));
            } else {
                ui.label(RichText::new(" LIVE PORT ").size(ui_sz(11.0)).strong().color(BG).background_color(RED));
            }
            if !self.acct.id.is_empty() {
                kv(ui, "ACCOUNT", &self.acct.id, TEXT);
            }
            let net_liq = self.acct.net_liq.map(|v| format!("${v:.2}")).unwrap_or("-".into());
            kv(ui, "BALANCE", &net_liq, TEXT);
            let day = self.acct.daily;
            let (s, c) = money(day);
            kv(ui, "NET P&L", &s, c);
            let (s, c) = money(self.acct.realized);
            kv(ui, "REALIZED", &s, c);
            let (s, c) = money(self.acct.unrealized);
            kv(ui, "UNREALIZED", &s, c);
            if self.acct.exec_comm.is_empty() {
                kv(ui, "COMMISSIONS", "$0.00", MUTED);
            } else {
                kv(ui, "COMMISSIONS", &format!("-${:.2}", self.acct.commissions), AMBER);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    self.edit = self.cfg.clone();
                    self.screen = if self.screen == Screen::Settings { Screen::Workspace } else { Screen::Settings };
                }
                if self.screen == Screen::Workspace {
                    self.layout_menu(ui);
                }
                match self.conn {
                    Conn::On | Conn::Connecting => {
                        if ui.button("Disconnect").clicked() {
                            self.disconnect();
                        }
                    }
                    _ => {
                        let ok = self.cfg.problem().is_none();
                        if ui.add_enabled(ok, egui::Button::new("Connect")).clicked() {
                            self.connect(ctx);
                        }
                    }
                }
            });
        });
    }

    fn settings(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // ---- footer: problems, notes and the buttons
        egui::Panel::bottom("settings_bar").show_separator_line(true).frame(egui::Frame::new().fill(CARD).inner_margin(Margin::symmetric(18, 10))).show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                let problem = self.edit.problem();
                let ok = problem.is_none();
                if ui.add_enabled(ok, egui::Button::new(RichText::new("Save and connect").strong().color(if ok { BG } else { MUTED })).fill(if ok { BLUE } else { BORDER }).min_size(Vec2::new(140.0, 30.0))).clicked() {
                    self.cfg = self.edit.clone();
                    self.note = match self.cfg.save() {
                        Ok(p) => format!("Saved to {}", p.display()),
                        Err(e) => format!("Could not save: {e}"),
                    };
                    self.connect(ctx);
                    self.screen = Screen::Workspace;
                }
                if ui.add_enabled(ok, egui::Button::new("Save").min_size(Vec2::new(80.0, 30.0))).clicked() {
                    self.cfg = self.edit.clone();
                    self.note = match self.cfg.save() {
                        Ok(p) => format!("Saved to {}", p.display()),
                        Err(e) => format!("Could not save: {e}"),
                    };
                }
                if ui.add(egui::Button::new("Back").min_size(Vec2::new(80.0, 30.0))).on_hover_text("Leave without saving").clicked() {
                    self.edit = self.cfg.clone();
                    self.recording = None;
                    self.screen = Screen::Workspace;
                }
                ui.add_space(8.0);
                if let Some(p) = problem {
                    ui.colored_label(RED, p);
                } else if let Conn::Failed(m) = &self.conn {
                    ui.colored_label(RED, m);
                } else if self.edit != self.cfg {
                    ui.label(RichText::new("Unsaved changes").color(AMBER));
                } else if !self.note.is_empty() {
                    ui.label(RichText::new(&self.note).size(ui_sz(12.0)).color(MUTED));
                }
            });
        });

        // ---- category list
        egui::Panel::left("settings_nav").exact_size(210.0).show_separator_line(true).frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(10, 14))).show_inside(ui, |ui| {
            ui.label(RichText::new("SETTINGS").size(ui_sz(11.0)).color(MUTED).strong());
            ui.add_space(8.0);
            for (page, label) in SettingsPage::ALL {
                let on = self.settings_page == page;
                let text = RichText::new(label).size(ui_sz(15.0)).color(if on { TEXT } else { MUTED });
                let b = egui::Button::new(text).fill(if on { CARD } else { Color32::TRANSPARENT }).stroke(Stroke::new(1.0, if on { BORDER } else { Color32::TRANSPARENT })).min_size(Vec2::new(ui.available_width(), 34.0));
                let r = ui.add(b);
                if page == SettingsPage::Keymaps && !self.edit.keymaps.is_empty() {
                    ui.painter().text(r.rect.right_center() - Vec2::new(10.0, 0.0), egui::Align2::RIGHT_CENTER, self.edit.keymaps.len().to_string(), mono(12.0), MUTED);
                }
                if r.clicked() {
                    self.settings_page = page;
                    self.recording = None;
                }
            }
        });

        // ---- the open category
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(26, 18))).show_inside(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.set_max_width(820.0);
                match self.settings_page {
                    SettingsPage::Connection => self.page_connection(ui),
                    SettingsPage::MarketData => self.page_market(ui),
                    SettingsPage::Scanner => self.page_scanner(ui),
                    SettingsPage::Bursts => self.page_bursts(ui),
                    SettingsPage::Orders => self.page_orders(ui),
                    SettingsPage::Keymaps => self.page_keymaps(ui, ctx),
                    SettingsPage::Interface => self.page_interface(ui),
                }
                ui.add_space(20.0);
            });
        });
    }

    fn page_connection(&mut self, ui: &mut Ui) {
        page_title(ui, "Connection", "TWS or IB Gateway must be running, with Edit > Global Configuration > API > Settings > \"Enable ActiveX and Socket Clients\" ticked.");
        section(ui, "TWS", |ui| {
            srow(ui, "Preset", "", |ui| {
                for (label, port, _) in PRESETS {
                    if ui.selectable_label(self.edit.port == *port, *label).clicked() {
                        self.edit.port = *port;
                    }
                }
            });
            srow(ui, "Host", "", |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.edit.host).desired_width(200.0));
            });
            srow(ui, "Port", "", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.port).range(1..=65535));
            });
            srow(ui, "Client ID", "Each program connected to TWS needs its own number.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.client_id).range(0..=999));
            });
            srow(ui, "Account", "Empty means the first account TWS reports.", |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.edit.account).hint_text("first account").desired_width(160.0));
                if !self.known_accounts.is_empty() {
                    egui::ComboBox::from_id_salt("acct").selected_text("pick").show_ui(ui, |ui| {
                        for a in self.known_accounts.clone() {
                            ui.selectable_value(&mut self.edit.account, a.clone(), a);
                        }
                    });
                }
            });
        });
        section(ui, "Safety and startup", |ui| {
            srow(ui, "Paper only", "Refuses to connect to a port that is not a paper port (7497 or 4002).", |ui| {
                ui.checkbox(&mut self.edit.paper_only, "on");
            });
            srow(ui, "Connect at start", "", |ui| {
                ui.checkbox(&mut self.edit.auto_connect, "connect when the app starts");
            });
        });
        if !self.log.is_empty() {
            section(ui, "Connection log", |ui| {
                egui::ScrollArea::vertical().max_height(160.0).stick_to_bottom(true).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(RichText::new(l).font(mono(12.0)).color(MUTED));
                    }
                });
            });
        }
    }

    fn page_market(&mut self, ui: &mut Ui) {
        page_title(ui, "Market data", "What is streamed and where the extra scanner columns come from.");
        section(ui, "Streaming", |ui| {
            srow(ui, "Start symbol", "The symbol shown after connecting.", |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.edit.symbol).desired_width(100.0));
            });
            srow(ui, "Data type", "", |ui| {
                egui::ComboBox::from_id_salt("kind").selected_text(self.edit.data_kind.label()).show_ui(ui, |ui| {
                    for k in DataKind::ALL {
                        ui.selectable_value(&mut self.edit.data_kind, k, k.label());
                    }
                });
            });
            srow(ui, "History", "", |ui| {
                ui.checkbox(&mut self.edit.extended_hours, "include pre-market and after-hours");
            });
        });
        section(ui, "Scanner columns (SEC and FINRA)", |ui| {
            srow(ui, "Fetch", "FLOAT, MCAP, SQZ and INTEL come from public SEC and FINRA data.", |ui| {
                ui.checkbox(&mut self.edit.enrich, "add the extra columns");
            });
            srow(ui, "SEC contact e-mail", "The SEC requires a real contact address in each request. It is also sent to the news feeds.", |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.edit.sec_contact).hint_text("you@example.com").desired_width(300.0));
            });
        });
        section(ui, "Breaking news (press-wire RSS)", |ui| {
            srow(ui, "News icon", "A press release that names a stock, e.g. (Nasdaq: ABCD), puts an icon in the scanner. Click it to open the release in the browser.", |ui| {
                ui.checkbox(&mut self.edit.news, "show it");
            });
            srow(ui, "Counts as breaking for", "Minutes. The icon is amber for the first 15.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.news_minutes).range(5..=1440).suffix(" min"));
            });
            srow(ui, "Feeds", "One RSS address per line, checked every minute. Add Business Wire or any other feed here.", |ui| {
                let mut text = self.edit.news_feeds.join("\n");
                if ui.add(egui::TextEdit::multiline(&mut text).desired_rows(4).desired_width(520.0).font(egui::TextStyle::Monospace)).changed() {
                    self.edit.news_feeds = text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                }
            });
            srow(ui, "", "", |ui| {
                if ui.button("Restore the default feeds").clicked() {
                    self.edit.news_feeds = crate::news::DEFAULT_FEEDS.iter().map(|s| s.to_string()).collect();
                }
            });
        });
    }

    fn page_scanner(&mut self, ui: &mut Ui) {
        page_title(ui, "Scanner", "How the merged list is built from the IBKR scans.");
        section(ui, "IBKR scans", |ui| {
            srow(ui, "Price range", "Applied by IBKR on the last price.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.scan_min_price).range(0.0..=1000.0).speed(0.1).prefix("$"));
                ui.label("to");
                ui.add(egui::DragValue::new(&mut self.edit.scan_max_price).range(0.0..=10000.0).speed(0.5).prefix("$"));
            });
            srow(ui, "Rows per scan", "IBKR returns at most 50.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.scan_rows).range(5..=50));
            });
            srow(ui, "Score weights", "One weight per scan: gainers, 3-min volume, hot by volume, gap, halted.", |ui| {
                for (k, kind) in crate::scan::KINDS.iter().enumerate() {
                    ui.label(RichText::new(kind.tag).size(ui_sz(11.0)).color(MUTED));
                    ui.add(egui::DragValue::new(&mut self.edit.scan_weights[k]).range(0.0..=5.0).speed(0.05));
                }
            });
        });
        section(ui, "The list you see", |ui| {
            srow(ui, "Rows shown", "", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.scan_show).range(5..=20));
            });
            srow(ui, "Symbols with live quotes", "Also the pool the burst detector watches.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.scan_pool).range(20..=80));
            });
            srow(ui, "Volume per minute weight", "Higher puts fast-trading symbols first.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.scan_vol_weight).range(0.0..=10.0).speed(0.05));
            });
            srow(ui, "Minimum $ per minute", "Rows trading less than this are hidden.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.scan_min_dollar_min).range(0.0..=1_000_000.0).speed(100.0));
            });
        });
    }

    fn page_bursts(&mut self, ui: &mut Ui) {
        page_title(ui, "Bursts", "Flags a symbol that moves and trades unusually fast, ahead of the IBKR scanner.");
        section(ui, "Detector", |ui| {
            srow(ui, "Detect bursts", "", |ui| {
                ui.checkbox(&mut self.edit.burst.enabled, "on");
            });
            srow(ui, "Price move", "Percent in the last minute, and how many times its typical move.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.burst.move_pct).range(0.1..=50.0).speed(0.1).suffix(" %"));
                ui.label("and");
                ui.add(egui::DragValue::new(&mut self.edit.burst.move_mult).range(0.0..=20.0).speed(0.1).suffix(" x typical"));
            });
            srow(ui, "Volume", "Times the recent per-minute volume.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.burst.vol_mult).range(0.0..=100.0).speed(0.1).suffix(" x"));
            });
            srow(ui, "Minimum traded (60 s)", "Shares and dollars.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.burst.min_shares).range(0.0..=1e7).speed(100.0).suffix(" sh"));
                ui.add(egui::DragValue::new(&mut self.edit.burst.min_dollars).range(0.0..=1e8).speed(500.0).prefix("$"));
            });
        });
        section(ui, "Which symbols", |ui| {
            srow(ui, "Price range", "", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.burst.price_min).range(0.0..=1000.0).speed(0.1).prefix("$"));
                ui.label("to");
                ui.add(egui::DragValue::new(&mut self.edit.burst.price_max).range(0.0..=10000.0).speed(0.5).prefix("$"));
            });
            srow(ui, "Maximum float", "0 means any.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.burst.float_max).range(0.0..=1e10).speed(100_000.0));
            });
            srow(ui, "Repeat after", "Seconds before the same symbol can be flagged again.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.burst.cooldown).range(0.0..=3600.0).speed(1.0).suffix(" s"));
            });
        });
    }

    fn page_orders(&mut self, ui: &mut Ui) {
        page_title(ui, "Orders", "Orders go to the connected account. Test on the paper account first.");
        section(ui, "Order entry", |ui| {
            srow(ui, "Order entry", "Off until you tick this. Nothing can be sent while it is off.", |ui| {
                ui.checkbox(&mut self.edit.orders.enabled, "enabled");
            });
            srow(ui, "Confirm each order", "Always on for a port that is not a paper port.", |ui| {
                ui.checkbox(&mut self.edit.orders.confirm, "ask before sending");
            });
            srow(ui, "Buys from a chart", "A buy placed with a click on a chart waits in Open positions until you press Transmit (its size can be changed there first).", |ui| {
                ui.checkbox(&mut self.edit.orders.stage_chart, "wait for Transmit");
            });
            srow(ui, "Short selling", "Lets a sell be larger than the position.", |ui| {
                ui.checkbox(&mut self.edit.orders.allow_short, "allow");
            });
        });
        section(ui, "Limits", |ui| {
            srow(ui, "Maximum shares", "Per order.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.orders.max_shares).range(1.0..=1e6).speed(50.0));
            });
            srow(ui, "Maximum dollars", "Per order.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.orders.max_dollars).range(10.0..=1e7).speed(100.0).prefix("$"));
            });
        });
        section(ui, "Buy and sell buttons", |ui| {
            srow(ui, "Price buffer", "BUY sends a limit at the ask plus this, SELL at the bid minus it. The built-in F1 to F4 keymaps start with this value as their offset; after that they are edited on the Keymaps page.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.orders.offset).range(0.0..=1.0).speed(0.005).prefix("$").fixed_decimals(3));
            });
            srow(ui, "Passive", "Join the near side instead of crossing the spread.", |ui| {
                ui.checkbox(&mut self.edit.orders.passive, "buy at the bid, sell at the ask");
            });
            srow(ui, "Immediate or cancel", "Instead of a day order.", |ui| {
                ui.checkbox(&mut self.edit.orders.ioc, "IOC");
            });
        });
        section(ui, "Chart brackets", |ui| {
            srow(ui, "Risk per bracket", "Shares = this divided by the distance from entry to stop.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.orders.risk_dollars).range(1.0..=1e5).speed(5.0).prefix("$"));
            });
            srow(ui, "Stop slack", "Stops are stop-limits (market stops are not accepted outside regular hours). The limit sits this far beyond the stop.", |ui| {
                ui.add(egui::DragValue::new(&mut self.edit.orders.stop_slack).range(0.0..=1.0).speed(0.005).prefix("$").fixed_decimals(3));
            });
        });
        section(ui, "Fixed keys", |ui| {
            for (k, d) in [("F1-F5, Ctrl+B, Ctrl+Shift+S", "Order hotkeys: see the Keymaps page"), ("Ctrl+H / Ctrl+T / Ctrl+Delete", "Level, trend line, clear drawings (the other three charts)")] {
                ui.horizontal(|ui| {
                    ui.add_sized([210.0, 18.0], egui::Label::new(RichText::new(k).font(mono(13.0))));
                    ui.label(RichText::new(d).size(ui_sz(12.0)).color(MUTED));
                });
            }
        });
    }

    fn page_keymaps(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        page_title(ui, "Keymaps", "Every hotkey lives here, including the built-in ones. Keys need Ctrl or Alt, or be a function key: plain letters type a ticker.");

        // Recording: the next key combination pressed becomes the hotkey.
        if let Some(i) = self.recording {
            let got = ctx.input(|inp| {
                inp.events.iter().find_map(|e| match e {
                    egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } if !is_modifier_key(*key) => Some((*key, *modifiers)),
                    _ => None,
                })
            });
            if let Some((key, m)) = got {
                if key == egui::Key::Escape {
                    self.recording = None;
                } else {
                    let h = crate::keymap::Hotkey { ctrl: m.ctrl, shift: m.shift, alt: m.alt, key };
                    match h.problem() {
                        Some(why) => self.note = format!("{}: {why}", h.text()),
                        None => {
                            if let Some(k) = self.edit.keymaps.get_mut(i) {
                                k.hotkey = h.text();
                            }
                            self.note.clear();
                            self.recording = None;
                        }
                    }
                }
            }
        }

        use crate::keymap::{Kind, Source};
        let mut remove: Option<usize> = None;
        let mut duplicate: Option<usize> = None;
        for i in 0..self.edit.keymaps.len() {
            let recording = self.recording == Some(i);
            let mut start_rec = false;
            let hk_problem = {
                let k = &self.edit.keymaps[i];
                if k.hotkey.is_empty() {
                    Some("no key yet".to_string())
                } else {
                    crate::keymap::Hotkey::parse(&k.hotkey).map_or(Some("not a valid key".to_string()), |h| h.problem())
                }
            };
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                let k = &mut self.edit.keymaps[i];
                ui.horizontal(|ui| {
                    ui.checkbox(&mut k.enabled, "").on_hover_text("Turn this keymap on or off");
                    ui.add(egui::TextEdit::singleline(&mut k.name).desired_width(170.0));
                    let key_text = if recording {
                        RichText::new("press the keys...").font(mono(14.0)).color(AMBER)
                    } else if k.hotkey.is_empty() {
                        RichText::new("no key").font(mono(14.0)).color(MUTED)
                    } else {
                        RichText::new(&k.hotkey).font(mono(14.0)).color(BLUE)
                    };
                    ui.add_sized([170.0, 24.0], egui::Label::new(key_text));
                    if ui.add(egui::Button::new(if recording { "Cancel" } else { "Record key" }).min_size(Vec2::new(90.0, 26.0))).on_hover_text("Click, then press the key combination (Esc cancels)").clicked() {
                        start_rec = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Delete").clicked() {
                            remove = Some(i);
                        }
                        if ui.button("Copy").clicked() {
                            duplicate = Some(i);
                        }
                    });
                });
                ui.add_space(4.0);
                egui::Grid::new(("km", i)).num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    ui.label(RichText::new("Action").color(MUTED));
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt(("kma", i)).selected_text(k.action.label()).show_ui(ui, |ui| {
                            for t in crate::keymap::Action::ALL {
                                ui.selectable_value(&mut k.action, t, t.label());
                            }
                        });
                        ui.label(RichText::new(match k.action {
                            crate::keymap::Action::Order => "sends the order described below",
                            crate::keymap::Action::Draft => "arms a bracket on the 1-minute chart: click a price, drag the lines, confirm",
                            crate::keymap::Action::Cancel => "cancels the open orders of the symbol on screen",
                        }).size(ui_sz(12.0)).color(MUTED));
                    });
                    ui.end_row();
                    let order = k.action == crate::keymap::Action::Order;
                    if k.action == crate::keymap::Action::Cancel {
                        return;
                    }
                    ui.label(RichText::new("Side").color(MUTED));
                    ui.horizontal(|ui| {
                        for (s, c) in [(Side::Buy, GREEN), (Side::Sell, RED)] {
                            let on = k.side == s;
                            let b = egui::Button::new(RichText::new(s.word()).color(if on { BG } else { c })).fill(if on { c } else { c.gamma_multiply(0.12) }).stroke(Stroke::new(1.0, c)).min_size(Vec2::new(70.0, 24.0));
                            if ui.add(b).clicked() {
                                k.side = s;
                            }
                        }
                    });
                    ui.end_row();
                    if !order {
                        // A chart bracket: how many shares it is for.
                        ui.label(RichText::new("Quantity").color(MUTED));
                        ui.horizontal(|ui| {
                            if k.size == crate::keymap::SizeKind::Percent {
                                k.size = crate::keymap::SizeKind::Panel;
                            }
                            let label = |t: crate::keymap::SizeKind| if t == crate::keymap::SizeKind::Panel { "Risk from Settings" } else { t.label() };
                            egui::ComboBox::from_id_salt(("kmq", i)).selected_text(label(k.size)).show_ui(ui, |ui| {
                                for t in crate::keymap::SizeKind::DRAFT {
                                    ui.selectable_value(&mut k.size, t, label(t));
                                }
                            });
                            match k.size {
                                crate::keymap::SizeKind::Risk => {
                                    ui.add(egui::DragValue::new(&mut k.size_value).range(1.0..=1e5).speed(5.0).prefix("$"));
                                    ui.label(RichText::new("lost if the stop is hit: shares = risk / stop distance").size(ui_sz(12.0)).color(MUTED));
                                }
                                crate::keymap::SizeKind::Shares => {
                                    ui.add(egui::DragValue::new(&mut k.size_value).range(1.0..=1e6).speed(10.0).suffix(" shares"));
                                }
                                crate::keymap::SizeKind::Dollars => {
                                    ui.add(egui::DragValue::new(&mut k.size_value).range(1.0..=1e7).speed(50.0).prefix("$"));
                                    ui.label(RichText::new("at the entry price").size(ui_sz(12.0)).color(MUTED));
                                }
                                _ => {
                                    ui.label(RichText::new("the risk set in Settings > Orders, over the stop distance").size(ui_sz(12.0)).color(MUTED));
                                }
                            }
                        });
                        ui.end_row();
                        return;
                    }
                    ui.label(RichText::new("Type").color(MUTED));
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt(("kmk", i)).selected_text(k.kind.label()).show_ui(ui, |ui| {
                            for t in Kind::ALL {
                                ui.selectable_value(&mut k.kind, t, t.label());
                            }
                        });
                        let hint = match k.kind {
                            Kind::Limit => "limit order",
                            Kind::Stop => "market stop: IBKR triggers it in regular hours only",
                            Kind::StopLimit => "stop-limit: also works pre-market; limit is the stop slack beyond the trigger",
                            Kind::Trail => "trailing stop: IBKR trails it in regular hours only",
                        };
                        ui.label(RichText::new(hint).size(ui_sz(12.0)).color(MUTED));
                    });
                    ui.end_row();
                    ui.label(RichText::new(if k.kind == Kind::Trail { "Trailing amount" } else { "Offset" }).color(MUTED));
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut k.offset).range(0.0..=1000.0).speed(0.5).suffix(" cents"));
                        ui.label(RichText::new(if k.side == Side::Buy { "above the price" } else { "below the price" }).size(ui_sz(12.0)).color(MUTED));
                    });
                    ui.end_row();
                    ui.label(RichText::new("Price").color(MUTED));
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt(("kmp", i)).selected_text(k.price.label()).show_ui(ui, |ui| {
                            for t in Source::ALL {
                                ui.selectable_value(&mut k.price, t, t.label());
                            }
                        });
                        if k.price == Source::Chart {
                            ui.label(RichText::new("press the key, then click a price on a chart").size(ui_sz(12.0)).color(MUTED));
                        }
                    });
                    ui.end_row();
                    ui.label(RichText::new("Quantity").color(MUTED));
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt(("kmq", i)).selected_text(k.size.label()).show_ui(ui, |ui| {
                            for t in crate::keymap::SizeKind::ALL {
                                ui.selectable_value(&mut k.size, t, t.label());
                            }
                        });
                        match k.size {
                            crate::keymap::SizeKind::Panel | crate::keymap::SizeKind::Risk => {
                                ui.label(RichText::new("the shares or $ amount set in the order panel").size(ui_sz(12.0)).color(MUTED));
                            }
                            crate::keymap::SizeKind::Shares => {
                                ui.add(egui::DragValue::new(&mut k.size_value).range(1.0..=1e6).speed(10.0).suffix(" shares"));
                            }
                            crate::keymap::SizeKind::Dollars => {
                                ui.add(egui::DragValue::new(&mut k.size_value).range(1.0..=1e7).speed(50.0).prefix("$"));
                            }
                            crate::keymap::SizeKind::Percent => {
                                ui.add(egui::DragValue::new(&mut k.size_value).range(1.0..=100.0).speed(1.0).suffix(" %"));
                                ui.label(RichText::new("of the open position").size(ui_sz(12.0)).color(MUTED));
                            }
                        }
                    });
                    ui.end_row();
                    ui.label(RichText::new("Bracket").color(MUTED));
                    ui.checkbox(&mut k.bracket.enabled, "attach take profit and stop loss");
                    ui.end_row();
                    if k.bracket.enabled {
                        ui.label(RichText::new("  Price base").color(MUTED));
                        egui::ComboBox::from_id_salt(("kmb", i)).selected_text(k.bracket.base.label()).show_ui(ui, |ui| {
                            for t in Source::ALL {
                                ui.selectable_value(&mut k.bracket.base, t, t.label());
                            }
                        });
                        ui.end_row();
                        let (up, down) = if k.side == Side::Buy { ("above", "below") } else { ("below", "above") };
                        ui.label(RichText::new("  Take profit").color(MUTED));
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut k.bracket.take_profit).range(0.0..=10000.0).speed(0.5).suffix(" cents"));
                            ui.label(RichText::new(format!("{up} the base (0 = none)")).size(ui_sz(12.0)).color(MUTED));
                        });
                        ui.end_row();
                        ui.label(RichText::new("  Stop loss").color(MUTED));
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut k.bracket.stop_loss).range(0.0..=10000.0).speed(0.5).suffix(" cents"));
                            ui.label(RichText::new(format!("{down} the base (0 = none)")).size(ui_sz(12.0)).color(MUTED));
                        });
                        ui.end_row();
                    }
                });
                ui.add_space(4.0);
                let summary = match k.action {
                    crate::keymap::Action::Order => k.summary(),
                    crate::keymap::Action::Draft => format!("{} bracket laid out on the chart, {}", k.side.word(), match k.size { crate::keymap::SizeKind::Risk => format!("${} risked at the stop", k.size_value), crate::keymap::SizeKind::Shares => format!("{} shares", k.size_value), crate::keymap::SizeKind::Dollars => format!("${} at the entry", k.size_value), _ => "sized by the risk in Settings".to_string() }),
                    crate::keymap::Action::Cancel => "Cancel this symbol's open orders".to_string(),
                };
                ui.label(RichText::new(summary).size(ui_sz(12.0)).color(MUTED));
                if let Some(p) = &hk_problem {
                    if k.enabled {
                        ui.label(RichText::new(p).size(ui_sz(12.0)).color(if k.hotkey.is_empty() { AMBER } else { RED }));
                    }
                }
            });
            ui.add_space(8.0);
            if start_rec {
                self.recording = if recording { None } else { Some(i) };
                self.note.clear();
            }
        }
        if let Some(i) = duplicate {
            let mut k = self.edit.keymaps[i].clone();
            k.name = format!("{} copy", k.name);
            k.hotkey.clear();
            self.edit.keymaps.insert(i + 1, k);
        }
        if let Some(i) = remove {
            self.edit.keymaps.remove(i);
            self.recording = None;
        }
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new("Add keymap").min_size(Vec2::new(120.0, 30.0))).clicked() {
                self.edit.keymaps.push(crate::keymap::KeyMap::default());
            }
            if ui.add(egui::Button::new("Restore built-in keys").min_size(Vec2::new(150.0, 30.0))).on_hover_text("Adds F1-F5, Ctrl+B and Ctrl+Shift+S back if they are missing (keys already in use are left alone)").clicked() {
                let mut tmp = self.edit.clone();
                let n = tmp.add_default_keymaps();
                self.edit.keymaps = tmp.keymaps;
                self.note.clear();
                self.keymap_note = if n == 0 { "Nothing to restore".into() } else { format!("Restored {n}") };
            }
            if !self.keymap_note.is_empty() {
                ui.label(RichText::new(&self.keymap_note).size(ui_sz(12.0)).color(MUTED));
            }
            if !self.edit.orders.enabled {
                ui.label(RichText::new("Order entry is off (Orders page): keymaps do nothing until it is on.").size(ui_sz(12.0)).color(AMBER));
            }
        });
        if self.recording.is_some() && !self.note.is_empty() {
            ui.colored_label(RED, &self.note);
        }
    }

    /// Settings > Interface > Fonts: the data font (numbers, tables) and the interface font, each with a size.
    fn fonts_section(&mut self, ui: &mut Ui) {
        if self.system_fonts.is_none() {
            self.system_fonts = Some(crate::theme::system_fonts());
        }
        let ctx = ui.ctx().clone();
        let mut f = self.cfg.font.clone();
        let fonts = self.system_fonts.clone().unwrap_or_default();
        section(ui, "Fonts", |ui| {
            for (n, (label, hint)) in [("Data font", "Numbers, prices, tables, depth and tape."), ("Interface font", "Labels, buttons, menus and headers.")].into_iter().enumerate() {
                let (path, size, default_name) = if n == 0 { (&mut f.data_path, &mut f.data_size, "Built-in (Kibernetyk Mono)") } else { (&mut f.ui_path, &mut f.ui_size, "Built-in (egui default)") };
                srow(ui, label, hint, |ui| {
                    let shown = if path.is_empty() { default_name.to_string() } else { fonts.iter().find(|(_, p)| p == path).map(|(n, _)| n.clone()).unwrap_or_else(|| path.clone()) };
                    egui::ComboBox::from_id_salt(("fontpick", n)).selected_text(shown).width(280.0).show_ui(ui, |ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.font_filter[n]).hint_text("search installed fonts").desired_width(260.0));
                        let q = self.font_filter[n].to_lowercase();
                        if ui.selectable_label(path.is_empty(), default_name).clicked() {
                            path.clear();
                        }
                        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                            for (name, p) in fonts.iter().filter(|(name, _)| q.is_empty() || name.to_lowercase().contains(&q)).take(400) {
                                if ui.selectable_label(path == p, name).on_hover_text(p).clicked() {
                                    *path = p.clone();
                                }
                            }
                        });
                    });
                    ui.add(egui::DragValue::new(size).range(8.0..=40.0).speed(0.2).suffix(" pt"));
                });
                srow(ui, "", "Or the path of any .ttf / .otf file:", |ui| {
                    ui.add(egui::TextEdit::singleline(path).desired_width(380.0).hint_text("/path/to/font.ttf"));
                });
            }
            srow(ui, "Built-in fonts", "Back to Kibernetyk Mono and egui's default font at 14 pt.", |ui| {
                if ui.button("Reset fonts").clicked() {
                    f = crate::config::FontCfg::default();
                }
            });
            if !self.font_note.is_empty() {
                ui.colored_label(RED, &self.font_note);
            }
            ui.label(RichText::new("Text is centred automatically: the vertical offset is measured from the font file. Very large sizes may not fit the fixed row heights of some panels.").size(ui_sz(12.0)).color(MUTED));
        });
        if f != self.cfg.font {
            self.font_note = crate::theme::apply_fonts(&ctx, &f).unwrap_or_default();
            self.cfg.font = f.clone();
            self.edit.font = f;
            let _ = self.cfg.save();
        }
    }

    fn page_interface(&mut self, ui: &mut Ui) {
        page_title(ui, "Interface", "Panel sizes are saved when you drag them.");
        self.fonts_section(ui);
        section(ui, "Layout", |ui| {
            srow(ui, "Panel sizes", "Puts the scanner, charts and tabs back to their default sizes.", |ui| {
                if ui.button("Reset panel sizes").clicked() {
                    self.layout = Layout::default();
                    self.layout_gen += 1;
                    self.docks.reset_current();
                }
            });
        });
    }

    /// The Open positions window: the orders that make up what is held now, and the ones still working, grouped as
    /// TWS groups a bracket (the entry, with its target and stop under it). A red X cancels a working order; a
    /// double-click on the Qty (or, before anything filled, the price) of a working order edits it.
    fn book_window(&mut self, ui: &mut Ui) {
        use crate::ledger::{episode, open_lots, Filled};
        struct Row {
            id: i32,
            child: bool,
            open: bool,
            buy: bool,
            tag: &'static str,
            symbol: String,
            time: u64,
            qty: f64,
            filled: f64,
            limit: Option<f64>,
            status: String,
            avg: Option<f64>,
            /// Dollars, and whether it is only what the order would make if it filled.
            pnl: Option<(f64, bool)>,
            /// A planned order that has not been transmitted (and its target and stop lines).
            staged: bool,
        }
        let mut widths = self.layout.book_cols;
        table_header(ui, "book", &["TIME", "SYMBOL", "ACTION", "QTY", "AVG PRICE", "P&L", ""], &mut widths);
        self.layout.book_cols = widths;

        // What makes up the positions held now (and which part of each buy is still open, first in first out).
        let mut by_sym: std::collections::HashMap<&str, Vec<Filled>> = Default::default();
        for o in self.orders.iter().filter(|o| o.filled > 0.0) {
            by_sym.entry(o.symbol.as_str()).or_default().push(Filled { id: o.id, buy: o.side == "BUY", time: o.time, filled: o.filled });
        }
        let mut keep: std::collections::HashSet<i32> = Default::default();
        let mut lots: std::collections::HashMap<i32, f64> = Default::default();
        for (sym, v) in &by_sym {
            if let Some(&(q, _)) = self.positions.get(*sym) {
                let ep = episode(v, q);
                let sub: Vec<Filled> = v.iter().filter(|o| ep.contains(&o.id)).cloned().collect();
                lots.extend(open_lots(&sub, q.signum()));
                keep.extend(ep);
            }
        }
        let shown = |o: &OrderRow| o.open || keep.contains(&o.id);
        let ids: std::collections::HashSet<i32> = self.orders.iter().map(|o| o.id).collect();
        let mut order: Vec<(usize, bool)> = Vec::new();
        for i in (0..self.orders.len()).rev() {
            let o = &self.orders[i];
            if o.parent != 0 && ids.contains(&o.parent) {
                continue;
            }
            let kids: Vec<usize> = (0..self.orders.len()).filter(|&k| self.orders[k].parent == o.id && o.id != 0).collect();
            if !shown(o) && !kids.iter().any(|&k| shown(&self.orders[k])) {
                continue;
            }
            order.push((i, false));
            order.extend(kids.into_iter().filter(|&k| shown(&self.orders[k])).map(|k| (k, true)));
        }
        let last_of = |sym: &str| -> Option<f64> { if sym == self.market.symbol { self.market.last } else { None }.or_else(|| self.scanner.quote(sym).map(|q| q.last)).filter(|p| *p > 0.0) };
        let rows: Vec<Row> = order
            .iter()
            .map(|&(i, child)| {
                let o = &self.orders[i];
                let (buy, sell) = (o.side == "BUY", o.side == "SELL");
                let avg = self.acct.order_avg_net(o.id, sell, o.filled, o.avg);
                let dir = if buy { 1.0 } else { -1.0 };
                let pnl = if let Some(v) = self.acct.order_pnl.get(&o.id).copied().filter(|_| sell) {
                    Some((v, false))
                } else if let (Some(rem), Some(a), Some(l)) = (lots.get(&o.id), avg, last_of(&o.symbol)) {
                    Some(((l - a) * rem * dir, false))
                } else if child && o.open && o.filled == 0.0 {
                    // An exit that has not filled: what it would make against the entry's average price.
                    let parent = self.orders.iter().find(|p| p.id == o.parent);
                    let pavg = parent.and_then(|p| self.acct.order_avg_net(p.id, p.side == "SELL", p.filled, p.avg));
                    match (pavg, o.limit, parent) {
                        (Some(pa), Some(px), Some(p)) => Some(((px - pa) * o.qty * if p.side == "BUY" { 1.0 } else { -1.0 }, true)),
                        _ => None,
                    }
                } else {
                    None
                };
                let k = o.kind.to_uppercase();
                let tag = if !child { "" } else if k.starts_with("STOP") || k.starts_with("STP") { "STOP" } else { "TP" };
                Row { id: o.id, child, open: o.open, buy, tag, symbol: o.symbol.clone(), time: o.time, qty: o.qty, filled: o.filled, limit: o.limit, status: o.status.clone(), avg, pnl, staged: false }
            })
            .collect();

        // Adding to a position does not add lines: the buys that have filled completely are one line for the symbol, its
        // quantity the sum and its price the average. (A buy still working keeps its own line until it has filled.)
        let rows: Vec<Row> = {
            let mergeable = |r: &Row| !r.child && r.buy && !r.open && r.filled > 0.0 && r.filled >= r.qty - 0.5;
            let mut blocks: Vec<(Row, Vec<Row>)> = Vec::new();
            for r in rows {
                if r.child {
                    if let Some(b) = blocks.last_mut() {
                        b.1.push(r);
                    }
                } else {
                    blocks.push((r, Vec::new()));
                }
            }
            let mut out: Vec<(Row, Vec<Row>)> = Vec::new();
            for (r, kids) in blocks {
                let at = if mergeable(&r) { out.iter().position(|(m, _)| mergeable(m) && m.symbol == r.symbol) } else { None };
                match at {
                    Some(i) => {
                        let m = &mut out[i].0;
                        m.avg = match (m.avg, r.avg) {
                            (Some(a), Some(b)) => Some((a * m.filled + b * r.filled) / (m.filled + r.filled)),
                            _ => None,
                        };
                        m.pnl = match (m.pnl, r.pnl) {
                            (Some((a, _)), Some((b, _))) => Some((a + b, false)),
                            (a, None) => a,
                            (None, b) => b,
                        };
                        m.qty += r.qty;
                        m.filled += r.filled;
                        if r.time < m.time {
                            m.time = r.time;
                            m.id = r.id;
                        }
                        out[i].1.extend(kids);
                    }
                    None => out.push((r, kids)),
                }
            }
            out.into_iter().flat_map(|(r, k)| std::iter::once(r).chain(k)).collect()
        };

        // Planned orders come first, newest on top, each with its target and stop under it.
        let rows: Vec<Row> = {
            let mut v: Vec<Row> = Vec::new();
            for st in self.staged.iter().rev() {
                let r = &st.req;
                let mk = |id: i32, child: bool, buy: bool, tag: &'static str, px: f64| Row {
                    id, child, open: false, buy, tag, symbol: r.symbol.clone(), time: st.time, qty: r.qty, filled: 0.0, limit: Some(px),
                    status: "Planned, not sent".into(), avg: None, pnl: None, staged: !child,
                };
                v.push(mk(st.id, false, r.side == Side::Buy, "PLAN", r.kind.price()));
                if let Some(p) = r.target {
                    v.push(mk(st.id - 1, true, r.side != Side::Buy, "TP", p));
                }
                if let Some(p) = r.stop {
                    v.push(mk(st.id - 2, true, r.side != Side::Buy, "STOP", p));
                }
            }
            v.extend(rows);
            v
        };

        let mut cancel: Option<i32> = None;
        let mut transmit: Option<i32> = None;
        let mut goto: Option<String> = None;
        let mut commit: Option<(i32, bool, String)> = None;
        let font = mono(14.0);
        let rh = dh(24.0);
        let ctx = ui.ctx().clone();
        let edit = &mut self.order_edit;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if rows.is_empty() {
                ui.label(RichText::new("No open positions or working orders.").font(font.clone()).color(MUTED));
            }
            for d in &rows {
                let (rect, row_r) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(widths.iter().sum::<f32>() + 40.0), rh), Sense::hover());
                let pt = ui.painter_at(rect);
                if row_r.hovered() {
                    pt.rect_filled(rect, CornerRadius::same(3), Color32::from_white_alpha(8));
                }
                let side_c = if d.buy { GREEN } else { RED };
                let qty_c = if d.filled >= d.qty - 0.5 && d.filled > 0.0 { GREEN } else if d.filled > 0.0 { AMBER } else { TEXT };
                let (avg_text, avg_c) = match (d.avg, d.limit) {
                    (Some(a), _) if d.filled > 0.0 => (fmt_price3(a), TEXT),
                    (_, Some(l)) => (fmt_price3(l), MUTED),
                    _ => ("-".into(), MUTED),
                };
                let (pnl_text, pnl_c) = match d.pnl {
                    Some((v, projected)) => {
                        let c = if v > 0.005 { GREEN } else if v < -0.005 { RED } else { TEXT };
                        (format!("{}{}${:.2}", if projected { "~" } else { "" }, if v < 0.0 { "-" } else { "+" }, v.abs()), if projected { c.gamma_multiply(0.6) } else { c })
                    }
                    None => ("-".to_string(), MUTED),
                };
                let cells: [(String, Color32); 7] = [
                    (crate::timefmt::et_hms(d.time), MUTED),
                    (d.symbol.clone(), TEXT),
                    (if d.buy { "BUY" } else { "SELL" }.to_string(), side_c),
                    (format!("{}/{}", fmt_size(d.filled), fmt_size(d.qty)), qty_c),
                    (avg_text, avg_c),
                    (if d.staged { String::new() } else { pnl_text }, pnl_c),
                    (String::new(), TEXT),
                ];
                let mut x = rect.min.x;
                for (c, (text, col)) in cells.iter().enumerate() {
                    let cell = Rect::from_min_size(Pos2::new(x, rect.min.y), Vec2::new(widths[c], rect.height()));
                    let indent = if c == 0 && d.child { 14.0 } else { 0.0 };
                    let col = if d.child && c < 2 { MUTED } else { *col };
                    let editing = edit.as_ref().is_some_and(|e| e.id == d.id && ((c == 4 && e.price) || (c == 3 && !e.price)));
                    if editing {
                        let e = edit.as_mut().unwrap();
                        let te = egui::TextEdit::singleline(&mut e.text).font(font.clone()).desired_width(cell.width()).margin(Margin::symmetric(2, 0));
                        let id = ui.id().with(("orderedit_text", e.id, e.price));
                        let mut out = ui.scope_builder(egui::UiBuilder::new().max_rect(cell), |ui| te.id(id).show(ui)).inner;
                        let resp = out.response.clone();
                        if e.fresh {
                            resp.request_focus();
                            // The whole number is selected, so typing replaces it.
                            let n = e.text.chars().count();
                            out.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
                            out.state.store(&ctx, id);
                            e.fresh = false;
                        }
                        if resp.lost_focus() {
                            if ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                                commit = Some((e.id, e.price, e.text.clone()));
                            }
                            *edit = None;
                        }
                    } else {
                        // The symbol is a link: a click loads it into the charts.
                        if c == 1 && !text.is_empty() {
                            let tw = pt.layout_no_wrap(text.clone(), font.clone(), col).size().x.min(cell.width());
                            let link = Rect::from_min_size(cell.min, Vec2::new(tw, cell.height()));
                            let r = ui.interact(link, ui.id().with(("booksym", d.id)), Sense::click());
                            if r.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                pt.line_segment([Pos2::new(link.min.x, rect.center().y + 9.0), Pos2::new(link.max.x, rect.center().y + 9.0)], Stroke::new(1.0, col));
                            }
                            if r.on_hover_text("Load into the charts").clicked() {
                                goto = Some(text.clone());
                            }
                        }
                        let painter = pt.with_clip_rect(cell);
                        let galley = painter.text(Pos2::new(x + indent, rect.center().y), Align2::LEFT_CENTER, text, font.clone(), col);
                        // An exit says which one it is, next to BUY / SELL.
                        if c == 2 && !d.tag.is_empty() {
                            painter.text(Pos2::new(galley.max.x + 8.0, rect.center().y), Align2::LEFT_CENTER, d.tag, mono(11.0), MUTED);
                        }
                        let editable = (d.open || d.staged) && ((c == 3) || (c == 4 && d.filled == 0.0 && d.limit.is_some() && !d.staged));
                        if editable {
                            let r = ui.interact(cell, ui.id().with(("bookedit", d.id, c)), Sense::click());
                            if r.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                                pt.rect_stroke(cell.shrink2(Vec2::new(0.0, 3.0)), CornerRadius::same(3), Stroke::new(1.0, BORDER), StrokeKind::Inside);
                            }
                            r.clone().on_hover_text(format!("{} - double-click to edit", d.status));
                            if r.double_clicked() {
                                let text = if c == 4 { d.limit.map(|p| format!("{p}")).unwrap_or_default() } else { format!("{}", d.qty) };
                                *edit = Some(OrderEdit { id: d.id, price: c == 4, text, fresh: true });
                            }
                        } else if c == 3 && !d.status.is_empty() {
                            ui.interact(cell, ui.id().with(("bookstat", d.id)), Sense::hover()).on_hover_text(d.status.clone());
                        }
                    }
                    // Hierarchy: a small elbow in front of an order that belongs to the one above.
                    if c == 0 && d.child {
                        let (ex, ey) = (cell.min.x + 5.0, rect.center().y);
                        pt.line_segment([Pos2::new(ex, rect.min.y), Pos2::new(ex, ey)], Stroke::new(1.0, MUTED));
                        pt.line_segment([Pos2::new(ex, ey), Pos2::new(ex + 6.0, ey)], Stroke::new(1.0, MUTED));
                    }
                    // A planned order: Transmit sends it.
                    if c == 5 && d.staged {
                        let br = Rect::from_min_size(Pos2::new(cell.min.x, rect.min.y + 2.0), Vec2::new(cell.width().min(86.0), rect.height() - 4.0));
                        let r = ui.interact(br, ui.id().with(("booktx", d.id)), Sense::click());
                        let fill = if r.hovered() { GREEN } else { GREEN.gamma_multiply(0.8) };
                        pt.rect_filled(br, CornerRadius::same(4), fill);
                        pt.text(br.center(), Align2::CENTER_CENTER, "Transmit", FontId::proportional(ui_sz(12.0)), BG);
                        if r.on_hover_text("Send this order to TWS").clicked() {
                            transmit = Some(d.id);
                        }
                    }
                    // The red X that cancels a working order (or throws away a planned one).
                    if c == 6 && (d.open || d.staged) {
                        let xr = Rect::from_center_size(Pos2::new(cell.min.x + 12.0, rect.center().y), Vec2::splat(16.0));
                        let r = ui.interact(xr, ui.id().with(("bookcancel", d.id)), Sense::click());
                        let hot = r.hovered();
                        if hot {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            pt.rect_filled(xr, CornerRadius::same(3), RED.gamma_multiply(0.25));
                        }
                        let k = 4.0;
                        let c0 = xr.center();
                        let st = Stroke::new(if hot { 2.2 } else { 1.8 }, RED);
                        pt.line_segment([c0 + Vec2::new(-k, -k), c0 + Vec2::new(k, k)], st);
                        pt.line_segment([c0 + Vec2::new(-k, k), c0 + Vec2::new(k, -k)], st);
                        if r.on_hover_text(if d.staged { "Discard this planned order" } else { "Cancel this order" }).clicked() {
                            cancel = Some(d.id);
                        }
                    }
                    x += widths[c] + 4.0;
                }
            }
        });
        if let Some(sym) = goto {
            self.select_symbol(sym);
        }
        if let Some(id) = transmit {
            self.transmit_staged(id);
        }
        if let Some(id) = cancel.filter(|id| *id < 0) {
            self.staged.retain(|s| s.id != id);
            self.log("ORDER  planned order discarded");
        }
        if let Some(id) = cancel.filter(|id| *id >= 0) {
            if let Some(h) = &self.handle {
                let _ = h.commands.send(crate::broker::Command::CancelOrder(id));
            }
        }
        if let Some((id, price, text)) = commit {
            match text.trim().replace(',', ".").parse::<f64>() {
                Ok(v) if v.is_finite() && v > 0.0 && id < 0 => {
                    // A planned order: only its size changes here.
                    if let Some(st) = self.staged.iter_mut().find(|s| s.id == id) {
                        st.req.qty = v.round().max(1.0);
                    }
                }
                Ok(v) if v.is_finite() && v > 0.0 => {
                    if price {
                        let v = if v >= 1.0 { (v * 100.0).round() / 100.0 } else { (v * 10000.0).round() / 10000.0 };
                        self.change_order(id, Some(v), None);
                    } else {
                        self.change_order(id, None, Some(v));
                    }
                }
                _ => self.log(&format!("ORDER  #{id} not changed: '{}' is not a valid number", text.trim())),
            }
        }
    }


    /// Every execution of the day, newest first. The fills of one order are a single line with a + in front, which
    /// opens into them (as in TWS): total quantity, average price, the latest time, the exchanges, the summed
    /// commissions and realized P&L.
    fn trades_table(&mut self, ui: &mut Ui) {
        let mut widths = self.layout.trades_cols;
        let money = |v: f64| (format!("{}${:.2}", if v < 0.0 { "-" } else { "+" }, v.abs()), if v > 0.005 { GREEN } else if v < -0.005 { RED } else { TEXT });
        let comm_cell = |c: Option<f64>| match c {
            Some(c) if c > 0.0 => (format!("${c:.2}"), AMBER),
            _ => ("-".to_string(), MUTED),
        };
        // (cells, group key if this line opens, is a fill inside a group)
        let mut rows: Vec<([(String, Color32); 8], Option<(String, bool)>, bool)> = Vec::new();
        for g in crate::ledger::group_trades(&self.trades) {
            let fills: Vec<&crate::ledger::Trade> = g.fills.iter().map(|&i| &self.trades[i]).collect();
            let fill_row = |t: &crate::ledger::Trade, nested: bool| {
                let pnl = match (t.sell, self.acct.exec_pnl.get(&t.key)) {
                    (true, Some(v)) => money(*v),
                    _ => ("-".to_string(), MUTED),
                };
                [
                    (crate::timefmt::et_hms(t.time), MUTED),
                    (t.symbol.clone(), if nested { MUTED } else { TEXT }),
                    (if t.sell { "SELL" } else { "BUY" }.to_string(), if t.sell { RED } else { GREEN }),
                    (fmt_size(t.shares), TEXT),
                    (fmt_price3(t.price), TEXT),
                    (t.exchange.clone(), MUTED),
                    comm_cell(self.acct.exec_comm.get(&t.key).copied()),
                    pnl,
                ]
            };
            if fills.len() == 1 {
                rows.push((fill_row(fills[0], false), None, false));
                continue;
            }
            let comm: f64 = fills.iter().map(|t| self.acct.exec_comm.get(&t.key).copied().unwrap_or(0.0)).sum();
            let pnls: Vec<f64> = fills.iter().filter(|t| t.sell).filter_map(|t| self.acct.exec_pnl.get(&t.key).copied()).collect();
            let exch = if g.exchanges.len() > 1 { format!("{} + {}", g.exchanges[0], g.exchanges.len() - 1) } else { g.exchanges[0].clone() };
            let head = [
                (crate::timefmt::et_hms(g.time), MUTED),
                (g.symbol.clone(), TEXT),
                (if g.sell { "SELL" } else { "BUY" }.to_string(), if g.sell { RED } else { GREEN }),
                (fmt_size(g.shares), TEXT),
                (fmt_price3(g.price), TEXT),
                (exch, MUTED),
                comm_cell(Some(comm)),
                if pnls.is_empty() { ("-".to_string(), MUTED) } else { money(pnls.iter().sum()) },
            ];
            let open = self.trades_open.contains(&g.key);
            rows.push((head, Some((g.key.clone(), open)), false));
            if open {
                for t in fills {
                    rows.push((fill_row(t, true), None, true));
                }
            }
        }
        let mut goto: Option<String> = None;
        let mut toggle: Option<String> = None;
        // The + box lives in a gutter of its own to the left of the table, whatever the font's character widths are.
        const GUTTER: f32 = 20.0;
        egui::Frame::NONE.inner_margin(Margin { left: GUTTER as i8, right: 0, top: 0, bottom: 0 }).show(ui, |ui| {
        table_header(ui, "trades", &["TIME", "SYMBOL", "ACTION", "QTY", "PRICE", "EXCHANGE", "COMMISSION", "REALIZED P&L"], &mut widths);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if rows.is_empty() {
                ui.label(RichText::new("No trades yet today.").font(mono(14.0)).color(MUTED));
            }
            for (cells, group, _nested) in &rows {
                let top = ui.cursor().min;
                if grid_row(ui, &widths, cells, 14.0, None, Some(1)).1 {
                    goto = Some(cells[1].0.clone());
                }
                if let Some((key, open)) = group {
                    // The + / - box in front of the time.
                    let r = Rect::from_min_size(top + Vec2::new(-GUTTER + 2.0, 3.0), Vec2::splat(13.0));
                    let resp = ui.interact(r.expand(2.0), ui.id().with(("tradegroup", key)), Sense::click());
                    let c = if resp.hovered() { TEXT } else { MUTED };
                    let p = ui.painter();
                    p.rect_stroke(r, CornerRadius::same(2), Stroke::new(1.0, c), StrokeKind::Inside);
                    p.line_segment([r.center() - Vec2::new(3.0, 0.0), r.center() + Vec2::new(3.0, 0.0)], Stroke::new(1.2, c));
                    if !*open {
                        p.line_segment([r.center() - Vec2::new(0.0, 3.0), r.center() + Vec2::new(0.0, 3.0)], Stroke::new(1.2, c));
                    }
                    if resp.on_hover_text(if *open { "Hide the fills" } else { "Show the fills of this order" }).clicked() {
                        toggle = Some(key.clone());
                    }
                }
            }
        });
        });
        self.layout.trades_cols = widths;
        if let Some(k) = toggle {
            if !self.trades_open.remove(&k) {
                self.trades_open.insert(k);
            }
        }
        if let Some(sym) = goto {
            self.select_symbol(sym);
        }
    }

    /// Today's trades added up per symbol.
    fn summary_table(&mut self, ui: &mut Ui) {
        let mut widths = self.layout.summary_cols;
        table_header(ui, "summary", &["SYMBOL", "QTY BUY", "QTY SELL", "NET POSITION", "AVG BUY", "AVG SELL", "COMMISSION", "P&L"], &mut widths);
        self.layout.summary_cols = widths;
        let sums = crate::ledger::summarize(&self.trades, &self.acct.exec_comm, &self.acct.exec_pnl);
        let money = |v: f64| (format!("{}${:.2}", if v < 0.0 { "-" } else { "+" }, v.abs()), if v > 0.005 { GREEN } else if v < -0.005 { RED } else { TEXT });
        let px = |v: Option<f64>| v.map(|p| (fmt_price3(p), TEXT)).unwrap_or(("-".to_string(), MUTED));
        let mut rows: Vec<[(String, Color32); 8]> = sums
            .iter()
            .map(|s| {
                [
                    (s.symbol.clone(), TEXT),
                    (fmt_size(s.buy_qty), GREEN),
                    (fmt_size(s.sell_qty), RED),
                    (if s.net() < 0.0 { format!("-{}", fmt_size(-s.net())) } else { fmt_size(s.net()) }, if s.net().abs() < 0.5 { MUTED } else { TEXT }),
                    px(s.avg_buy()),
                    px(s.avg_sell()),
                    (format!("${:.2}", s.comm), if s.comm > 0.0 { AMBER } else { MUTED }),
                    money(s.pnl),
                ]
            })
            .collect();
        let total_comm: f64 = sums.iter().map(|s| s.comm).sum();
        let total_pnl: f64 = sums.iter().map(|s| s.pnl).sum();
        let n = rows.len();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if rows.is_empty() {
                ui.label(RichText::new("No trades yet today.").font(mono(14.0)).color(MUTED));
            }
            for (i, cells) in rows.iter().enumerate() {
                if grid_row(ui, &widths, cells, 14.0, None, Some(0)).1 {
                    self.pending_goto = Some(sums[i].symbol.clone());
                }
            }
            if n > 1 {
                ui.separator();
                let total = [("TOTAL".to_string(), MUTED), (String::new(), TEXT), (String::new(), TEXT), (String::new(), TEXT), (String::new(), TEXT), (String::new(), TEXT), (format!("${total_comm:.2}"), AMBER), money(total_pnl)];
                grid_row(ui, &widths, &total, 14.0, None, None);
            }
        });
        rows.clear();
        if let Some(sym) = self.pending_goto.take() {
            self.select_symbol(sym);
        }
    }

    fn bottom_tabs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, BottomTab::Trades, "Trades");
            ui.selectable_value(&mut self.tab, BottomTab::Summary, "Summary");
            ui.selectable_value(&mut self.tab, BottomTab::Log, "Log");
            let note = match self.tab {
                BottomTab::Trades => format!("{} trades today", self.trades.len()),
                BottomTab::Summary => format!("{} symbol(s)", self.trades.iter().map(|t| t.symbol.as_str()).collect::<std::collections::HashSet<_>>().len()),
                BottomTab::Log => format!("{} messages", self.log.len()),
            };
            ui.label(RichText::new(note).size(ui_sz(11.0)).color(MUTED));
        });
        ui.separator();
        match self.tab {
            BottomTab::Log => {
                egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                    if self.log.is_empty() {
                        ui.label(RichText::new("Nothing logged yet.").font(mono(14.0)).color(MUTED));
                    }
                    // One read-only text box, so the text can be selected across lines and copied (Ctrl+C, Ctrl+A).
                    let all = self.log.iter().map(|l| l.as_str()).collect::<Vec<_>>().join("\n");
                    let mut text: &str = &all;
                    let mut layouter = |ui: &Ui, t: &dyn egui::TextBuffer, wrap: f32| {
                        let mut job = egui::text::LayoutJob::default();
                        job.wrap.max_width = wrap;
                        for (i, line) in t.as_str().split('\n').enumerate() {
                            let bad = ["fail", "error", "could not", "refused", "not "].iter().any(|k| line.to_lowercase().contains(k));
                            if i > 0 {
                                job.append("\n", 0.0, egui::TextFormat::default());
                            }
                            job.append(line, 0.0, egui::TextFormat::simple(mono(14.0), if bad { AMBER } else { TEXT }));
                        }
                        ui.fonts_mut(|f| f.layout_job(job))
                    };
                    let r = ui.add_sized(
                        ui.available_size_before_wrap(),
                        egui::TextEdit::multiline(&mut text).font(mono(14.0)).frame(egui::Frame::NONE).desired_width(f32::INFINITY).layouter(&mut layouter),
                    );
                    r.context_menu(|ui| {
                        if ui.button("Copy the whole log").clicked() {
                            ui.ctx().copy_text(all.clone());
                            ui.close();
                        }
                    });
                });
            }
            BottomTab::Trades => self.trades_table(ui),
            BottomTab::Summary => self.summary_table(ui),
        }
    }
}

/// One fixed-width row of cells; returns true if the row's button was clicked.
/// Column titles of a table; each column's right edge can be dragged to make it wider or narrower.
/// The rows below (see `grid_row`) use the same `widths`.
fn table_header(ui: &mut Ui, id: &str, titles: &[&str], widths: &mut [f32]) {
    let spacing = 4.0;
    let (hrect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ui_sz(18.0)), Sense::hover());
    let mut x = hrect.min.x;
    for (c, t) in titles.iter().enumerate() {
        let col = Rect::from_min_size(Pos2::new(x, hrect.min.y), Vec2::new(widths[c], hrect.height()));
        ui.painter().with_clip_rect(col).text(Pos2::new(x, hrect.center().y), Align2::LEFT_CENTER, *t, FontId::proportional(ui_sz(11.0)), MUTED);
        let edge = x + widths[c] + spacing / 2.0;
        let grab = Rect::from_center_size(Pos2::new(edge, hrect.center().y), Vec2::new(10.0, hrect.height()));
        let r = ui.interact(grab, ui.id().with((id, "col", c)), Sense::drag());
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
            ui.painter().line_segment([Pos2::new(edge, hrect.min.y + 2.0), Pos2::new(edge, hrect.max.y - 2.0)], Stroke::new(1.5, BLUE));
        }
        if r.dragged() {
            widths[c] = (widths[c] + r.drag_delta().x).clamp(24.0, 600.0);
        }
        x += widths[c] + spacing;
    }
}

/// One row of fixed-width cells. `link` is the index of a cell that acts as a link; returns whether the row's button
/// was clicked and whether the link was.
fn grid_row(ui: &mut Ui, widths: &[f32], cells: &[(String, Color32)], size: f32, button: Option<&str>, link: Option<usize>) -> (bool, bool) {
    let mut clicked = false;
    let mut linked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (i, (t, c)) in cells.iter().enumerate() {
            let w = widths.get(i).copied().unwrap_or(90.0);
            let rt = if size >= 14.0 { RichText::new(t).font(mono(size)).color(*c) } else { RichText::new(t).size(ui_sz(size)).color(*c) };
            let rh = if size >= 14.0 { mono(size).size + 4.0 } else { ui_sz(size) + 4.0 };
            ui.allocate_ui_with_layout(Vec2::new(w, rh), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_size(Vec2::new(w, rh));
                ui.set_max_width(w);
                if link == Some(i) {
                    let r = ui.add(egui::Label::new(rt).truncate().sense(Sense::click()));
                    if r.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        let u = r.rect.shrink2(Vec2::new(0.0, 1.0));
                        ui.painter().line_segment([u.left_bottom(), u.right_bottom()], Stroke::new(1.0, *c));
                    }
                    linked = r.on_hover_text("Load into the charts").clicked();
                } else {
                    ui.add(egui::Label::new(rt).truncate());
                }
            });
        }
        if let Some(b) = button {
            clicked = ui.small_button(b).clicked();
        }
    });
    (clicked, linked)
}

fn title(ui: &mut Ui, text: &str, note: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(text).strong().size(ui_sz(13.0)));
        ui.label(RichText::new(note).size(ui_sz(11.0)).color(MUTED));
    });
}

fn compact(v: f64) -> String {
    if v >= 1e9 {
        format!("{:.1}B", v / 1e9)
    } else if v >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if v >= 1e3 {
        format!("{:.0}K", v / 1e3)
    } else {
        format!("{v:.0}")
    }
}

/// Symbols of the merged scanner list that get live quotes (the rest show scan data only).
/// Symbols of the scanner list that get SEC data (INTEL, FLOAT, MCAP).
const ENRICH_TOP: usize = 60;

/// The bursts list: newest first, the age counts up, the freshest rows glow.
fn bursts_panel(ui: &mut Ui, bursts: &[crate::burst::Burst], params: &crate::burst::BurstParams, watching: usize, connected: bool, widths: &mut [f32; 5]) -> Option<String> {
    let now = crate::burst::now_secs();
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("BURSTS · {}", bursts.len())).font(mono(13.0)).color(AMBER));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if connected {
                ui.label(RichText::new(format!("watching {watching}")).font(mono(12.0)).color(MUTED));
            }
        });
    });
    ui.add_space(4.0);
    if !params.enabled {
        ui.label(RichText::new("Burst detector is off (Settings).").size(ui_sz(12.0)).color(MUTED));
        return None;
    }
    if bursts.is_empty() {
        let msg = if connected {
            format!("Waiting for a stock to move {:.1}% in 60 s on {:.0}x volume.", params.move_pct, params.vol_mult)
        } else {
            "Connect to TWS to start the detector.".to_string()
        };
        ui.label(RichText::new(msg).size(ui_sz(12.0)).color(MUTED));
        return None;
    }
    table_header(ui, "bursts", &["AGE", "SYM", "PRICE", "MOVE", "VOL"], widths);
    let widths = *widths;
    egui::ScrollArea::vertical().id_salt("bursts").max_height(6.0 * 28.0).auto_shrink([false, true]).show(ui, |ui| {
        for b in bursts {
            let age = (now - b.t).max(0.0);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), dh(28.0)), Sense::click());
            let p = ui.painter_at(rect);
            if age < 12.0 {
                p.rect_filled(rect, CornerRadius::same(4), AMBER.gamma_multiply(0.30 * (1.0 - (age / 12.0) as f32)));
            } else if resp.hovered() {
                p.rect_filled(rect, CornerRadius::same(4), BLUE.gamma_multiply(0.10));
            }
            p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, GRID));
            let age_txt = if age < 90.0 { format!("{:.0}s", age) } else { format!("{:.0}m", age / 60.0) };
            let cells: [(String, Color32); 5] = [
                (age_txt, if age < 12.0 { AMBER } else { MUTED }),
                (b.symbol.clone(), TEXT),
                (fmt_price(b.price), TEXT),
                (format!("{:+.1}%", b.move_pct), GREEN),
                (format!("{:.0}×", b.vol_ratio), if b.vol_ratio >= 10.0 { AMBER } else { TEXT }),
            ];
            let mut x = rect.min.x;
            for (i, (t, c)) in cells.iter().enumerate() {
                p.with_clip_rect(Rect::from_min_size(Pos2::new(x, rect.min.y), Vec2::new(widths[i], rect.height()))).text(Pos2::new(x, rect.center().y), Align2::LEFT_CENTER, t, mono(15.0), *c);
                x += widths[i] + 4.0;
            }
            p.text(Pos2::new(rect.max.x - 4.0, rect.center().y), Align2::RIGHT_CENTER, format!("${}", compact(b.dollars())), mono(12.0), MUTED);
            let tip = format!(
                "{}  {:+.1}% in the last 60 s\nvolume {} shares (${}), {:.1}x normal\n{}",
                b.symbol,
                b.move_pct,
                compact(b.vol60),
                compact(b.dollars()),
                b.vol_ratio,
                b.move_ratio.map(|r| format!("move is {r:.1}x this stock's typical 60 s move")).unwrap_or_else(|| "typical move not known yet".into()),
            );
            let resp = resp.on_hover_text(tip);
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                clicked = Some(b.symbol.clone());
            }
        }
    });
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    clicked
}

struct ScanCtx<'a> {
    connected: bool,
    received: bool,
    current: &'a str,
    counts: [usize; 5],
    on: &'a mut [bool; 5],
    cols: &'a mut [f32; 8],
    news: &'a crate::news::NewsMap,
    /// How long an item counts as breaking, in seconds (0 = no icons).
    news_window: u64,
}

#[derive(Default)]
struct ScanOut {
    clicked: Option<String>,
    filters: bool,
    toggled: bool,
    cols_changed: bool,
}

/// A small newspaper: a rounded page with a heading block and text lines.
fn news_icon(ui: &Ui, rect: Rect, col: Color32) {
    let p = ui.painter();
    let r = Rect::from_center_size(rect.center(), Vec2::new(16.0, 13.0));
    p.rect_stroke(r, CornerRadius::same(2), Stroke::new(1.5, col), StrokeKind::Inside);
    p.rect_filled(Rect::from_min_size(r.min + Vec2::new(3.0, 3.0), Vec2::new(4.0, 4.0)), 0.0, col);
    for k in 0..3 {
        let y = r.min.y + 3.5 + k as f32 * 2.8;
        let x0 = if k == 0 { r.min.x + 9.0 } else { r.min.x + 3.0 };
        p.line_segment([Pos2::new(x0, y), Pos2::new(r.max.x - 3.0, y)], Stroke::new(1.0, col));
    }
}

fn pill(ui: &mut Ui, text: &str, col: Color32) {
    egui::Frame::new().fill(col.gamma_multiply(0.18)).corner_radius(CornerRadius::same(4)).inner_margin(Margin::symmetric(6, 1)).show(ui, |ui| {
        ui.label(RichText::new(text).font(mono(12.0)).color(col));
    });
}

/// The scanner column: header, scan chips, merged table. Clicking a row loads that symbol.
fn scanner(ui: &mut Ui, rows: &[crate::scan::Merged], infos: &[crate::intel::RowInfo], cx: ScanCtx) -> ScanOut {
    let mut out = ScanOut::default();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("SCANNER · {} STOCKS", rows.len())).font(mono(13.0)).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Filters").clicked() {
                out.filters = true;
            }
            if cx.connected {
                ui.label(RichText::new(crate::timefmt::et_hms(now)).font(mono(13.0)).color(MUTED));
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            }
        });
    });
    ui.add_space(4.0);
    // One chip per scan: the dot shows whether it returned anything; click to include / exclude it.
    let names = ["% gainers", "3-min volume", "hot by volume", "high gap", "halted"];
    ui.horizontal_wrapped(|ui| {
        for k in 0..5 {
            let dot = if !cx.connected || cx.counts[k] == 0 { MUTED } else if k == 4 { AMBER } else { GREEN };
            let on = cx.on[k];
            let galley_w = 24.0 + ui.painter().layout_no_wrap(names[k].to_string(), mono(12.0), TEXT).size().x + 10.0;
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(galley_w, 24.0), Sense::click());
            let bg = if resp.hovered() { CARD.gamma_multiply(1.6) } else { BG };
            ui.painter().rect_filled(rect, CornerRadius::same(12), bg);
            ui.painter().rect_stroke(rect, CornerRadius::same(12), Stroke::new(1.0, if on { BORDER } else { GRID }), StrokeKind::Inside);
            ui.painter().circle_filled(Pos2::new(rect.min.x + 12.0, rect.center().y), 3.0, if on { dot } else { MUTED.gamma_multiply(0.4) });
            ui.painter().text(Pos2::new(rect.min.x + 22.0, rect.center().y), Align2::LEFT_CENTER, names[k], mono(12.0), if on { TEXT } else { MUTED.gamma_multiply(0.6) });
            if resp.clicked() {
                cx.on[k] = !cx.on[k];
                out.toggled = true;
            }
        }
    });
    ui.add_space(6.0);
    if rows.is_empty() {
        let msg = if !cx.connected {
            "Connect to TWS to run the scans."
        } else if cx.received {
            "No stocks match the selected scans (try widening the price range under Filters)."
        } else {
            "Waiting for the first scan results. Outside pre-market and regular hours they can be empty."
        };
        ui.label(RichText::new(msg).size(ui_sz(12.0)).color(MUTED));
        return out;
    }
    let (font, head) = (mono(15.0), 11.0);
    let gap = 6.0;
    // Header: column titles with a drag handle on each right edge.
    let (hrect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::hover());
    let mut x = hrect.min.x;
    for (c, h) in ["#", "SYM", "PRICE", "CHG%", "RVOL", "SQZ", "INTEL", "FLOAT"].iter().enumerate() {
        ui.painter().text(Pos2::new(x, hrect.center().y), Align2::LEFT_CENTER, *h, mono(head + 1.0), MUTED);
        let edge = x + cx.cols[c] + gap / 2.0;
        let grab = Rect::from_center_size(Pos2::new(edge, hrect.center().y), Vec2::new(10.0, hrect.height()));
        let r = ui.interact(grab, ui.id().with(("scancol", c)), Sense::drag());
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
            ui.painter().line_segment([Pos2::new(edge, hrect.min.y + 3.0), Pos2::new(edge, hrect.max.y - 3.0)], Stroke::new(1.5, BLUE));
        }
        if r.dragged() {
            cx.cols[c] = (cx.cols[c] + r.drag_delta().x).clamp(22.0, 400.0);
            out.cols_changed = true;
        }
        x += cx.cols[c] + gap;
    }
    let widths: [f32; 8] = *cx.cols;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (i, m) in rows.iter().enumerate() {
            let info = infos.get(i).cloned().unwrap_or_default();
            let selected = m.symbol == cx.current;
            let (row_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), dh(34.0)), Sense::hover());
            if selected {
                ui.painter().rect_filled(row_rect, 0.0, BLUE.gamma_multiply(0.10));
            }
            ui.painter().line_segment([row_rect.left_bottom(), row_rect.right_bottom()], Stroke::new(1.0, GRID));
            let q = &m.quote;
            let tip = format!(
                "{}\nprice {}   volume {}\naverage volume {}\nvolume per minute {}\nscans: {}{}{}",
                m.symbol,
                if q.last > 0.0 { fmt_price(q.last) } else { "-".into() },
                if q.volume > 0.0 { compact(q.volume) } else { "-".into() },
                if q.avg_volume > 0.0 { compact(q.avg_volume) } else { "-".into() },
                match (m.vol_rate, m.rate_rel) {
                    (Some(r), Some(rel)) => format!("{} (${} per minute, {rel:.1}x normal)", compact(r), compact(r * q.last)),
                    (Some(r), None) => format!("{} (${} per minute)", compact(r), compact(r * q.last)),
                    _ => "measuring...".into(),
                },
                m.scans.iter().map(|&k| crate::scan::KINDS[k].tag).collect::<Vec<_>>().join(" "),
                if q.shortable_known { format!("\nshares available to short {}", compact(q.shortable)) } else { String::new() },
                [
                    info.mcap.map(|v| format!("market cap {}", compact(v))),
                    info.short_pct.map(|v| format!("short interest {:.1}% of float", v * 100.0)),
                    info.days_to_cover.map(|v| format!("days to cover {v:.1}")),
                ]
                .iter()
                .flatten()
                .map(|l| format!("\n{l}"))
                .collect::<String>(),
            );
            let mut x = row_rect.min.x;
            let mut cell = |c: usize, add: &mut dyn FnMut(&mut Ui)| {
                let r = Rect::from_min_size(Pos2::new(x, row_rect.min.y), Vec2::new(widths[c], row_rect.height()));
                x += widths[c] + gap;
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
                child.set_clip_rect(r.intersect(ui.clip_rect()));
                add(&mut child);
            };
            let dash = |ui: &mut Ui| {
                ui.label(RichText::new("-").font(mono(15.0)).color(MUTED));
            };
            let fresh: Vec<&crate::news::NewsItem> = cx.news.get(&crate::enrich::norm_symbol(&m.symbol)).map(|v| v.iter().filter(|n| now.saturating_sub(n.ts) <= cx.news_window).collect()).unwrap_or_default();
            cell(0, &mut |ui| {
                // Breaking news replaces the row number with a clickable icon.
                if let Some(newest) = fresh.first() {
                    let (rect, r) = ui.allocate_exact_size(Vec2::new(20.0, 18.0), Sense::click());
                    let col = if now.saturating_sub(newest.ts) <= 15 * 60 { AMBER } else { BLUE };
                    news_icon(ui, rect, if r.hovered() { col } else { col.gamma_multiply(0.85) });
                    let tip = fresh.iter().take(3).map(|n| format!("{}\n   {} · {}", n.title, n.source, crate::news::age(n.ts, now))).collect::<Vec<_>>().join("\n\n");
                    let r = r.on_hover_text(format!("{tip}\n\nClick to open the newest in the browser"));
                    if r.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if r.clicked() {
                        let _ = open::that_detached(&newest.link);
                    }
                } else {
                    ui.label(RichText::new(format!("{}", i + 1)).font(font.clone()).color(MUTED));
                }
            });
            cell(1, &mut |ui| {
                let col = if selected { BLUE } else { TEXT };
                let r = ui.add(egui::Label::new(RichText::new(&m.symbol).font(font.clone()).color(col)).sense(Sense::click())).on_hover_text(tip.clone());
                if r.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if r.clicked() {
                    out.clicked = Some(m.symbol.clone());
                }
            });
            cell(2, &mut |ui| {
                if q.last > 0.0 {
                    ui.label(RichText::new(fmt_price(q.last)).font(font.clone()));
                } else {
                    dash(ui);
                }
            });
            cell(3, &mut |ui| match q.chg() {
                Some(c) => {
                    ui.label(RichText::new(format!("{c:+.1}%")).font(font.clone()).color(if c >= 0.0 { GREEN } else { RED }));
                }
                None => dash(ui),
            });
            cell(4, &mut |ui| match q.rvol() {
                Some(r) => {
                    ui.label(RichText::new(format!("{r:.1}×")).font(font.clone()).color(if r >= 5.0 { AMBER } else { TEXT }));
                }
                None => dash(ui),
            });
            cell(5, &mut |ui| match info.sqz {
                Some(v) => {
                    ui.label(RichText::new(format!("{v}")).font(font.clone()).color(if v >= 70 { AMBER } else { TEXT }));
                }
                None => dash(ui),
            });
            cell(6, &mut |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let mut shown = 0;
                if m.scans.contains(&4) {
                    pill(ui, "HALT", AMBER);
                    shown += 1;
                }
                for t in info.tags.iter().take(2usize.saturating_sub(shown)) {
                    let c = match t.tone {
                        crate::intel::Tone::Info => BLUE,
                        crate::intel::Tone::Warn => AMBER,
                        crate::intel::Tone::Bad => RED,
                    };
                    pill(ui, &t.text, c);
                    shown += 1;
                }
                if shown == 0 {
                    dash(ui);
                }
            });
            cell(7, &mut |ui| {
                let (v, approx) = (info.float, info.float_approx);
                match v {
                    Some(v) => {
                        ui.label(RichText::new(format!("{}{}", if approx { "~" } else { "" }, compact(v))).font(font.clone()).color(MUTED));
                    }
                    None => dash(ui),
                }
            });
        }
    });
    out
}

struct Row {
    price: f64,
    size: f64,
    exch: String,
}

#[derive(Default)]
struct OrderUi {
    shares_txt: String,
    dollars_txt: String,
    inited: bool,
    /// Why the last click did not place an order.
    msg: String,
    /// Latest order status line from TWS.
    status: String,
    /// Waiting for confirmation: (symbol, order).
    pending: Option<(String, crate::orders::Plan)>,
    /// A button or hotkey was used; handled at the end of the frame.
    request: Option<OrderReq>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum OrderReq {
    Buy,
    Sell,
    SellHalf,
    SellAll,
    Cancel,
}

enum OrderAction {
    Place(crate::orders::Plan),
    Cancel,
}

struct OrderEnv {
    symbol: String,
    connected: bool,
    paper: bool,
    bid: f64,
    ask: f64,
    last: f64,
    position: f64,
    avg: f64,
    /// Buying power still free (None: not received yet).
    room: Option<f64>,
}

/// "1,000", "$2.5k", "300" -> number of shares or dollars.
fn parse_amount(t: &str) -> Option<f64> {
    let t: String = t.trim().chars().filter(|c| !matches!(c, ',' | '$' | ' ')).collect();
    let (num, mult) = match t.strip_suffix(['k', 'K']) {
        Some(n) => (n.to_string(), 1000.0),
        None => (t, 1.0),
    };
    num.parse::<f64>().ok().map(|v| v * mult).filter(|v| v.is_finite() && *v > 0.0)
}

/// Order entry: size in shares or dollars, buy at the ask / sell at the bid (marketable limit),
/// sell half or all, cancel. Returns an action when an order should be sent.
fn order_entry(ui: &mut Ui, st: &mut OrderUi, cfg: &mut crate::orders::OrderCfg, env: &OrderEnv, save: &mut bool) -> Option<OrderAction> {
    use crate::orders::{plan, Amount, Side, SizeMode};
    if !st.inited {
        st.shares_txt = format!("{}", cfg.shares);
        st.dollars_txt = format!("{}", cfg.dollars);
        st.inited = true;
    }
    if st.pending.as_ref().is_some_and(|(s, _)| *s != env.symbol) {
        st.pending = None;
    }
    let live_ok = cfg.enabled && env.connected;
    let confirm = cfg.confirm || !env.paper;
    let w = ui.available_width();
    let mut action = None;
    ui.add_space(4.0);
    egui::Frame::new().fill(BG).stroke(Stroke::new(1.0, BORDER)).corner_radius(CornerRadius::same(9)).inner_margin(Margin::same(8)).show(ui, |ui| {
        ui.set_width(w - 18.0);
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
        // header: title, account kind, position
        ui.horizontal(|ui| {
            ui.set_min_height(20.0);
            ui.label(RichText::new("ORDER").size(ui_sz(11.0)).color(MUTED).strong());
            // Paper is the normal case and says nothing; a live account is flagged.
            if !env.paper {
                ui.label(RichText::new(" LIVE ").size(ui_sz(11.0)).color(RED).background_color(RED.gamma_multiply(0.22)).strong());
            }
        });
        // size: shares or dollars
        let mut typed = false;
        ui.horizontal(|ui| {
            ui.set_min_height(30.0); // the text box is the tallest item; keep the others centred on it
            for (m, label) in [(SizeMode::Shares, "Shares"), (SizeMode::Dollars, "$ amount")] {
                if ui.selectable_label(cfg.mode == m, RichText::new(label).size(ui_sz(13.0))).clicked() && cfg.mode != m {
                    cfg.mode = m;
                    *save = true;
                }
            }
            let (txt, presets): (&mut String, [&str; 4]) = match cfg.mode {
                SizeMode::Shares => (&mut st.shares_txt, ["100", "200", "500", "1000"]),
                SizeMode::Dollars => (&mut st.dollars_txt, ["500", "1000", "2500", "5000"]),
            };
            let r = ui.add(egui::TextEdit::singleline(txt).font(mono(17.0)).desired_width(96.0).horizontal_align(egui::Align::RIGHT));
            if r.changed() {
                typed = true;
            }
            for p in presets {
                if ui.small_button(RichText::new(p).font(mono(13.0))).clicked() {
                    *txt = p.to_string();
                    typed = true;
                }
            }
            if r.lost_focus() {
                typed = true;
            }
        });
        if typed {
            if let Some(v) = parse_amount(&st.shares_txt) {
                cfg.shares = v;
            }
            if let Some(v) = parse_amount(&st.dollars_txt) {
                cfg.dollars = v;
            }
        }
        let amount = match cfg.mode {
            SizeMode::Shares => parse_amount(&st.shares_txt).map(Amount::Shares),
            SizeMode::Dollars => parse_amount(&st.dollars_txt).map(Amount::Dollars),
        };
        let make = |side: Side, amount: Option<Amount>| -> Result<crate::orders::Plan, String> {
            let a = amount.ok_or_else(|| "Enter an amount".to_string())?;
            plan(side, a, env.bid, env.ask, env.last, env.position, env.room, cfg)
        };
        let buy = make(Side::Buy, amount);
        let sell = make(Side::Sell, amount);

        if let Some((_, p)) = st.pending.clone() {
            // confirmation bar
            let col = if p.side == Side::Buy { GREEN } else { RED };
            let buf = (p.limit - p.reference).abs();
            let how = if buf > 1e-9 { format!(" ({} {} {})", fmt_price(p.reference), if p.side == Side::Buy { "+" } else { "-" }, fmt_price(buf)) } else { String::new() };
            ui.label(RichText::new(format!("Send {} {} {} at {} limit{how}, about ${:.0}?", p.side.word(), p.qty, env.symbol, fmt_price(p.limit), p.notional())).font(mono(14.0)).color(col));
            ui.horizontal(|ui| {
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                if ui.add(egui::Button::new(RichText::new("Send  (Enter)").strong().color(BG)).fill(col).min_size(Vec2::new(150.0, 32.0))).clicked() || enter {
                    action = Some(OrderAction::Place(p.clone()));
                    st.pending = None;
                    st.msg.clear();
                }
                if ui.add(egui::Button::new("Cancel  (Esc)").min_size(Vec2::new(110.0, 32.0))).clicked() || esc {
                    st.pending = None;
                }
            });
        } else {
            let bw = ((ui.available_width() - 6.0) / 2.0).floor();
            ui.horizontal(|ui| {
                let label = |s: &str, p: &Result<crate::orders::Plan, String>| match p {
                    Ok(p) => format!("{s} {} @ {}", p.qty, fmt_price(p.reference)),
                    Err(_) => s.to_string(),
                };
                let b = ui.add_enabled(live_ok, egui::Button::new(RichText::new(label("BUY", &buy)).font(mono(17.0)).color(BG).strong()).fill(GREEN).min_size(Vec2::new(bw, 38.0)));
                if b.on_hover_text("Buy at the ask shown. The order is a limit at the ask plus the price buffer below. F1").clicked() {
                    st.request = Some(OrderReq::Buy);
                }
                let s = ui.add_enabled(live_ok, egui::Button::new(RichText::new(label("SELL", &sell)).font(mono(17.0)).color(BG).strong()).fill(RED).min_size(Vec2::new(bw, 38.0)));
                if s.on_hover_text("Sell at the bid shown. The order is a limit at the bid minus the price buffer below. F2").clicked() {
                    st.request = Some(OrderReq::Sell);
                }
            });
            ui.horizontal(|ui| {
                let bw = ((ui.available_width() - 12.0) / 3.0).floor();
                let has_pos = env.position >= 1.0;
                if ui.add_enabled(live_ok && has_pos, egui::Button::new(RichText::new("Sell half").size(ui_sz(13.0))).min_size(Vec2::new(bw, 26.0))).on_hover_text("Sell half of the position at the bid. F3").clicked() {
                    st.request = Some(OrderReq::SellHalf);
                }
                if ui.add_enabled(live_ok && has_pos, egui::Button::new(RichText::new("Sell all").size(ui_sz(13.0))).min_size(Vec2::new(bw, 26.0))).on_hover_text("Sell the whole position at the bid. F4").clicked() {
                    st.request = Some(OrderReq::SellAll);
                }
                if ui.add_enabled(live_ok, egui::Button::new(RichText::new("Cancel orders").size(ui_sz(13.0))).min_size(Vec2::new(bw, 26.0))).on_hover_text("Cancel this symbol's open orders. F5").clicked() {
                    st.request = Some(OrderReq::Cancel);
                }
            });
            ui.horizontal(|ui| {
                if ui.checkbox(&mut cfg.passive, "Passive").on_hover_text("Join the near side instead of crossing the spread: buy at the bid, sell at the ask.").changed() {
                    *save = true;
                }
                if ui.checkbox(&mut cfg.ioc, "IOC").on_hover_text("Immediate-or-cancel: whatever does not fill at once is cancelled.").changed() {
                    *save = true;
                }
                if ui.checkbox(&mut cfg.confirm, "Confirm").on_hover_text("Ask before sending (always on for a non-paper port).").changed() {
                    *save = true;
                }
                ui.label(RichText::new("buffer $").size(ui_sz(12.0)).color(MUTED));
                if ui.add(egui::DragValue::new(&mut cfg.offset).range(0.0..=1.0).speed(0.005).fixed_decimals(3)).on_hover_text("How far past the ask (buy) or bid (sell) the limit is set. Also in Settings.").changed() {
                    *save = true;
                }
            });
        }
        // what the next click would do, or why not
        let note = if !cfg.enabled {
            Some(("Order entry is off. Turn it on in Settings > Orders (use the paper account first).".to_string(), AMBER))
        } else if !env.connected {
            Some(("Connect to TWS to trade.".to_string(), MUTED))
        } else if !st.msg.is_empty() {
            Some((st.msg.clone(), AMBER))
        } else {
            match &buy {
                Ok(p) => Some((format!("Buy {} sh, limit {}, about ${:.0}", p.qty, fmt_price(p.limit), p.notional()), MUTED)),
                Err(e) => Some((e.clone(), MUTED)),
            }
        };
        if let Some((t, c)) = note {
            ui.add(egui::Label::new(RichText::new(t).size(ui_sz(11.5)).color(c)).wrap());
        }
        // button / hotkey requests
        if let Some(r) = st.request.take() {
            if live_ok && st.pending.is_none() {
                let res = match r {
                    OrderReq::Buy => Some(buy.clone()),
                    OrderReq::Sell => Some(sell.clone()),
                    OrderReq::SellHalf => Some(plan(Side::Sell, Amount::Fraction(0.5), env.bid, env.ask, env.last, env.position, env.room, cfg)),
                    OrderReq::SellAll => Some(plan(Side::Sell, Amount::Fraction(1.0), env.bid, env.ask, env.last, env.position, env.room, cfg)),
                    OrderReq::Cancel => {
                        action = Some(OrderAction::Cancel);
                        st.msg.clear();
                        None
                    }
                };
                match res {
                    Some(Ok(p)) => {
                        st.msg.clear();
                        if confirm {
                            st.pending = Some((env.symbol.clone(), p));
                        } else {
                            action = Some(OrderAction::Place(p));
                        }
                    }
                    Some(Err(e)) => st.msg = e,
                    None => {}
                }
            }
        }
    });
    action
}

struct DepthView {
    bids: Vec<Row>, // best first
    asks: Vec<Row>, // best first
    quote: Option<Quote>,
    imbalance: Option<f64>,
    deltas: [(&'static str, f64); 3],
    exchanges: Vec<String>,
    /// Exchanges shown from their own top-of-book quote only.
    top_only: Vec<String>,
    /// (long?, shares, avg price, pnl, pnl %). None = flat.
    position: Option<(bool, u32, f64, f64, f64)>,
}

fn demo_depth() -> DepthView {
    let rows = |v: &[(f64, u32, &str)]| v.iter().map(|(p, s, e)| Row { price: *p, size: *s as f64, exch: e.to_string() }).collect();
    DepthView {
        bids: rows(demo::BIDS),
        asks: rows(demo::ASKS),
        quote: Some(Quote { bid: 5.69, ask: 5.71, bid_size: 2200.0, ask_size: 645.0 }),
        imbalance: Some(0.31),
        deltas: [("10s", 850.0), ("1m", 4200.0), ("5m", -1300.0)],
        exchanges: vec![],
        top_only: vec![],
        position: Some((true, 400, 5.50, 80.0, 3.64)),
    }
}

/// Same price gets the same tint on a side. Keyed on the price rounded to 1e-6.
fn level_tints(rows: &[Row], offset: usize) -> Vec<Color32> {
    let mut order: Vec<i64> = vec![];
    rows.iter()
        .map(|r| {
            let k = (r.price * 1e6).round() as i64;
            if !order.contains(&k) {
                order.push(k);
            }
            LEVEL_TINTS[(order.iter().position(|x| *x == k).unwrap() + offset) % LEVEL_TINTS.len()]
        })
        .collect()
}

fn signed_k(v: f64) -> String {
    let sign = if v >= 0.0 { "+" } else { "-" };
    if v.abs() >= 1000.0 {
        format!("{sign}{:.1}K", v.abs() / 1000.0)
    } else {
        format!("{sign}{}", v.abs() as u64)
    }
}

fn depth(ui: &mut Ui, live: Option<&DepthView>, cols: &mut [f32; 3]) {
    let demo_view;
    let d = match live {
        Some(d) => d,
        None => {
            demo_view = demo_depth();
            &demo_view
        }
    };
    let is_demo = live.is_none();
    let w = ui.available_width();

    // Position banner (green when ahead, red when behind)
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 40.0), Sense::hover());
    let p = ui.painter_at(rect);
    match d.position {
        Some((long, qty, avg, pnl, pct)) => {
            let col = if pnl >= 0.0 { GREEN } else { RED };
            p.rect_filled(rect, CornerRadius::same(9), col.gamma_multiply(0.16));
            p.rect_stroke(rect, CornerRadius::same(9), Stroke::new(1.0, col), StrokeKind::Inside);
            let pill = Rect::from_min_size(Pos2::new(rect.min.x + 10.0, rect.center().y - 10.0), Vec2::new(54.0, 20.0));
            p.rect_filled(pill, CornerRadius::same(10), col);
            p.text(pill.center(), Align2::CENTER_CENTER, if long { "LONG" } else { "SHORT" }, FontId::proportional(ui_sz(11.0)), BG);
            p.text(Pos2::new(pill.max.x + 10.0, rect.center().y), Align2::LEFT_CENTER, format!("{qty} @ {}", fmt_price(avg)), mono(14.0), col);
            p.text(Pos2::new(rect.max.x - 70.0, rect.center().y), Align2::RIGHT_CENTER, format!("{}${:.2}", if pnl < 0.0 { "-" } else { "+" }, pnl.abs()), mono(18.0), col);
            p.text(Pos2::new(rect.max.x - 10.0, rect.center().y), Align2::RIGHT_CENTER, format!("{pct:+.2}%"), mono(13.0), col);
        }
        None => {
            p.rect_filled(rect, CornerRadius::same(9), BG);
            p.rect_stroke(rect, CornerRadius::same(9), Stroke::new(1.0, BORDER), StrokeKind::Inside);
            p.text(Pos2::new(rect.min.x + 12.0, rect.center().y), Align2::LEFT_CENTER, "No open position", FontId::proportional(ui_sz(13.0)), MUTED);
        }
    }
    ui.add_space(6.0);

    // Imbalance bar and delta chips
    ui.horizontal(|ui| {
        ui.set_min_height(24.0);
        ui.label(RichText::new("IMBAL").size(ui_sz(11.0)).color(MUTED).strong());
        let bar_w = (ui.available_width() - 90.0).max(40.0);
        let (r, _) = ui.allocate_exact_size(Vec2::new(bar_w, 14.0), Sense::hover());
        let pt = ui.painter_at(r.expand2(Vec2::new(0.0, 3.0)));
        pt.rect_filled(r, CornerRadius::same(7), Color32::from_rgb(0x1b, 0x23, 0x2d));
        let i = d.imbalance.unwrap_or(0.0);
        let col = if i >= 0.0 { GREEN } else { RED };
        let half = r.width() / 2.0 * ((i.abs() / 0.6).min(1.0) as f32);
        let fill = if i >= 0.0 {
            Rect::from_min_max(Pos2::new(r.center().x, r.min.y), Pos2::new(r.center().x + half, r.max.y))
        } else {
            Rect::from_min_max(Pos2::new(r.center().x - half, r.min.y), Pos2::new(r.center().x, r.max.y))
        };
        pt.rect_filled(fill, CornerRadius::same(7), col);
        pt.rect_filled(Rect::from_center_size(r.center(), Vec2::new(2.0, 20.0)), 0.0, MUTED);
        let txt = match d.imbalance {
            Some(i) => format!("{:+.0}%", i * 100.0),
            None => "-".into(),
        };
        ui.label(RichText::new(txt).font(mono(17.0)).color(col));
    });
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.set_min_height(18.0);
        ui.label(RichText::new("DELTA").size(ui_sz(11.0)).color(MUTED).strong());
        for (label, v) in d.deltas {
            ui.label(RichText::new(format!("Δ{label}")).size(ui_sz(11.0)).color(MUTED));
            ui.label(RichText::new(signed_k(v)).font(mono(12.0)).color(if v >= 0.0 { GREEN } else { RED }));
        }
    });
    ui.add_space(6.0);

    // Best bid x size | spread | best ask x size
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 30.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(8), BG);
    p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, BORDER), StrokeKind::Inside);
    if let Some(q) = d.quote {
        let spread = q.ask - q.bid;
        let mid = (q.ask + q.bid) / 2.0;
        let pct = if mid > 0.0 { spread / mid * 100.0 } else { 0.0 };
        p.text(Pos2::new(rect.min.x + 12.0, rect.center().y), Align2::LEFT_CENTER, format!("{} x {}", fmt_price(q.bid), fmt_size(q.bid_size)), mono(14.0), GREEN);
        p.text(rect.center(), Align2::CENTER_CENTER, format!("{} · {pct:.2}%", fmt_price(spread)), mono(12.0), MUTED);
        p.text(Pos2::new(rect.max.x - 12.0, rect.center().y), Align2::RIGHT_CENTER, format!("{} x {}", fmt_price(q.ask), fmt_size(q.ask_size)), mono(14.0), RED);
    } else {
        p.text(rect.center(), Align2::CENTER_CENTER, "waiting for quote", FontId::proportional(ui_sz(12.0)), MUTED);
    }
    ui.add_space(8.0);

    // Column headers + rows, two halves. The columns can be dragged at the header; the ask side mirrors the bid side.
    let gap = 10.0;
    let half = ((w - gap) / 2.0).floor();
    let x0 = ui.cursor().min.x;
    let y0 = ui.cursor().min.y;
    let bid_fr = *cols;
    let ask_fr = [cols[2], cols[1], cols[0]];
    for (side, titles, fr, left) in [(0usize, ["EXCH", "SIZE", "PRICE"], bid_fr, x0), (1usize, ["PRICE", "SIZE", "EXCH"], ask_fr, x0 + half + gap)] {
        let rect = Rect::from_min_size(Pos2::new(left, y0), Vec2::new(half, 16.0));
        let pt = ui.painter_at(rect);
        let f = FontId::proportional(ui_sz(11.0));
        pt.text(Pos2::new(rect.min.x + 8.0, rect.center().y), Align2::LEFT_CENTER, titles[0], f.clone(), MUTED);
        pt.text(Pos2::new(rect.min.x + (fr[0] + fr[1]) * half - 6.0, rect.center().y), Align2::RIGHT_CENTER, titles[1], f.clone(), MUTED);
        pt.text(Pos2::new(rect.max.x - 8.0, rect.center().y), Align2::RIGHT_CENTER, titles[2], f, MUTED);
        for j in 0..2 {
            let edge = rect.min.x + fr[..=j].iter().sum::<f32>() * half;
            let grab = Rect::from_center_size(Pos2::new(edge, rect.center().y), Vec2::new(10.0, 16.0));
            let r = ui.interact(grab, ui.id().with(("depthcol", side, j)), Sense::drag());
            if r.hovered() || r.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
                pt.line_segment([Pos2::new(edge, rect.min.y + 1.0), Pos2::new(edge, rect.max.y - 1.0)], Stroke::new(1.5, BLUE));
            }
            if r.dragged() {
                let dx = r.drag_delta().x / half;
                if side == 0 {
                    crate::layout::drag_divider(cols, j, dx, 0.12);
                } else {
                    crate::layout::drag_divider(cols, 1 - j, -dx, 0.12);
                }
            }
        }
    }
    ui.allocate_space(Vec2::new(w, 18.0));
    let (bid_fr, ask_fr) = (*cols, [cols[2], cols[1], cols[0]]);

    let (bt, at) = (level_tints(&d.bids, 0), level_tints(&d.asks, 3));
    // The order panel is pinned below, so what is left is ours: stretch the rows to fill it, and
    // scroll (never drop levels) when even the smallest rows do not fit.
    let foot_h = if is_demo || d.top_only.is_empty() { 20.0 } else { 36.0 };
    let avail = (ui.available_height() - foot_h).max(60.0);
    let n = d.bids.len().max(d.asks.len()).max(1);
    let row_h = (avail / n as f32 - 2.0).clamp(dh(20.0), dh(38.0));
    egui::ScrollArea::vertical().id_salt("depth_rows").max_height(avail).auto_shrink([false, true]).show(ui, |ui| {
        let top = ui.cursor().min;
        ui.allocate_exact_size(Vec2::new(w, n as f32 * (row_h + 2.0)), Sense::hover());
        let pt = ui.painter();
        for i in 0..n {
            let y = top.y + i as f32 * (row_h + 2.0);
            if let Some(r) = d.bids.get(i) {
                let rr = Rect::from_min_size(Pos2::new(top.x, y), Vec2::new(half, row_h));
                depth_row(pt, rr, r, bt[i], false, false, bid_fr);
            }
            if let Some(r) = d.asks.get(i) {
                let rr = Rect::from_min_size(Pos2::new(top.x + half + gap, y), Vec2::new(half, row_h));
                let flagged = is_demo && (r.price - 5.71).abs() < 1e-9 && r.exch == "IEX";
                depth_row(pt, rr, r, at[i], true, flagged, ask_fr);
            }
        }
    });
    if is_demo {
        ui.label(RichText::new("Possible hidden seller · IEX @ 5.71 · 6 refills, 1,280 sh executed (demo)").size(ui_sz(12.0)).color(AMBER));
    }
}

/// One row: bids are EXCH | SIZE | PRICE, asks are PRICE | SIZE | EXCH, numbers right-aligned.
fn depth_row(pt: &egui::Painter, rect: Rect, r: &Row, bg: Color32, ask: bool, flagged: bool, fr: [f32; 3]) {
    let synthetic = r.exch == crate::book::NBBO;
    let fill = if synthetic { bg.gamma_multiply(0.55) } else { bg };
    pt.rect_filled(rect, CornerRadius::same(4), fill);
    if flagged {
        pt.rect_stroke(rect, CornerRadius::same(4), Stroke::new(2.0, AMBER), StrokeKind::Inside);
    }
    if synthetic {
        pt.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, MUTED), StrokeKind::Inside);
    }
    let cy = rect.center().y;
    let f = mono(13.0);
    let price = fmt_price(r.price);
    let size = fmt_size(r.size);
    let exch = if r.exch.is_empty() { "-" } else { r.exch.as_str() };
    let (c0, c1, c2) = if ask { (price, size, exch.to_string()) } else { (exch.to_string(), size, price) };
    pt.text(Pos2::new(rect.min.x + 8.0, cy), Align2::LEFT_CENTER, c0, f.clone(), TEXT);
    pt.text(Pos2::new(rect.min.x + (fr[0] + fr[1]) * rect.width() - 6.0, cy), Align2::RIGHT_CENTER, c1, f.clone(), TEXT);
    pt.text(Pos2::new(rect.max.x - 8.0, cy), Align2::RIGHT_CENTER, c2, f, TEXT);
}

fn tape(ui: &mut Ui, live: Option<&[(f64, f64, TapeSide)]>, demo_tape: &[(f64, u32)], symbol: &str) {
    panel_header(ui, symbol, "T&S", if live.is_some() { "" } else { "demo" });
    let rows: Vec<(f64, f64, TapeSide)> = match live {
        Some(l) => l.to_vec(),
        None => demo_tape
            .iter()
            .map(|(p, s)| (*p, *s as f64, if *p >= 5.71 { TapeSide::Buy } else if *p <= 5.69 { TapeSide::Sell } else { TapeSide::Mid }))
            .collect(),
    };
    let (hr, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 16.0), Sense::hover());
    ui.painter().text(Pos2::new(hr.min.x + 4.0, hr.center().y), Align2::LEFT_CENTER, "PRICE", FontId::proportional(ui_sz(11.0)), MUTED);
    ui.painter().text(Pos2::new(hr.max.x - 4.0, hr.center().y), Align2::RIGHT_CENTER, "SIZE", FontId::proportional(ui_sz(11.0)), MUTED);
    // Every print is one row of the same size: a bar from the left edge, as long as the print is big
    // next to the biggest one on screen, green for a buy and red for a sell, with white text over it.
    let biggest = rows.iter().map(|r| r.1).fold(1.0_f64, f64::max);
    egui::ScrollArea::vertical().show(ui, |ui| {
        for (p, s, side) in rows {
            let col = match side {
                TapeSide::Buy => GREEN,
                TapeSide::Sell => RED,
                TapeSide::Mid => MUTED,
            };
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), dh(24.0)), Sense::hover());
            let pt = ui.painter_at(rect);
            let len = ((s / biggest) as f32 * rect.width()).clamp(2.0, rect.width());
            pt.rect_filled(Rect::from_min_size(rect.min + Vec2::new(0.0, 1.0), Vec2::new(len, rect.height() - 2.0)), CornerRadius::same(2), col.gamma_multiply(0.85));
            let f = mono(13.0);
            pt.text(Pos2::new(rect.min.x + 4.0, rect.center().y), Align2::LEFT_CENTER, fmt_price(p), f.clone(), Color32::WHITE);
            pt.text(Pos2::new(rect.max.x - 4.0, rect.center().y), Align2::RIGHT_CENTER, fmt_size(s), f, Color32::WHITE);
        }
    });
}

#[cfg(test)]
mod ledger_tests {
    use super::{exec_key, Account};

    #[test]
    fn order_figures_are_the_sum_of_tws_reports() {
        // The TWS example: a sell filled in two parts; TWS reports a realized P&L on each.
        let mut a = Account::default();
        a.on_fill(10, "0000e0d5.6761a3b2.01.01", 1.0, 1.0);
        a.on_commission("0000e0d5.6761a3b2.01.01", 3.21, None);
        a.on_fill(12, "0000e0d5.6761a3b3.01.01", 1.0, 1.0);
        a.on_fill(12, "0000e0d5.6761a3b4.01.01", 1.0, 1.0);
        a.on_commission("0000e0d5.6761a3b3.01.01", 3.94, Some(-26.81));
        a.on_commission("0000e0d5.6761a3b4.01.01", 1.12, Some(-2.72));
        assert!((a.order_pnl[&12] + 29.53).abs() < 1e-9);
        assert!((a.order_comm[&12] - 5.06).abs() < 1e-9);
        assert!(!a.order_pnl.contains_key(&10), "an opening execution has no realized P&L");
        assert!((a.commissions - 8.27).abs() < 1e-9);
    }

    #[test]
    fn average_price_is_exact_and_includes_commissions() {
        let mut a = Account::default();
        // 333 shares in two fills: 200 at 3.98 and 133 at 3.9815, commission 1.67 in all
        a.on_fill(7, "x.1.01.01", 200.0, 3.98);
        a.on_fill(7, "x.2.01.01", 133.0, 3.9815);
        a.on_commission("x.1.01.01", 1.0, None);
        a.on_commission("x.2.01.01", 0.67, None);
        let (sh, px) = a.order_fill(7).unwrap();
        assert!((sh - 333.0).abs() < 1e-9 && (px - 3.980_598).abs() < 1e-5);
        let buy = a.order_avg_net(7, false, 333.0, Some(3.98)).unwrap();
        assert!((buy - (3.980_598 + 1.67 / 333.0)).abs() < 1e-5 && format!("{buy:.3}") == "3.986");
        // a sell brings in less than its fills; with no executions of its own the order-status average is used
        let sell = a.order_avg_net(7, true, 333.0, None).unwrap();
        assert!(sell < 3.9806);
        assert_eq!(a.order_avg_net(99, false, 0.0, Some(3.0)), None);
        assert!((a.order_avg_net(99, false, 10.0, Some(3.0)).unwrap() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn report_before_fill_is_picked_up() {
        let mut a = Account::default();
        a.on_commission("s1", 5.02, Some(9.9));
        a.on_fill(2, "s1", 1.0, 1.0);
        assert!((a.order_pnl[&2] - 9.9).abs() < 1e-9);
        assert!((a.order_comm[&2] - 5.02).abs() < 1e-9);
    }

    #[test]
    fn a_corrected_execution_counts_once() {
        assert_eq!(exec_key("0000e0d5.6761a3b2.01.02"), "0000e0d5.6761a3b2.01");
        assert_eq!(exec_key("sim12"), "sim12");
        let mut a = Account::default();
        a.on_fill(1, "0000e0d5.6761a3b2.01.01", 1.0, 1.0);
        a.on_commission("0000e0d5.6761a3b2.01.01", 1.0, None);
        a.on_commission("0000e0d5.6761a3b2.01.02", 1.5, None); // the corrected report replaces the first
        a.on_fill(1, "0000e0d5.6761a3b2.01.02", 1.0, 1.0);
        assert!((a.commissions - 1.5).abs() < 1e-9);
        assert!((a.order_comm[&1] - 1.5).abs() < 1e-9);
    }
}

#[cfg(test)]
mod exit_tests {
    use super::*;
    use crate::broker::BracketLegs;

    fn row(id: i32, qty: f64, open: bool) -> OrderRow {
        OrderRow { id, time: 0, symbol: "ABCD".into(), side: String::new(), kind: String::new(), qty, limit: None, status: String::new(), filled: 0.0, avg: None, open, parent: 0 }
    }

    fn bracket() -> BracketLegs {
        BracketLegs { symbol: "ABCD".into(), side: Side::Buy, qty: 1000.0, entry: (1, 5.0), target: Some((2, 5.5)), stop: Some((3, 4.8)) }
    }

    #[test]
    fn exits_follow_the_filled_quantity() {
        let orders = vec![row(1, 1000.0, true), row(2, 1000.0, true), row(3, 1000.0, true)];
        let b = [bracket()];
        // a partial fill: both exits shrink to what filled
        assert_eq!(exits_to_resize(&b, &orders, 1, 300.0), vec![(2, 300.0), (3, 300.0)]);
        // the rest fills: they grow again
        let orders = vec![row(1, 1000.0, true), row(2, 300.0, true), row(3, 300.0, true)];
        assert_eq!(exits_to_resize(&b, &orders, 1, 1000.0), vec![(2, 1000.0), (3, 1000.0)]);
        // already right: nothing to send
        assert!(exits_to_resize(&b, &orders, 1, 300.0).is_empty());
        // a finished exit is left alone, and an order that is not an entry of a bracket has none
        let orders = vec![row(1, 1000.0, true), row(2, 300.0, false), row(3, 1000.0, true)];
        assert_eq!(exits_to_resize(&b, &orders, 1, 300.0), vec![(3, 300.0)]);
        assert!(exits_to_resize(&b, &orders, 9, 300.0).is_empty());
    }

    #[test]
    fn the_position_line_follows_the_position_not_the_first_bracket() {
        let b = [bracket()];
        let mut entry = row(1, 1000.0, false);
        entry.filled = 1000.0;
        let orders = vec![entry, row(2, 1000.0, true), row(3, 1000.0, true)];
        let is_pos = |l: &&crate::chart::LiveLine| l.filled && l.kind == crate::chart::LegKind::Entry;
        // the bracket bought 1000 at 5.00, 500 more were added with a plain order: 1500 at 5.2
        let lines = live_lines_for(&b, &orders, &[], "ABCD", Some((1500.0, 5.2)), 5.3);
        let pos: Vec<_> = lines.iter().filter(is_pos).collect();
        assert_eq!(pos.len(), 1);
        assert!((pos[0].qty - 1500.0).abs() < 1e-9 && (pos[0].price - 5.2).abs() < 1e-9);
        assert_eq!(lines.len(), 3); // position, target, stop
        // half of it sold
        let lines = live_lines_for(&b, &orders, &[], "ABCD", Some((750.0, 5.2)), 5.3);
        assert!((lines.iter().find(is_pos).unwrap().qty - 750.0).abs() < 1e-9);
        // an entry that is still working shows next to the position
        let orders = vec![row(1, 1000.0, true), row(2, 1000.0, true), row(3, 1000.0, true)];
        assert_eq!(live_lines_for(&b, &orders, &[], "ABCD", Some((200.0, 5.0)), 5.3).len(), 4);
    }
}
