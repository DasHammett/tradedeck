//! User-defined order hotkeys: a key combination that places a configured order.
//! Pure logic (no I/O) so the price rules can be tested.
//!
//! An order is described by its side, type, offset, where its price comes from (bid, ask or a
//! click on a chart) and, optionally, a take-profit and stop-loss in cents from a base price.

use crate::orders::{tick, EntryKind, Side};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[serde(rename = "LMT")]
    Limit,
    #[serde(rename = "STP")]
    Stop,
    #[serde(rename = "STP LMT")]
    StopLimit,
    #[serde(rename = "TRAIL")]
    Trail,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Limit, Kind::Stop, Kind::StopLimit, Kind::Trail];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Limit => "LMT",
            Kind::Stop => "STP",
            Kind::StopLimit => "STP LMT",
            Kind::Trail => "TRAIL",
        }
    }
}

/// What a hotkey does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Send the configured order.
    #[default]
    Order,
    /// Arm a bracket on the chart for this side: click a price, drag the lines, confirm.
    Draft,
    /// Cancel this symbol's working orders.
    Cancel,
}

impl Action {
    pub const ALL: [Action; 3] = [Action::Order, Action::Draft, Action::Cancel];

    pub fn label(self) -> &'static str {
        match self {
            Action::Order => "Send order",
            Action::Draft => "Chart bracket",
            Action::Cancel => "Cancel orders",
        }
    }
}

/// How many shares a keymap order is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeKind {
    /// Whatever the order panel is set to (shares or dollars).
    Panel,
    Shares,
    Dollars,
    /// A percentage of the open position (for exits).
    Percent,
    /// Dollars lost if the stop is hit (a chart bracket).
    Risk,
}

impl SizeKind {
    pub const ALL: [SizeKind; 4] = [SizeKind::Panel, SizeKind::Shares, SizeKind::Dollars, SizeKind::Percent];
    /// What a chart bracket can be sized by (the first is the risk set in Settings > Orders).
    pub const DRAFT: [SizeKind; 4] = [SizeKind::Panel, SizeKind::Risk, SizeKind::Shares, SizeKind::Dollars];

    pub fn label(self) -> &'static str {
        match self {
            SizeKind::Panel => "Order panel",
            SizeKind::Shares => "Shares",
            SizeKind::Dollars => "Dollars",
            SizeKind::Percent => "% of position",
            SizeKind::Risk => "Risk at the stop",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    Bid,
    Ask,
    /// The price clicked on a chart after pressing the hotkey.
    Chart,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Bid, Source::Ask, Source::Chart];

