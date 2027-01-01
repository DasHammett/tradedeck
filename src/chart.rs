//! Candlestick charts: drawing, mouse pan and zoom, crosshair, and simple annotations
//! (horizontal levels and trend lines, stored in price and time so they follow every timeframe).

use crate::market::Tf;
use crate::model::Candle;
use crate::orders::{tick, Side};
use crate::theme::*;
use crate::timefmt::*;
use eframe::egui;
use egui::{Align2, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Annot {
    HLine { price: f64 },
    Trend { t1: f64, p1: f64, t2: f64, p2: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tool {
    #[default]
    None,
    HLine,
    Trend,
}

/// First point of a trend line that is waiting for its second click.
#[derive(Clone, Copy, Debug)]
pub struct Pending {
    pub slot: usize,
    pub t: f64,
    pub price: f64,
}

/// Which part of the history a chart shows. `visible == 0` means "the default for this timeframe".
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChartView {
    pub visible: f32,
    /// How many bars the newest bar is scrolled left of the right edge (0 = latest bar at the edge).
    pub offset: f32,
    /// Manual price range (low, high) set by dragging the price axis. None = autoscale.
    pub manual: Option<(f64, f64)>,
}

/// How many shares a bracket on the chart is for.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum DraftSize {
    /// The risk set in Settings > Orders, over the stop distance.
    #[default]
    Settings,
    /// This many dollars lost if the stop is hit.
    Risk(f64),
    Shares(f64),
    /// This many dollars at the entry price.
    Dollars(f64),
}

/// A bracket being laid out on a chart: entry, stop and target lines the user can drag.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub symbol: String,
    pub slot: usize,
    pub side: Side,
    pub entry: f64,
    pub stop: f64,
    pub tp: f64,
    pub size: DraftSize,
}

/// Chart-trading state: armed (waiting for a click on a price) or a draft on one chart.
#[derive(Default)]
pub struct TradeUi {
    pub armed: Option<Side>,
    /// A hotkey order is waiting for a click on a chart price (the text says which order).
    pub key_wait: Option<String>,
    pub draft: Option<Draft>,
    /// A click while Sell was armed: sell the position with a plain limit order at this price (no bracket).
    pub sell_at: Option<f64>,
    /// The size the next bracket gets: set by a hotkey that has its own, back to the Settings risk when the Buy
    /// button of a chart arms it.
    pub draft_size: DraftSize,
}

/// What the chart needs to size and allow a bracket.
pub struct TradeEnv {
    pub risk: f64,
    pub max_shares: f64,
    pub max_dollars: f64,
    /// Buying power still free (TWS's, less the buys already working); a hard cap. None: not received yet.
    pub room: Option<f64>,
    /// None when the bracket can be sent, else the reason it cannot.
    pub blocked: Option<String>,
}

/// Shares for a bracket: the risk budget over the stop distance, within the size limits.
/// Returns (shares, limited by a size cap).
pub fn bracket_qty(d: &Draft, env: &TradeEnv) -> (f64, bool) {
    let dist = (d.entry - d.stop).abs().max(tick(d.entry));
    let raw = match d.size {
        DraftSize::Settings => env.risk / dist,
        DraftSize::Risk(r) => r / dist,
        DraftSize::Shares(n) => n,
        DraftSize::Dollars(x) => x / d.entry.max(1e-6),
    }
    .floor()
    .max(1.0);
    let mut cap = env.max_shares.min((env.max_dollars / d.entry.max(1e-6)).floor());
    if let Some(room) = env.room {
        cap = cap.min((room / d.entry.max(1e-6)).floor());
    }
    // Less than one share fits: one share is shown, and the check at the send refuses it.
    let cap = cap.max(1.0);
    (raw.min(cap), raw > cap)
}

/// Which order of a bracket a line stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegKind {
    Entry,
    Target,
    Stop,
}

/// A line for an order that was sent: the entry while it works (then the fill), the target and the stop.
#[derive(Clone, Debug)]
pub struct LiveLine {
    pub id: i32,
    pub kind: LegKind,
    pub price: f64,
    /// The entry price of the bracket, for the dollars in the label.
    pub entry: f64,
    pub qty: f64,
    /// The bracket's side (the entry's).
    pub side: Side,
    /// The entry already filled: its line is the position, and cannot be moved.
    pub filled: bool,
    /// Average cost of the position in this symbol (0 when there is none), the last price, and +1 for a
    /// long position (-1 short): what the unrealized and projected P&L in the label are measured from.
    pub avg: f64,
    pub last: f64,
    pub dir: f64,
    /// A planned order that has not been sent to TWS: drawn dimmed and dotted, labelled PLAN.
    pub staged: bool,
}

pub struct ChartCtl<'a> {
    pub live: &'a [LiveLine],
    pub trade: &'a mut TradeUi,
    pub env: &'a TradeEnv,
    pub views: &'a mut [ChartView; 4],
    pub annots: &'a mut Vec<Annot>,
    pub tool: &'a mut Tool,
    pub pending: &'a mut Option<Pending>,
}

#[derive(Default)]
pub struct ChartOut {
    pub picked: Option<Tf>,
    pub hovered: bool,
    pub annots_changed: bool,
    /// The Confirm button of a draft was pressed: the bracket and its share count.
    pub confirm: Option<(Draft, f64)>,
    /// The price clicked on this chart while a hotkey order was waiting for one.
    pub price_click: Option<f64>,
    /// A line of a sent order was dropped on a new price: the order id and the price.
    pub modify: Option<(i32, f64)>,
}

const ANNOT_COLOR: Color32 = AMBER;
const BADGE_FILL: Color32 = Color32::from_rgb(0xf5, 0xb3, 0x24);
const BADGE_TEXT: Color32 = Color32::from_rgb(0x15, 0x19, 0x20);
/// Vertical nudge (fraction of font size) that puts capitals in the middle of the box.
const BADGE_DY: f32 = 0.03; // what is left after the font-level shift (theme::MONO_DY)