    pub fn label(self) -> &'static str {
        match self {
            Source::Bid => "Bid",
            Source::Ask => "Ask",
            Source::Chart => "Chart (click)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bracket {
    pub enabled: bool,
    /// The price the take-profit and stop-loss distances are measured from.
    pub base: Source,
    /// Cents from the base price in the winning direction (0 = no take-profit).
    pub take_profit: f64,
    /// Cents from the base price in the losing direction (0 = no stop-loss).
    pub stop_loss: f64,
}

impl Default for Bracket {
    fn default() -> Self {
        Self { enabled: false, base: Source::Ask, take_profit: 20.0, stop_loss: 10.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyMap {
    pub enabled: bool,
    pub name: String,
    pub action: Action,
    /// For example "Ctrl+Shift+B" or "F7". Empty until recorded.
    pub hotkey: String,
    pub side: Side,
    pub kind: Kind,
    /// Cents from the price: beyond it for a buy (above), the other way for a sell.
    /// For TRAIL this is the trailing amount.
    pub offset: f64,
    pub price: Source,
    pub size: SizeKind,
    /// Shares, dollars or percent, depending on `size`.
    pub size_value: f64,
    pub bracket: Bracket,
}

impl Default for KeyMap {
    fn default() -> Self {
        Self { enabled: true, name: "New order".into(), action: Action::Order, hotkey: String::new(), side: Side::Buy, kind: Kind::Limit, offset: 2.0, price: Source::Ask, size: SizeKind::Panel, size_value: 100.0, bracket: Bracket::default() }
    }
}

impl Serialize for Side {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(match self {
            Side::Buy => "Buy",
            Side::Sell => "Sell",
        })
    }
}

impl<'de> Deserialize<'de> for Side {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let t = String::deserialize(d)?;
        Ok(if t.eq_ignore_ascii_case("sell") { Side::Sell } else { Side::Buy })
    }
}

/// Keys the old painter charts still use for their drawing tools.
const RESERVED: [&str; 3] = ["Ctrl+H", "Ctrl+T", "Ctrl+Delete"];

/// The hotkeys that used to be built in, now ordinary (editable) keymaps. `buffer` is the price buffer
/// in dollars from Settings > Orders.
pub fn default_keymaps(buffer: f64) -> Vec<KeyMap> {
    let cents = (buffer * 100.0).round().max(0.0);
    let base = KeyMap { offset: cents, ..KeyMap::default() };
    let sell = |name: &str, key: &str, size: SizeKind, v: f64| KeyMap { name: name.into(), hotkey: key.into(), side: Side::Sell, price: Source::Bid, size, size_value: v, ..base.clone() };
    vec![
        KeyMap { name: "Buy".into(), hotkey: "F1".into(), ..base.clone() },
        sell("Sell", "F2", SizeKind::Panel, 100.0),
        sell("Sell half", "F3", SizeKind::Percent, 50.0),
        sell("Sell all", "F4", SizeKind::Percent, 100.0),
        KeyMap { name: "Cancel orders".into(), hotkey: "F5".into(), action: Action::Cancel, ..base.clone() },
        KeyMap { name: "Buy bracket on chart".into(), hotkey: "Ctrl+B".into(), action: Action::Draft, ..base.clone() },
        KeyMap { name: "Sell bracket on chart".into(), hotkey: "Ctrl+Shift+S".into(), action: Action::Draft, side: Side::Sell, price: Source::Bid, ..base },
    ]
}

impl KeyMap {
    /// The size a chart bracket from this hotkey gets (`Panel` means the risk set in Settings > Orders).
    pub fn draft_size(&self) -> crate::chart::DraftSize {
        use crate::chart::DraftSize;
        match self.size {
            SizeKind::Risk => DraftSize::Risk(self.size_value),
            SizeKind::Shares => DraftSize::Shares(self.size_value),
            SizeKind::Dollars => DraftSize::Dollars(self.size_value),
            SizeKind::Panel | SizeKind::Percent => DraftSize::Settings,
        }
    }
}

/// A key plus modifiers, written like "Ctrl+Shift+F7".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: eframe::egui::Key,
}

impl Hotkey {
    pub fn parse(text: &str) -> Option<Hotkey> {
        let mut h = Hotkey { ctrl: false, shift: false, alt: false, key: eframe::egui::Key::A };
        let parts: Vec<&str> = text.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
        let (last, mods) = parts.split_last()?;
        for m in mods {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" => h.ctrl = true,
                "shift" => h.shift = true,
                "alt" => h.alt = true,
                _ => return None,
            }
        }
        h.key = eframe::egui::Key::from_name(last)?;
        Some(h)
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s += "Ctrl+";
        }
        if self.alt {
            s += "Alt+";
        }
        if self.shift {
            s += "Shift+";
        }
        s + self.key.name()
    }

    /// Why this combination cannot be a hotkey, if it cannot. Plain letters, digits, `.` and `-`
    /// over a chart type a ticker, so a modifier (or a function key) is required.
    pub fn problem(&self) -> Option<String> {
        use eframe::egui::Key::*;
        let is_f = matches!(self.key, F1 | F2 | F3 | F4 | F5 | F6 | F7 | F8 | F9 | F10 | F11 | F12 | F13 | F14 | F15 | F16 | F17 | F18 | F19 | F20);
        if !(self.ctrl || self.alt || is_f) {
            return Some("needs Ctrl or Alt, or be a function key".into());
        }
        if matches!(self.key, Escape | Enter) {
            return Some("Esc and Enter are used for cancel and confirm".into());
        }
        let t = self.text();
        if RESERVED.contains(&t.as_str()) {
            return Some(format!("{t} is already used by the app"));
        }
        None
    }
}