/// The ticker in a rounded, tinted box so it is obvious which symbol a panel shows.
pub fn ticker_badge(ui: &mut Ui, sym: &str, size: f32) {
    let galley = ui.painter().layout_no_wrap(sym.to_string(), mono(size), BADGE_TEXT);
    let pad = Vec2::new(9.0, 3.0);
    let (rect, _) = ui.allocate_exact_size(galley.size() + pad * 2.0, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), BADGE_FILL);
    // Centre the capital letters (not the full line box) between top and bottom.
    let pos = Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0 + size * BADGE_DY);
    p.galley(pos, galley.clone(), BADGE_TEXT);
    // faux bold
    p.galley(pos + Vec2::new(0.7, 0.0), galley, BADGE_TEXT);
}

/// Panel header used by depth and T&S: ticker badge, title and a note.
pub fn panel_header(ui: &mut Ui, sym: &str, text: &str, note: &str) {
    ui.horizontal(|ui| {
        ticker_badge(ui, sym, 15.0);
        ui.add_space(2.0);
        ui.label(RichText::new(text).strong().size(ui_sz(15.0)));
        ui.label(RichText::new(note).size(ui_sz(12.0)).color(MUTED));
    });
}

/// Axis labels: (x, text, is a day boundary). Intraday labels are Eastern wall-clock times.
fn time_labels(candles: &[Candle], tf: Tf, x_of: impl Fn(usize) -> f32) -> Vec<(f32, String, bool)> {
    let mut out: Vec<(f32, String, bool)> = vec![];
    let n = candles.len();
    if n < 2 {
        return out;
    }
    let px = x_of(1) - x_of(0);
    let min_gap = 64.0;
    if tf == Tf::D1 {
        let k = (min_gap / px).ceil().max(1.0) as usize;
        for i in (0..n).rev().step_by(k) {
            out.push((x_of(i), utc_date(candles[i].t), false));
        }
        return out;
    }
    let steps = [30u64, 60, 120, 300, 600, 900, 1800, 3600, 7200, 14_400, 28_800];
    let step = steps.iter().copied().find(|s| *s as f32 / tf.secs() as f32 * px >= min_gap).unwrap_or(28_800);
    let mut last_x = f32::MIN;
    for i in 1..n {
        let (t, prev) = (candles[i].t, candles[i - 1].t);
        let x = x_of(i);
        let new_day = et_day(t) != et_day(prev);
        let crossed = et_wall(t).div_euclid(step as i64) != et_wall(prev).div_euclid(step as i64);
        if (new_day || crossed) && x - last_x >= min_gap * 0.85 {
            out.push((x, if new_day { et_date(t) } else { et_hm(t) }, new_day));
            last_x = x;
        }
    }
    out
}

/// Fractional bar index of a time (bars sit at integer indexes). Beyond the last bar it extrapolates.
pub fn idx_of_time(candles: &[Candle], tf: Tf, t: f64) -> f32 {
    let n = candles.len();
    if n == 0 {
        return 0.0;
    }
    let secs = tf.secs() as f64;
    let i = candles.partition_point(|c| c.t as f64 <= t);
    if i == 0 {
        return (-((candles[0].t as f64 - t) / secs)) as f32;
    }
    let i = i - 1;
    if i + 1 >= n {
        return (i as f64 + (t - candles[i].t as f64) / secs) as f32;
    }
    let span = (candles[i + 1].t - candles[i].t) as f64;
    (i as f64 + ((t - candles[i].t as f64) / span.max(1.0)).clamp(0.0, 1.0)) as f32
}

/// Inverse of `idx_of_time`.
pub fn time_of_idx(candles: &[Candle], tf: Tf, idx: f32) -> f64 {
    let n = candles.len();
    if n == 0 {
        return 0.0;
    }
    let secs = tf.secs() as f64;
    if idx <= 0.0 {
        return candles[0].t as f64 + idx as f64 * secs;
    }
    let i = idx.floor() as usize;
    if i + 1 >= n {
        return candles[n - 1].t as f64 + (idx as f64 - (n - 1) as f64) * secs;
    }
    candles[i].t as f64 + (idx as f64 - i as f64) * (candles[i + 1].t - candles[i].t) as f64
}

fn dist_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    if len2 < 1e-6 {
        return (p - a).length();
    }
    let t = (((p - a).x * ab.x + (p - a).y * ab.y) / len2).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}

pub fn chart_card(ui: &mut Ui, slot: usize, tf: Tf, symbol: &str, candles: &[Candle], note: &str, typing: &str, ctl: &mut ChartCtl) -> ChartOut {
    let mut out = ChartOut { picked: None, hovered: false, annots_changed: false, confirm: None, price_click: None, modify: None };

    // ---- header: ticker, timeframe, state, annotation tools
    ui.horizontal(|ui| {
        ticker_badge(ui, symbol, 16.0);
        ui.add_space(4.0);
        ui.scope(|ui| {
            ui.spacing_mut().button_padding = Vec2::new(10.0, 3.0);
            let v = ui.visuals_mut();
            for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
                w.weak_bg_fill = BLUE.gamma_multiply(0.14);
                w.bg_fill = BLUE.gamma_multiply(0.14);
                w.bg_stroke = Stroke::new(1.2, BLUE);
                w.fg_stroke = Stroke::new(1.0, BLUE);
                w.corner_radius = CornerRadius::same(8);
            }
            ui.menu_button(RichText::new(tf.label()).strong().size(ui_sz(16.0)).color(BLUE), |ui| {
                for t in Tf::ALL {
                    if ui.selectable_label(t == tf, RichText::new(t.label()).size(ui_sz(14.0))).clicked() {
                        out.picked = Some(t);
                        ui.close();
                    }
                }
            });
        });
        if !note.is_empty() {
            ui.label(RichText::new(note).size(ui_sz(12.0)).color(MUTED));
        }
        if let Some(name) = &ctl.trade.key_wait {
            ui.label(RichText::new(format!("Click a price for \"{name}\" (Esc cancels)")).size(ui_sz(12.0)).color(AMBER));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(RichText::new("Clear").size(ui_sz(12.0))).on_hover_text("Remove all lines on this symbol (Ctrl+Delete). Right-click a single line to remove just that one.").clicked() && !ctl.annots.is_empty() {
                ctl.annots.clear();
                out.annots_changed = true;
            }
            for (side, label, col) in [(Side::Sell, "Sell", RED), (Side::Buy, "Buy", GREEN)] {
                let on = ctl.trade.armed == Some(side);
                let b = egui::Button::new(RichText::new(label).size(ui_sz(12.0)).color(if on { BG } else { col })).fill(if on { col } else { col.gamma_multiply(0.12) }).stroke(Stroke::new(1.0, col));
                if ui.add(b).on_hover_text(format!("Lay out a {} bracket: click a price on any chart, drag the lines, then press Confirm. (Ctrl+{})", label.to_lowercase(), if side == Side::Buy { "B" } else { "Shift+S" })).clicked() {
                    ctl.trade.armed = if on { None } else { Some(side) };
                    ctl.trade.draft_size = DraftSize::Settings;
                    ctl.trade.draft = None;
                    *ctl.tool = Tool::None;
                }
            }
            for (tool, label, tip) in [(Tool::Trend, "Trend", "Trend line: click two points (Ctrl+T)"), (Tool::HLine, "Level", "Horizontal level: click a price (Ctrl+H)")] {
                let on = *ctl.tool == tool;
                if ui.selectable_label(on, RichText::new(label).size(ui_sz(12.0))).on_hover_text(tip).clicked() {
                    *ctl.tool = if on { Tool::None } else { tool };
                    *ctl.pending = None;
                }
            }
        });
    });

    // ---- body
    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    out.hovered = resp.hovered() || ui.rect_contains_pointer(rect);
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(6), BG);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, BORDER), StrokeKind::Inside);
    let n = candles.len();
    if n == 0 {
        p.text(rect.center(), Align2::CENTER_CENTER, "no data yet", mono(13.0), MUTED);
        typing_overlay(&p, rect, typing, out.hovered);
        return out;
    }
    let axis_w = 56.0;
    let plot = Rect::from_min_max(rect.min, Pos2::new(rect.max.x - axis_w, rect.max.y - 18.0));
    let pc = p.with_clip_rect(plot);
    let axis_rect = Rect::from_min_max(Pos2::new(plot.max.x, rect.min.y), Pos2::new(rect.max.x, plot.max.y));
    let axis = ui.interact(axis_rect, ui.id().with(("axis", slot)), Sense::click_and_drag());
    if axis.hovered() || axis.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }

    // ---- pan and zoom
    let view = &mut ctl.views[slot];
    let max_vis = (n as f32).max(8.0);
    let mut vis = if view.visible <= 0.0 { tf.visible() as f32 } else { view.visible }.clamp(8.0, max_vis);
    let pointer = resp.hover_pos().or_else(|| ui.input(|i| i.pointer.hover_pos()));
    let in_plot = out.hovered && pointer.is_some_and(|q| plot.contains(q));
    if resp.dragged() {
        view.offset += resp.drag_delta().x / (plot.width() / vis);
    }
    if in_plot {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            if let Some(q) = pointer {
                let f = ((q.x - plot.min.x) / plot.width()).clamp(0.0, 1.0);
                let first = n as f32 - view.offset - vis;
                let anchor = first + f * vis;
                let new_vis = (vis * (1.0 - scroll * 0.0015).clamp(0.6, 1.6)).clamp(8.0, max_vis);
                view.offset = n as f32 - (anchor - f * new_vis + new_vis);
                vis = new_vis;
            }
        }
    }
    if resp.double_clicked() {
        *view = ChartView::default();
        vis = tf.visible() as f32;
        vis = vis.clamp(8.0, max_vis);
    }
    view.offset = view.offset.clamp(-vis * 0.5, (n as f32 - 4.0).max(0.0));
    view.visible = vis;
    let offset = view.offset;
    let step = plot.width() / vis;
    let first_f = n as f32 - offset - vis;
    let x_of_f = |i: f32| plot.min.x + (i - first_f + 0.5) * step;
    let i_start = (first_f.floor().max(0.0) as usize).min(n - 1);
    let i_end = ((first_f + vis).ceil().max(1.0) as usize).min(n).max(i_start + 1);
    let shown = &candles[i_start..i_end];

    // ---- scales from what is on screen
    let vmax = shown.iter().map(|c| c.v).fold(0.0_f64, f64::max).max(1e-9);
    let price_h = plot.height() * 0.82;
    let lo = shown.iter().map(|c| c.l).fold(f64::MAX, f64::min);
    let hi = shown.iter().map(|c| c.h).fold(f64::MIN, f64::max);
    let (mut lo, mut hi) = (lo, hi);
    if let Some(d) = ctl.trade.draft.as_ref().filter(|d| d.slot == slot && d.symbol == symbol) {
        for v in [d.entry, d.stop, d.tp] {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    let pad = ((hi - lo) * 0.08).max(hi.abs() * 0.0005).max(0.005);
    let (mut pl, mut ph) = (lo - pad, hi + pad);
    {
        // Price axis: drag to stretch / squeeze the price range (turns autoscale off), double-click to go back to auto.
        let v = &mut ctl.views[slot];
        if axis.double_clicked() {
            v.manual = None;
        }
        if axis.drag_started() && v.manual.is_none() {
            v.manual = Some((pl, ph));
        }
        if let Some((ml, mh)) = &mut v.manual {
            if axis.dragged() {
                let c = (*ml + *mh) / 2.0;
                let half = ((*mh - *ml) / 2.0 * (-(axis.drag_delta().y as f64) * 0.006).exp()).max(1e-4);
                *ml = c - half;
                *mh = c + half;
            }
            if resp.dragged() {
                let sh = resp.drag_delta().y as f64 / price_h as f64 * (*mh - *ml);
                *ml += sh;
                *mh += sh;
            }
            pl = *ml;
            ph = *mh;
        }
    }
    let y = |price: f64| plot.min.y + (1.0 - ((price - pl) / (ph - pl)) as f32) * price_h;
    let price_at = |yy: f32| pl + (1.0 - ((yy - plot.min.y) / price_h) as f64) * (ph - pl);

    for k in 1..=4 {
        let price = ph - (ph - pl) * k as f64 / 5.0;
        let yy = plot.min.y + price_h * k as f32 / 5.0;
        p.line_segment([Pos2::new(plot.min.x, yy), Pos2::new(plot.max.x, yy)], Stroke::new(1.0, GRID));
        p.text(Pos2::new(rect.max.x - 4.0, yy), Align2::RIGHT_CENTER, fmt_price(price), mono(13.0), MUTED);
    }
    for (x, text, day) in time_labels(shown, tf, |i| x_of_f((i_start + i) as f32)) {
        if x < plot.min.x + 18.0 || x > plot.max.x - 18.0 {
            continue;
        }
        p.line_segment([Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)], Stroke::new(1.0, if day { BORDER } else { GRID }));
        p.text(Pos2::new(x, plot.max.y + 9.0), Align2::CENTER_CENTER, text, mono(11.0), if day { TEXT } else { MUTED });
    }

    if ctl.views[slot].manual.is_some() {
        let chip = Rect::from_center_size(Pos2::new(rect.max.x - 28.0, plot.max.y + 9.0), Vec2::new(40.0, 14.0));
        let r = ui.interact(chip, ui.id().with(("auto", slot)), Sense::click());
        p.rect_filled(chip, CornerRadius::same(3), if r.hovered() { BLUE.gamma_multiply(0.35) } else { BLUE.gamma_multiply(0.18) });
        p.text(chip.center(), Align2::CENTER_CENTER, "auto", mono(10.0), BLUE);
        if r.clicked() {
            ctl.views[slot].manual = None;
        }
        r.on_hover_text("Price scale is manual. Click (or double-click the axis) for autoscale.");
    }

    // ---- candles and volume
    for (k, c) in shown.iter().enumerate() {
        let x = x_of_f((i_start + k) as f32);
        let col = if c.c >= c.o { GREEN } else { RED };
        pc.line_segment([Pos2::new(x, y(c.h)), Pos2::new(x, y(c.l))], Stroke::new(1.0, col));
        let (a, b) = (y(c.o.max(c.c)), y(c.o.min(c.c)).max(y(c.o.max(c.c)) + 1.0));
        let hw = (step * 0.3).max(0.5);
        pc.rect_filled(Rect::from_min_max(Pos2::new(x - hw, a), Pos2::new(x + hw, b)), 0.0, col);
        let vh = (c.v / vmax) as f32 * plot.height() * 0.14;
        pc.rect_filled(Rect::from_min_max(Pos2::new(x - hw, plot.max.y - vh), Pos2::new(x + hw, plot.max.y)), 0.0, col.gamma_multiply(0.3));
    }
    let last = &candles[n - 1];
    if i_end == n {
        let yy = y(last.c).clamp(plot.min.y + 8.0, plot.min.y + price_h);
        let col = if last.c >= last.o { GREEN } else { RED };
        pc.line_segment([Pos2::new(plot.min.x, yy), Pos2::new(plot.max.x, yy)], Stroke::new(1.0, col.gamma_multiply(0.45)));
        let tag = Rect::from_center_size(Pos2::new(rect.max.x - 28.0, yy), Vec2::new(52.0, 18.0));
        p.rect_filled(tag, CornerRadius::same(3), col);
        p.text(tag.center(), Align2::CENTER_CENTER, fmt_price(last.c), mono(13.0), BG);
    }

    // ---- annotations
    let to_pos = |t: f64, price: f64| Pos2::new(x_of_f(idx_of_time(candles, tf, t)), y(price));
    let stroke = Stroke::new(1.5, ANNOT_COLOR);
    for a in ctl.annots.iter() {
        match *a {
            Annot::HLine { price } => {
                let yy = y(price);
                pc.line_segment([Pos2::new(plot.min.x, yy), Pos2::new(plot.max.x, yy)], stroke);
                if yy > plot.min.y + 6.0 && yy < plot.max.y - 6.0 {
                    let tag = Rect::from_center_size(Pos2::new(rect.max.x - 28.0, yy), Vec2::new(52.0, 18.0));
                    p.rect_filled(tag, CornerRadius::same(3), ANNOT_COLOR);
                    p.text(tag.center(), Align2::CENTER_CENTER, fmt_price(price), mono(13.0), BG);
                }
            }
            Annot::Trend { t1, p1, t2, p2 } => {
                let (a, b) = (to_pos(t1, p1), to_pos(t2, p2));
                pc.line_segment([a, b], stroke);
                pc.circle_filled(a, 3.5, ANNOT_COLOR);
                pc.circle_filled(b, 3.5, ANNOT_COLOR);
            }
        }
    }
    if let (Some(pd), Some(q)) = (*ctl.pending, pointer) {
        if pd.slot == slot && plot.contains(q) {
            pc.line_segment([to_pos(pd.t, pd.price), q], Stroke::new(1.5, ANNOT_COLOR.gamma_multiply(0.6)));
            pc.circle_filled(to_pos(pd.t, pd.price), 3.5, ANNOT_COLOR);
        }
    }

    // ---- crosshair
    if in_plot {
        if let Some(q) = pointer {
            let cross = Stroke::new(1.0, MUTED.gamma_multiply(0.55));
            pc.line_segment([Pos2::new(plot.min.x, q.y), Pos2::new(plot.max.x, q.y)], cross);
            pc.line_segment([Pos2::new(q.x, plot.min.y), Pos2::new(q.x, plot.max.y)], cross);
            let tag = Rect::from_center_size(Pos2::new(rect.max.x - 28.0, q.y), Vec2::new(52.0, 18.0));
            p.rect_filled(tag, CornerRadius::same(3), BLUE);
            p.text(tag.center(), Align2::CENTER_CENTER, fmt_price(price_at(q.y)), mono(13.0), BG);
            let idx = first_f + (q.x - plot.min.x) / step - 0.5;
            let t = time_of_idx(candles, tf, idx);
            let label = if tf == Tf::D1 { utc_date(t.max(0.0) as u64) } else { format!("{} {}", et_date(t.max(0.0) as u64), et_hm(t.max(0.0) as u64)) };
            let w = label.len() as f32 * 7.4 + 12.0;
            let tag = Rect::from_center_size(Pos2::new(q.x.clamp(plot.min.x + w / 2.0, plot.max.x - w / 2.0), plot.max.y + 9.0), Vec2::new(w, 17.0));
            p.rect_filled(tag, CornerRadius::same(3), BLUE);
            p.text(tag.center(), Align2::CENTER_CENTER, label, mono(11.0), BG);
            ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Crosshair });
        }
    }

    // ---- chart trading: a click while armed lays out the bracket; the lines are then draggable
    if let Some(d) = &ctl.trade.draft {
        if d.symbol != symbol {
            ctl.trade.draft = None;
        }
    }
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) && (ctl.trade.armed.is_some() || ctl.trade.draft.is_some() || ctl.trade.key_wait.is_some()) {
        ctl.trade.key_wait = None;
        ctl.trade.armed = None;
        ctl.trade.draft = None;
    }
    if let Some(side) = ctl.trade.armed {
        if resp.clicked() {
            if let Some(q) = resp.interact_pointer_pos().filter(|q| plot.contains(*q)) {
                let tk = tick(candles[n - 1].c);
                let r2 = |v: f64| (v / tk).round() * tk;
                let entry = r2(price_at(q.y));
                if side == Side::Sell {
                    ctl.trade.sell_at = Some(entry);
                } else {
                    let dist = r2(((ph - pl) * 0.1).max(tk * 5.0));
                    ctl.trade.draft = Some(Draft { symbol: symbol.to_string(), slot, side, entry, stop: r2(entry - dist), tp: r2(entry + 2.0 * dist), size: ctl.trade.draft_size });
                }
                ctl.trade.armed = None;
            }
        }
    }
    if ctl.trade.key_wait.is_some() {
        if resp.clicked() {
            if let Some(q) = resp.interact_pointer_pos().filter(|q| plot.contains(*q)) {
                out.price_click = Some(price_at(q.y));
            }
        }
        if in_plot {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
    }
    if ctl.trade.armed.is_some() && in_plot {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if ctl.trade.draft.as_ref().is_some_and(|d| d.slot == slot) {
        draw_draft(ui, &p, &pc, plot, rect.max.x - 28.0, ctl.trade, ctl.env, slot, &y, &price_at, &mut out);
    }
    if !ctl.live.is_empty() {
        draw_live(ui, &p, &pc, plot, rect.max.x - 28.0, ctl.live, slot, &y, &price_at, &mut out);
    }

    // ---- clicking: place annotations / delete the nearest one
    if resp.clicked() && *ctl.tool != Tool::None && ctl.trade.armed.is_none() && ctl.trade.key_wait.is_none() {
        if let Some(q) = resp.interact_pointer_pos().filter(|q| plot.contains(*q)) {
            let price = price_at(q.y);
            let t = time_of_idx(candles, tf, first_f + (q.x - plot.min.x) / step - 0.5);
            match *ctl.tool {
                Tool::HLine => {
                    ctl.annots.push(Annot::HLine { price });
                    *ctl.tool = Tool::None;
                    out.annots_changed = true;
                }
                Tool::Trend => match ctl.pending.take() {
                    Some(pd) if pd.slot == slot => {
                        ctl.annots.push(Annot::Trend { t1: pd.t, p1: pd.price, t2: t, p2: price });
                        *ctl.tool = Tool::None;
                        out.annots_changed = true;
                    }
                    _ => *ctl.pending = Some(Pending { slot, t, price }),
                },
                Tool::None => {}
            }
        }
    }
    if resp.secondary_clicked() {
        if let Some(q) = resp.interact_pointer_pos().filter(|q| plot.contains(*q)) {
            let best = ctl
                .annots
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let d = match *a {
                        Annot::HLine { price } => (y(price) - q.y).abs(),
                        Annot::Trend { t1, p1, t2, p2 } => dist_to_segment(q, to_pos(t1, p1), to_pos(t2, p2)),
                    };
                    (i, d)
                })
                .filter(|(_, d)| *d <= 8.0)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((i, _)) = best {
                ctl.annots.remove(i);
                out.annots_changed = true;
            }
        }
    }

    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, BORDER), StrokeKind::Inside);
    typing_overlay(&p, rect, typing, out.hovered);
    out
}