/// Prices at the moment a hotkey is pressed.
#[derive(Clone, Copy, Debug)]
pub struct Quotes {
    pub bid: f64,
    pub ask: f64,
    pub chart: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub side: Side,
    pub kind: EntryKind,
    pub take_profit: Option<f64>,
    pub stop_loss: Option<f64>,
}

impl Resolved {
    pub fn describe(&self) -> String {
        let k = match self.kind {
            EntryKind::Limit(p) => format!("LMT {}", fmt(p)),
            EntryKind::Stop(p) => format!("STP {}", fmt(p)),
            EntryKind::StopLimit { trigger, limit } => format!("STP LMT {} / {}", fmt(trigger), fmt(limit)),
            EntryKind::Trail { amount, initial } => format!("TRAIL {} from {}", fmt(amount), fmt(initial)),
        };
        let mut s = k;
        if let Some(t) = self.take_profit {
            s += &format!(", target {}", fmt(t));
        }
        if let Some(l) = self.stop_loss {
            s += &format!(", stop {}", fmt(l));
        }
        s
    }
}

fn fmt(p: f64) -> String {
    if p < 1.0 { format!("{p:.4}") } else { format!("{p:.2}") }
}

fn round(p: f64) -> f64 {
    let t = tick(p);
    ((p / t).round() * t * 10_000.0).round() / 10_000.0
}

impl KeyMap {
    /// Does this hotkey need a click on a chart before the order can be built?
    pub fn needs_chart(&self) -> bool {
        self.price == Source::Chart || (self.bracket.enabled && self.bracket.base == Source::Chart)
    }

    /// Shares for this order at `price`. `panel` is the order panel's (dollars?, amount) and
    /// `held` the shares held (negative = short).
    pub fn quantity(&self, price: f64, panel: (bool, f64), held: f64) -> f64 {
        let v = self.size_value.max(0.0);
        let q = match self.size {
            SizeKind::Panel => if panel.0 { panel.1 / price } else { panel.1 },
            SizeKind::Shares => v,
            SizeKind::Dollars => v / price,
            SizeKind::Percent => if held >= 1.0 { (held * v / 100.0).max(1.0) } else { 0.0 },
            SizeKind::Risk => if panel.0 { panel.1 / price } else { panel.1 },
        };
        if q.is_finite() { q.floor() } else { 0.0 }
    }

    /// One-line summary for the settings screen.
    pub fn summary(&self) -> String {
        let dir = if self.side == Side::Buy { "+" } else { "-" };
        let size = match self.size {
            SizeKind::Panel => "order panel size".to_string(),
            SizeKind::Shares => format!("{} shares", self.size_value),
            SizeKind::Dollars => format!("${}", self.size_value),
            SizeKind::Percent => format!("{}% of the position", self.size_value),
            SizeKind::Risk => format!("${} risked at the stop", self.size_value),
        };
        let mut s = format!("{} {size}, {} at {} {dir} {}c", self.side.word(), self.kind.label(), self.price.label().to_lowercase(), self.offset);
        if self.kind == Kind::Trail {
            s = format!("{} TRAIL {}c from {}", self.side.word(), self.offset, self.price.label().to_lowercase());
        }
        if self.bracket.enabled {
            s += &format!(", take profit {}c, stop loss {}c from {}", self.bracket.take_profit, self.bracket.stop_loss, self.bracket.base.label().to_lowercase());
        }
        s
    }