const STOP_COL: Color32 = Color32::from_rgb(0xf0, 0x88, 0x3e);
const TARGET_COL: Color32 = Color32::from_rgb(0x7e, 0xe2, 0xb0);

fn money_text(v: f64) -> String {
    format!("{}${:.2}", if v < 0.0 { "-" } else { "+" }, v.abs())
}

/// The three bracket lines with their labels, the entry box with Confirm, and the dragging.
#[allow(clippy::too_many_arguments)]
pub fn draw_draft(ui: &mut Ui, p: &egui::Painter, pc: &egui::Painter, plot: Rect, tag_x: f32, trade: &mut TradeUi, env: &TradeEnv, slot: usize, y: &dyn Fn(f64) -> f32, price_at: &dyn Fn(f32) -> f64, out: &mut ChartOut) {
    let Some(mut d) = trade.draft.clone() else { return };
    let long = d.side == Side::Buy;
    let tk = tick(d.entry);
    let r2 = |v: f64| ((v / tk).round() * tk).max(tk);
    let dir = if long { 1.0 } else { -1.0 };
    let alone = ui.input(|i| i.modifiers.shift);

    // Drag handling first, so the lines drawn below already show the new prices.
    let ids = [("entry", 0), ("stop", 1), ("tp", 2)];
    for (name, k) in ids {
        let price = [d.entry, d.stop, d.tp][k];
        let yy = y(price);
        if yy < plot.min.y - 4.0 || yy > plot.max.y + 4.0 {
            continue;
        }
        let hit = Rect::from_min_max(Pos2::new(plot.min.x, yy - 5.0), Pos2::new(plot.max.x, yy + 5.0));
        let r = ui.interact(hit, ui.id().with(("bracket", slot, name)), Sense::drag());
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        if r.dragged() {
            if let Some(q) = r.interact_pointer_pos() {
                let v = r2(price_at(q.y.clamp(plot.min.y, plot.max.y)));
                match name {
                    "entry" => {
                        let (so, to) = (d.stop - d.entry, d.tp - d.entry);
                        if alone {
                            // Entry alone: it may only move between the stop and the target.
                            let (a, b) = if long { (d.stop + tk, d.tp - tk) } else { (d.tp + tk, d.stop - tk) };
                            d.entry = v.clamp(a, b.max(a));
                        } else {
                            let e = v.max(tk - so.min(to).min(0.0));
                            d.entry = e;
                            d.stop = r2(e + so);
                            d.tp = r2(e + to);
                        }
                    }
                    "stop" => d.stop = if long { v.min(d.entry - tk) } else { v.max(d.entry + tk) },
                    _ => d.tp = if long { v.max(d.entry + tk) } else { v.min(d.entry - tk) },
                }
            }
        }
    }

    let (qty, capped) = bracket_qty(&d, env);
    let risk = (d.entry - d.stop).abs();
    let rr = (d.tp - d.entry).abs() / risk.max(tk);
    let side_word = if long { "BUY" } else { "SELL" };

    let line = |price: f64, col: Color32, label: String| {
        let yy = y(price);
        if yy < plot.min.y - 1.0 || yy > plot.max.y + 1.0 {
            return;
        }
        // dashed line
        let mut x = plot.min.x;
        while x < plot.max.x {
            pc.line_segment([Pos2::new(x, yy), Pos2::new((x + 6.0).min(plot.max.x), yy)], Stroke::new(1.3, col));
            x += 10.0;
        }
        let tag = Rect::from_center_size(Pos2::new(tag_x, yy), Vec2::new(52.0, 18.0));
        p.rect_filled(tag, CornerRadius::same(3), col);
        p.text(tag.center(), Align2::CENTER_CENTER, fmt_price(price), mono(13.0), BG);
        if !label.is_empty() {
            let galley = pc.layout_no_wrap(label, mono(12.0), col);
            // Labels sit at the left (past the entry box), so the newest bars on the right stay visible.
            let box_r = Rect::from_min_size(Pos2::new(plot.min.x + 6.0 + 188.0 + 8.0, yy - galley.size().y / 2.0 - 3.0), galley.size() + Vec2::new(12.0, 6.0));
            pc.rect_filled(box_r, CornerRadius::same(4), CARD);
            pc.rect_stroke(box_r, CornerRadius::same(4), Stroke::new(1.0, col), StrokeKind::Inside);
            pc.galley(box_r.min + Vec2::new(6.0, 3.0), galley, col);
        }
    };
    line(d.stop, STOP_COL, format!("STOP {} · {}", fmt_price(d.stop), money_text((d.stop - d.entry) * qty * dir)));
    line(d.tp, TARGET_COL, format!("TARGET {} · {} · {rr:.1}R", fmt_price(d.tp), money_text((d.tp - d.entry) * qty * dir)));
    line(d.entry, BLUE, String::new());

    // Entry box on the left: what will be sent, the risk, and the buttons.
    let ye = y(d.entry);
    let box_size = Vec2::new(188.0, 70.0);
    let top = (ye - box_size.y / 2.0).clamp(plot.min.y + 2.0, (plot.max.y - box_size.y - 2.0).max(plot.min.y + 2.0));
    let b = Rect::from_min_size(Pos2::new(plot.min.x + 6.0, top), box_size);
    p.rect_filled(b, CornerRadius::same(5), CARD);
    p.rect_stroke(b, CornerRadius::same(5), Stroke::new(1.0, BLUE), StrokeKind::Inside);
    p.text(b.min + Vec2::new(8.0, 10.0), Align2::LEFT_CENTER, format!("{side_word} {qty} @ {}", fmt_price(d.entry)), mono(13.0), BLUE);
    let sub = if capped { format!("risk ${:.0} · {rr:.1}R · size capped (limits or buying power)", qty * risk) } else { format!("risk ${:.0} · {rr:.1}R", qty * risk) };
    p.text(b.min + Vec2::new(8.0, 26.0), Align2::LEFT_CENTER, sub, mono(11.0), if capped { AMBER } else { MUTED });
    let col = if long { GREEN } else { RED };
    let ok_r = Rect::from_min_size(b.min + Vec2::new(8.0, 40.0), Vec2::new(128.0, 24.0));
    let x_r = Rect::from_min_size(b.min + Vec2::new(142.0, 40.0), Vec2::new(38.0, 24.0));
    // Whatever the limits leave, one share must still fit in the free buying power.
    let over = env.room.is_none_or(|r| qty * d.entry > r + 0.005);
    let enabled = env.blocked.is_none() && !over;
    let ok = ui.interact(ok_r, ui.id().with(("bracket-ok", slot)), if enabled { Sense::click() } else { Sense::hover() });
    p.rect_filled(ok_r, CornerRadius::same(5), col.gamma_multiply(if !enabled { 0.08 } else if ok.hovered() { 0.45 } else { 0.22 }));
    p.rect_stroke(ok_r, CornerRadius::same(5), Stroke::new(1.0, col.gamma_multiply(if enabled { 1.0 } else { 0.4 })), StrokeKind::Inside);
    p.text(ok_r.center(), Align2::CENTER_CENTER, format!("Confirm {}", side_word.to_lowercase()), mono(12.0), col.gamma_multiply(if enabled { 1.0 } else { 0.4 }));
    let ok = match (&env.blocked, env.room) {
        (Some(why), _) => ok.on_hover_text(why.clone()),
        (None, None) => ok.on_hover_text("Buying power not received from TWS yet"),
        (None, Some(r)) if over => ok.on_hover_text(format!("Not enough buying power: ${r:.0} free, this needs ${:.0}", qty * d.entry)),
        _ => ok.on_hover_text("Send the entry with its stop and target attached"),
    };
    let xr = ui.interact(x_r, ui.id().with(("bracket-x", slot)), Sense::click());
    p.rect_filled(x_r, CornerRadius::same(5), if xr.hovered() { BORDER } else { BG });
    p.rect_stroke(x_r, CornerRadius::same(5), Stroke::new(1.0, BORDER), StrokeKind::Inside);
    p.text(x_r.center(), Align2::CENTER_CENTER, "x", mono(12.0), MUTED);
    if xr.on_hover_text("Discard (Esc)").clicked() {
        trade.draft = None;
        return;
    }
    if ok.clicked() && enabled {
        out.confirm = Some((d.clone(), qty));
        trade.draft = None;
        return;
    }
    trade.draft = Some(d);
}

/// The lines of orders already sent. They stay while the orders work; dragging one and letting go asks for
/// the order to be moved (`out.modify`).
pub fn draw_live(ui: &mut Ui, p: &egui::Painter, pc: &egui::Painter, plot: Rect, tag_x: f32, lines: &[LiveLine], slot: usize, y: &dyn Fn(f64) -> f32, price_at: &dyn Fn(f32) -> f64, out: &mut ChartOut) {
    for l in lines {
        let drag_id = ui.id().with(("live", slot, l.id));
        let moved: Option<f64> = ui.data(|d| d.get_temp(drag_id));
        let price = moved.unwrap_or(l.price);
        let yy = y(price);
        let movable = !(l.kind == LegKind::Entry && l.filled);
        if yy < plot.min.y - 4.0 || yy > plot.max.y + 4.0 {
            continue;
        }
        let long = l.side == Side::Buy;
        let sell_entry = l.kind == LegKind::Entry && !l.filled && !long;
        // A working sell is a take-profit (green) above the position's average cost and a stop (orange) below it.
        let below_cost = sell_entry && l.avg > 0.0 && price < l.avg - 1e-9;
        let col = match l.kind {
            LegKind::Entry if sell_entry => if below_cost { STOP_COL } else { TARGET_COL },
            LegKind::Entry => BLUE,
            LegKind::Target => TARGET_COL,
            LegKind::Stop => STOP_COL,
        };
        // A planned order keeps its colour but dimmed, with dotted lines and a dashed box.
        let col = if l.staged { col.gamma_multiply(0.55) } else { col };
        if movable {
            let hit = Rect::from_min_max(Pos2::new(plot.min.x, yy - 5.0), Pos2::new(plot.max.x, yy + 5.0));
            let r = ui.interact(hit, drag_id.with("hit"), Sense::drag());
            if r.hovered() || r.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if r.dragged() {
                if let Some(q) = r.interact_pointer_pos() {
                    let tk = tick(price.max(0.01));
                    let v = ((price_at(q.y.clamp(plot.min.y, plot.max.y)) / tk).round() * tk).max(tk);
                    ui.data_mut(|d| d.insert_temp(drag_id, v));
                }
            }
            if r.drag_stopped() {
                if let Some(v) = moved {
                    if (v - l.price).abs() > 1e-9 {
                        out.modify = Some((l.id, v));
                    }
                }
                ui.data_mut(|d| d.remove_temp::<f64>(drag_id));
            }
        }
        let yy = y(price);
        let name = match (l.kind, l.staged) {
            (LegKind::Entry, _) if l.filled => "POSITION",
            (LegKind::Entry, false) => if long { "BUY" } else { "SELL" },
            (LegKind::Entry, true) => if long { "PLAN BUY" } else { "PLAN SELL" },
            (LegKind::Target, false) => "TARGET",
            (LegKind::Target, true) => "PLAN TARGET",
            (LegKind::Stop, false) => "STOP",
            (LegKind::Stop, true) => "PLAN STOP",
        };
        // What the position is worth now and what this order would make if it filled, against the average cost.
        let (avg, dir) = if l.avg > 0.0 { (l.avg, l.dir) } else { (l.entry, if long { 1.0 } else { -1.0 }) };
        let pnl_col = |v: f64| if v > 0.005 { GREEN } else if v < -0.005 { RED } else { TEXT };
        // One line: "Type: size@price (projected) - unrealized".
        let mut rows: Vec<(String, Color32)> = vec![(format!("{name}: "), col), (format!("{} @ {}", fmt_size(l.qty), fmt_price(price)), TEXT)];
        let has_position = l.avg > 0.0 || l.filled;
        let unreal = (l.last - avg) * l.qty * dir;
        let proj = (price - avg) * l.qty * dir;
        match l.kind {
            // The position is only its size; the price and P&L are on the other lines and in the header.
            LegKind::Entry if l.filled => {
                rows.truncate(1);
                rows.push((fmt_size(l.qty), TEXT));
            }
            LegKind::Entry if sell_entry => {
                rows.push((format!(" ({})", money_text(proj)), pnl_col(proj)));
                if has_position && l.last > 0.0 {
                    rows.push((" / ".into(), MUTED));
                    rows.push((money_text(unreal), pnl_col(unreal)));
                }
            }
            LegKind::Entry => {}
            _ => {
                rows.push((format!(" ({})", money_text(proj)), pnl_col(proj)));
                if has_position && l.last > 0.0 {
                    rows.push((" / ".into(), MUTED));
                    rows.push((money_text(unreal), pnl_col(unreal)));
                }
            }
        }
        let (dash, step) = if l.staged { (2.0, 7.0) } else { (6.0, 10.0) };
        let mut x = plot.min.x;
        while x < plot.max.x {
            pc.line_segment([Pos2::new(x, yy), Pos2::new((x + dash).min(plot.max.x), yy)], Stroke::new(1.3, col));
            x += step;
        }
        let tag = Rect::from_center_size(Pos2::new(tag_x, yy), Vec2::new(52.0, 18.0));
        p.rect_filled(tag, CornerRadius::same(3), col);
        p.text(tag.center(), Align2::CENTER_CENTER, fmt_price(price), mono(13.0), BG);
        let galleys: Vec<_> = rows.into_iter().map(|(t, c)| (pc.layout_no_wrap(t, mono(12.0), c), c)).collect();
        let w: f32 = galleys.iter().map(|g| g.0.size().x).sum();
        let h = galleys.iter().map(|g| g.0.size().y).fold(0.0, f32::max);
        let size = Vec2::new(w, h) + Vec2::new(12.0, 4.0);
        // Targets and take-profit sells put their box above the line, stops and sells under cost below it.
        let top = match l.kind {
            LegKind::Target => yy - size.y - 2.0,
            LegKind::Stop => yy + 2.0,
            LegKind::Entry if sell_entry => if below_cost { yy + 2.0 } else { yy - size.y - 2.0 },
            LegKind::Entry => yy - size.y / 2.0,
        };
        let top = top.clamp(plot.min.y + 2.0, (plot.max.y - size.y - 2.0).max(plot.min.y + 2.0));
        let box_r = Rect::from_min_size(Pos2::new(plot.min.x + 8.0, top), size);
        pc.rect_filled(box_r, CornerRadius::same(4), CARD);
        if l.staged {
            let (a, b) = (box_r.min, box_r.max);
            pc.extend(egui::Shape::dashed_line(&[a, Pos2::new(b.x, a.y), b, Pos2::new(a.x, b.y), a], Stroke::new(1.0, col), 4.0, 3.0));
        } else {
            pc.rect_stroke(box_r, CornerRadius::same(4), Stroke::new(1.0, col), StrokeKind::Inside);
        }
        let mut tx = box_r.min.x + 6.0;
        for (g, c) in galleys {
            let gw = g.size().x;
            pc.galley(Pos2::new(tx, box_r.min.y + 2.0), g, c);
            tx += gw;
        }
    }
}