    /// Turns the rule and the current prices into order prices. `stop_slack` is the dollar gap
    /// between a stop-limit's trigger and its limit.
    pub fn resolve(&self, q: &Quotes, stop_slack: f64) -> Result<Resolved, String> {
        let get = |s: Source| -> Result<f64, String> {
            let v = match s {
                Source::Bid => q.bid,
                Source::Ask => q.ask,
                Source::Chart => q.chart.ok_or_else(|| "Click a price on a chart".to_string())?,
            };
            if v > 0.0 && v.is_finite() { Ok(v) } else { Err(format!("No {} price yet", s.label().to_lowercase())) }
        };
        let dir = if self.side == Side::Buy { 1.0 } else { -1.0 };
        let off = self.offset.max(0.0) / 100.0;
        let base = get(self.price)?;
        let at = round(base + dir * off);
        if at <= 0.0 {
            return Err("The price would be zero or less".into());
        }
        let kind = match self.kind {
            Kind::Limit => EntryKind::Limit(at),
            Kind::Stop => EntryKind::Stop(at),
            Kind::StopLimit => EntryKind::StopLimit { trigger: at, limit: round((at + dir * stop_slack.max(0.0)).max(tick(at))) },
            Kind::Trail => {
                if off <= 0.0 {
                    return Err("A trailing stop needs an offset above 0".into());
                }
                EntryKind::Trail { amount: round(off), initial: at }
            }
        };
        let (mut tp, mut sl) = (None, None);
        if self.bracket.enabled {
            let b = get(self.bracket.base)?;
            if self.bracket.take_profit > 0.0 {
                tp = Some(round(b + dir * self.bracket.take_profit / 100.0));
            }
            if self.bracket.stop_loss > 0.0 {
                let v = round(b - dir * self.bracket.stop_loss / 100.0);
                if v <= 0.0 {
                    return Err("The stop loss would be at zero or below".into());
                }
                sl = Some(v);
            }
        }
        Ok(Resolved { side: self.side, kind, take_profit: tp, stop_loss: sl })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q() -> Quotes {
        Quotes { bid: 5.70, ask: 5.72, chart: Some(5.60) }
    }

    fn km() -> KeyMap {
        KeyMap { hotkey: "F7".into(), ..KeyMap::default() }
    }

    #[test]
    fn a_buy_limit_goes_above_the_ask_and_a_sell_below_the_bid() {
        let r = km().resolve(&q(), 0.05).unwrap();
        assert_eq!(r.kind, EntryKind::Limit(5.74));
        let sell = KeyMap { side: Side::Sell, price: Source::Bid, ..km() };
        assert_eq!(sell.resolve(&q(), 0.05).unwrap().kind, EntryKind::Limit(5.68));
    }

    #[test]
    fn stop_types_use_the_same_offset_direction() {
        let stp = KeyMap { kind: Kind::Stop, ..km() };
        assert_eq!(stp.resolve(&q(), 0.05).unwrap().kind, EntryKind::Stop(5.74));
        let sl = KeyMap { kind: Kind::StopLimit, ..km() };
        assert_eq!(sl.resolve(&q(), 0.05).unwrap().kind, EntryKind::StopLimit { trigger: 5.74, limit: 5.79 });
        let tr = KeyMap { kind: Kind::Trail, side: Side::Sell, price: Source::Bid, offset: 10.0, ..km() };
        assert_eq!(tr.resolve(&q(), 0.05).unwrap().kind, EntryKind::Trail { amount: 0.10, initial: 5.60 });
        let bad = KeyMap { kind: Kind::Trail, offset: 0.0, ..km() };
        assert!(bad.resolve(&q(), 0.05).is_err());
    }

    #[test]
    fn the_bracket_is_measured_from_its_own_base_in_cents() {
        let b = KeyMap { bracket: Bracket { enabled: true, base: Source::Ask, take_profit: 20.0, stop_loss: 10.0 }, ..km() };
        let r = b.resolve(&q(), 0.05).unwrap();
        assert_eq!((r.take_profit, r.stop_loss), (Some(5.92), Some(5.62)));
        let s = KeyMap { side: Side::Sell, price: Source::Bid, bracket: Bracket { enabled: true, base: Source::Bid, take_profit: 20.0, stop_loss: 10.0 }, ..km() };
        let r = s.resolve(&q(), 0.05).unwrap();
        assert_eq!((r.take_profit, r.stop_loss), (Some(5.50), Some(5.80)));
    }

    #[test]
    fn a_zero_distance_leaves_that_leg_out() {
        let b = KeyMap { bracket: Bracket { enabled: true, base: Source::Ask, take_profit: 0.0, stop_loss: 10.0 }, ..km() };
        let r = b.resolve(&q(), 0.05).unwrap();
        assert_eq!((r.take_profit, r.stop_loss), (None, Some(5.62)));
    }

    #[test]
    fn size_comes_from_the_panel_a_fixed_amount_or_the_position() {
        let k = km();
        assert_eq!(k.quantity(5.0, (false, 250.0), 0.0), 250.0);
        assert_eq!(k.quantity(5.0, (true, 1000.0), 0.0), 200.0);
        let sh = KeyMap { size: SizeKind::Shares, size_value: 75.0, ..km() };
        assert_eq!(sh.quantity(5.0, (false, 1.0), 0.0), 75.0);
        let d = KeyMap { size: SizeKind::Dollars, size_value: 500.0, ..km() };
        assert_eq!(d.quantity(3.0, (false, 1.0), 0.0), 166.0);
        let pc = KeyMap { size: SizeKind::Percent, size_value: 50.0, ..km() };
        assert_eq!(pc.quantity(5.0, (false, 1.0), 301.0), 150.0);
        assert_eq!(pc.quantity(5.0, (false, 1.0), 0.0), 0.0);
    }

    #[test]
    fn chart_prices_need_a_click() {
        let c = KeyMap { price: Source::Chart, ..km() };
        assert!(c.needs_chart());
        assert!(c.resolve(&Quotes { chart: None, ..q() }, 0.05).is_err());
        assert_eq!(c.resolve(&q(), 0.05).unwrap().kind, EntryKind::Limit(5.62));
        let b = KeyMap { bracket: Bracket { enabled: true, base: Source::Chart, ..Bracket::default() }, ..km() };
        assert!(b.needs_chart());
        assert!(!km().needs_chart());
    }

    #[test]
    fn hotkeys_round_trip_and_reject_plain_letters() {
        let h = Hotkey::parse("Ctrl+Shift+F7").unwrap();
        assert_eq!(h.text(), "Ctrl+Shift+F7");
        assert!(h.problem().is_none());
        assert!(Hotkey::parse("B").unwrap().problem().is_some());
        assert!(Hotkey::parse("F2").unwrap().problem().is_none());
        assert!(Hotkey::parse("Ctrl+B").unwrap().problem().is_none());
        assert!(Hotkey::parse("Ctrl+H").unwrap().problem().is_some());
        assert!(Hotkey::parse("F8").unwrap().problem().is_none());
        assert!(Hotkey::parse("Ctrl+Nonsense").is_none());
    }

    #[test]
    fn the_default_keymaps_are_valid_unique_and_reproduce_the_old_keys() {
        let d = default_keymaps(0.02);
        let mut seen = Vec::new();
        for k in &d {
            let h = Hotkey::parse(&k.hotkey).unwrap();
            assert!(h.problem().is_none(), "{}", k.name);
            assert!(!seen.contains(&h.text()));
            seen.push(h.text());
        }
        assert_eq!(d[0].resolve(&q(), 0.05).unwrap().kind, EntryKind::Limit(5.74)); // F1: ask + 2c
        assert_eq!(d[1].resolve(&q(), 0.05).unwrap().kind, EntryKind::Limit(5.68)); // F2: bid - 2c
        assert_eq!(d[2].quantity(5.0, (false, 100.0), 301.0), 150.0);
        assert_eq!(d[3].quantity(5.0, (false, 100.0), 301.0), 301.0);
        assert_eq!(d[4].action, Action::Cancel);
        assert_eq!((d[5].action, d[5].side), (Action::Draft, Side::Buy));
        assert_eq!((d[6].action, d[6].side), (Action::Draft, Side::Sell));
    }

    #[test]
    fn keymaps_saved_before_the_action_field_still_load_as_orders() {
        let k: KeyMap = serde_json::from_str(r#"{"name":"x","hotkey":"F7"}"#).unwrap();
        assert_eq!(k.action, Action::Order);
    }
}