pub fn typing_overlay(p: &egui::Painter, rect: Rect, typing: &str, hovered: bool) {
    if !hovered || typing.is_empty() {
        return;
    }
    let box_ = Rect::from_min_size(rect.min + Vec2::new(12.0, 12.0), Vec2::new(170.0, 58.0));
    p.rect_filled(box_, CornerRadius::same(6), CARD);
    p.rect_stroke(box_, CornerRadius::same(6), Stroke::new(1.5, BLUE), StrokeKind::Inside);
    p.text(box_.min + Vec2::new(10.0, 6.0), Align2::LEFT_TOP, format!("{typing}_"), mono(24.0), TEXT);
    p.text(box_.min + Vec2::new(10.0, 40.0), Align2::LEFT_TOP, "Enter loads, Esc cancels", mono(11.0), MUTED);
}

#[allow(dead_code)]
fn _margin() -> Margin {
    Margin::same(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bars() -> Vec<Candle> {
        (0..10).map(|i| Candle { t: 1000 + i * 60, o: 1.0, h: 1.0, l: 1.0, c: 1.0, v: 1.0 }).collect()
    }

    #[test]
    fn time_and_index_round_trip() {
        let c = bars();
        for t in [1000.0, 1030.0, 1540.0, 1600.0, 900.0] {
            let i = idx_of_time(&c, Tf::M1, t);
            assert!((time_of_idx(&c, Tf::M1, i) - t).abs() < 1e-3, "t={t}");
        }
        assert!((idx_of_time(&c, Tf::M1, 1030.0) - 0.5).abs() < 1e-6);
        assert!((idx_of_time(&c, Tf::M1, 1600.0) - 10.0).abs() < 1e-6); // one bar after the last
    }

    #[test]
    fn segment_distance() {
        let (a, b) = (Pos2::new(0.0, 0.0), Pos2::new(10.0, 0.0));
        assert!((dist_to_segment(Pos2::new(5.0, 3.0), a, b) - 3.0).abs() < 1e-6);
        assert!((dist_to_segment(Pos2::new(13.0, 4.0), a, b) - 5.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod bracket_tests {
    use super::*;

    fn draft(entry: f64, stop: f64) -> Draft {
        Draft { symbol: "ABCD".into(), slot: 0, side: Side::Buy, entry, stop, tp: entry + 2.0 * (entry - stop), size: DraftSize::Settings }
    }

    #[test]
    fn shares_come_from_the_risk_budget_and_stop_distance() {
        let env = TradeEnv { risk: 50.0, max_shares: 5000.0, max_dollars: 100_000.0, room: Some(1e9), blocked: None };
        assert_eq!(bracket_qty(&draft(5.56, 5.46), &env), (500.0, false));
    }

    #[test]
    fn size_limits_cap_the_shares() {
        let env = TradeEnv { risk: 50.0, max_shares: 5000.0, max_dollars: 10_000.0, room: Some(1e9), blocked: None };
        // $50 / $0.01 = 5000 shares, but 5000 x 5.56 is over $10,000
        let (q, capped) = bracket_qty(&draft(5.56, 5.55), &env);
        assert_eq!(q, 1798.0);
        assert!(capped);
    }

    #[test]
    fn a_hotkey_can_size_by_its_own_risk_shares_or_dollars() {
        let env = TradeEnv { risk: 50.0, max_shares: 5000.0, max_dollars: 100_000.0, room: Some(1e9), blocked: None };
        let with = |size| Draft { size, ..draft(5.56, 5.46) };
        assert_eq!(bracket_qty(&with(DraftSize::Settings), &env).0, 500.0);
        assert_eq!(bracket_qty(&with(DraftSize::Risk(100.0)), &env).0, 1000.0);
        assert_eq!(bracket_qty(&with(DraftSize::Shares(300.0)), &env).0, 300.0);
        assert_eq!(bracket_qty(&with(DraftSize::Dollars(1000.0)), &env).0, 179.0);
        // the size limits still apply
        assert_eq!(bracket_qty(&with(DraftSize::Shares(9000.0)), &env), (5000.0, true));
    }

    #[test]
    fn buying_power_caps_the_bracket_shares() {
        // $50 over a one cent stop at $1.00 is 5000 shares, but only $1,500 is free
        let env = TradeEnv { risk: 50.0, max_shares: 50_000.0, max_dollars: 1e9, room: Some(1500.0), blocked: None };
        let (q, capped) = bracket_qty(&draft(1.0, 0.99), &env);
        assert_eq!((q, capped), (1500.0, true));
    }
}
