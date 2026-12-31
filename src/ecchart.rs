//! Experiment: the 1-minute chart drawn by the egui-charts crate, fed from the same candles, with the
//! crate's top toolbar, left drawing toolbar, right-click menus and settings dialogs.
//!
//! The chart is built once and its data replaced when the symbol or timeframe changes, so studies and
//! chart settings survive. Drawings are saved per symbol as JSON and swapped when the symbol changes.

use std::path::PathBuf;

use chrono::DateTime;
use eframe::egui;
use egui_charts::config::NavigationButtons;
use egui_charts::model::{Bar, BarData, ChartType, Timeframe};
use egui_charts::studies::Indicator;
use egui_charts::theme::Theme;
use egui_charts::ui::app_state::ChartAppState;
use egui_charts::ui::context_menu::{ChartContextAction, ChartMenus, ContextMenuAction, HostMenuEntry};
use egui_charts::widget::RightClickTarget;
use egui_charts::ui::dialogs::drawing_properties::{DrawingId, DrawingPropertiesDialog};
use egui_charts::ui::dialogs::indicator_dialog::IndicatorSettingsDialog;
use egui_charts::ui::dialogs::{
    DataTableAction, DataTableDialog, DrawingContextMenuAction, SeriesContextMenuAction, StudyContextMenuAction,
};
use egui_charts::ui::drawing_toolbar::{DrawingToolbar, DrawingToolbarAction};
use egui_charts::ui::top_toolbar::{
    IndicatorDialog, IndicatorDialogAction, SettingsAction, SettingsDialog, ToolbarEntry, TopToolbar, TopToolbarAction,
};
use egui_charts::ui::Control;
use egui_charts::widget::settings::ChartSettingsState;
use egui_charts::widget::{Chart, SeriesId};

use crate::chart::{draw_draft, draw_live, ChartOut, Draft, LiveLine, TradeEnv, TradeUi};
use crate::market::Tf;
use crate::orders::{tick, Side};
use crate::model::Candle;

/// Width of the drawing toolbar. The library draws it in its own width, so the two must match or the
/// toolbar overlaps the chart.
const LIB_TOOLS_W: f32 = 52.0;
const TOOLS_SCALE: f32 = 0.7;
const TOOLS_W: f32 = LIB_TOOLS_W * TOOLS_SCALE + 4.0;

pub struct EcChart {
    /// The chart has keyboard focus (after a click): hotkeys and ticker typing must still work then.
    pub focused: bool,
    /// The studies as last written to disk.
    saved_studies: String,
    chart: Chart,
    /// Symbol and timeframe the chart currently shows.
    symbol: String,
    tf: Option<Tf>,
    first_t: u64,
    last_t: u64,
    /// (time, volume) of the bars last given to the chart, to see when a history reaches back into them.
    seen: Vec<(u64, u64)>,
    /// Start time of the first demo candle, for candles that carry an index instead of a time.
    demo_base: u64,
    top: TopToolbar,
    draw: DrawingToolbar,
    menus: ChartMenus,
    indicators: IndicatorDialog,
    study_settings: IndicatorSettingsDialog,
    settings: SettingsDialog,
    drawing_props: DrawingPropertiesDialog,
    data_table: DataTableDialog,
    chart_type: ChartType,
    /// The drawings JSON last written for the current symbol.
    saved_drawings: String,
}

/// What the toolbars read from the host.
struct HostState {
    symbol: String,
    tf: Timeframe,
    chart_type: ChartType,
}

impl ChartAppState for HostState {
    fn active_symbol(&self) -> &str {
        &self.symbol
    }
    fn active_timeframe(&self) -> &Timeframe {
        &self.tf
    }
    fn chart_type(&self) -> ChartType {
        self.chart_type
    }
    fn is_connected(&self) -> bool {
        true
    }
    fn is_replay_active(&self) -> bool {
        false
    }
}

fn to_timeframe(tf: Tf) -> Timeframe {
    match tf {
        Tf::S10 => Timeframe::Sec10,
        Tf::M1 => Timeframe::Min1,
        Tf::M5 => Timeframe::Min5,
        Tf::M15 => Timeframe::Min15,
        Tf::H1 => Timeframe::Hour1,
        Tf::D1 => Timeframe::Day1,
    }
}

fn from_timeframe(tf: &Timeframe) -> Option<Tf> {
    Tf::ALL.into_iter().find(|t| to_timeframe(*t) == *tf)
}

fn bar(t: u64, c: &Candle) -> Bar {
    let time = DateTime::from_timestamp(t as i64, 0).unwrap_or_default();
    Bar::new(time, c.o, c.h, c.l, c.c, c.v)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub(crate) fn store_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("tradedeck"))
}

fn drawings_path(symbol: &str) -> Option<PathBuf> {
    let safe: String = symbol.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    store_dir().map(|d| d.join("drawings").join(format!("{safe}.json")))
}

fn settings_path() -> Option<PathBuf> {
    store_dir().map(|d| d.join("chart-settings.json"))
}

fn studies_path() -> Option<PathBuf> {
    store_dir().map(|d| d.join("studies.json"))
}

pub(crate) fn write_file(path: Option<PathBuf>, text: &str) {
    if let Some(path) = path {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, text);
    }
}

impl EcChart {
    pub fn new() -> Self {
        let mut top = TopToolbar::new();
        // Only what Tradedeck can back today: interval, chart type, studies, undo and redo.
        for c in [
            Control::Menu, Control::SymbolSearch, Control::Compare, Control::Alerts, Control::Replay,
            Control::Layouts, Control::Trading, Control::Publish, Control::Templates, Control::QuickSearch,
            Control::Settings, Control::Fullscreen, Control::Snapshot, Control::Theme,
        ] {
            top.set_control_visible(c, false);
        }
        // Offer only the intervals Tradedeck builds bars for.
        top.timeframe_selector.set_supported_timeframes(Some(Tf::ALL.iter().map(|t| to_timeframe(*t)).collect()));

        // Right-click menus: leave out what has nothing behind it here (alerts, orders, object tree, export).
        let mut menus = ChartMenus::default();
        for c in [Control::Alerts, Control::Trading, Control::ObjectTree, Control::ExportData, Control::Publish] {
            menus.set_control_visible(c, false);
        }

        // Chart trading: buttons on the right of the toolbar and rows in the background menu.
        for (id, label) in [("buy", "Buy"), ("sell", "Sell"), ("cancel", "Cancel")] {
            top.host_entries.push(ToolbarEntry::new(id, label));
        }
        menus.host_entries.push(HostMenuEntry::new("bracket_buy", "Buy bracket here").when(|c| matches!(c.target, RightClickTarget::Background { .. } | RightClickTarget::Element { .. }) && c.price.is_finite()));
        menus.host_entries.push(HostMenuEntry::new("bracket_sell", "Sell here").when(|c| matches!(c.target, RightClickTarget::Background { .. } | RightClickTarget::Element { .. }) && c.price.is_finite()));

        let mut chart = Chart::new(BarData::from_bars(Vec::new()));
        chart.set_tooltip_enabled(false); // no hover readout box
        chart.config_mut().navigation_buttons = NavigationButtons::Never; // no -, +, <, > strip
        // Saved chart settings (colours, scales, canvas...) from the settings dialog.
        if let Some(saved) = settings_path().and_then(|p| std::fs::read_to_string(p).ok()) {
            if let Ok(state) = serde_json::from_str::<ChartSettingsState>(&saved) {
                let _ = state.apply_to_chart(&mut chart);
            }
        }

        // The studies (indicators) the user added, with their inputs and styles.
        let mut saved_studies = String::new();
        if let Some(text) = studies_path().and_then(|p| std::fs::read_to_string(p).ok()) {
            if let Ok(list) = serde_json::from_str::<Vec<egui_charts::studies::StudyTemplate>>(&text) {
                for t in list {
                    if let Ok(ind) = t.create() {
                        chart.add_indicator(ind);
                    }
                }
            }
        }
        if let Ok(j) = serde_json::to_string(&chart.indicators().map(|(_, i)| egui_charts::studies::StudyTemplate::from_study(i)).collect::<Vec<_>>()) {
            saved_studies = j;
        }
        // The countdown to the bar's close needs a clock; the computer's is close enough.
        chart.set_server_time(Some(chrono::Utc::now()));

        Self {
            focused: false,
            saved_studies,
            chart,
            symbol: String::new(),
            tf: None,
            first_t: 0,
            last_t: 0,
            seen: Vec::new(),
            demo_base: 0,
            top,
            draw: {
                let mut d = DrawingToolbar::new();
                d.config.width = LIB_TOOLS_W;
                d
            },
            menus,
            indicators: IndicatorDialog::new(),
            study_settings: IndicatorSettingsDialog::default(),
            settings: {
                let mut d = SettingsDialog::new();
                d.set_control_visible(Control::Trading, false);
                d.set_control_visible(Control::Alerts, false);
                d
            },
            drawing_props: DrawingPropertiesDialog::default(),
            data_table: DataTableDialog::new(),
            chart_type: ChartType::Candles,
            saved_drawings: String::new(),
        }
    }

    /// Time of candle `c` as the chart should show it. Demo candles carry their index, not a time, so
    /// they are laid out one timeframe apart, ending at the start of the current interval.
    fn stamp(&self, c: &Candle, demo: bool, tf: Tf) -> u64 {
        if demo {
            self.demo_base + c.t * tf.secs()
        } else {
            c.t
        }
    }

    /// Writes the current symbol's drawings when they changed.
    fn persist_drawings(&mut self) {
        if self.symbol.is_empty() {
            return;
        }
        if let Ok(json) = self.chart.save_drawings().and_then(|saved| saved.to_json()) {
            if json != self.saved_drawings {
                write_file(drawings_path(&self.symbol), &json);
                self.saved_drawings = json;
            }
        }
    }

    /// Swaps the drawings for `symbol`'s saved ones (or none).
    fn load_drawings(&mut self, symbol: &str) {
        self.chart.drawings_mut().clear_all();
        if let Some(json) = drawings_path(symbol).and_then(|p| std::fs::read_to_string(p).ok()) {
            let _ = self.chart.load_drawings(&json);
        }
        self.saved_drawings = self.chart.save_drawings().and_then(|saved| saved.to_json()).unwrap_or_default();
    }

    /// The library follows a new bar by resetting the space on the right to its default, which throws away
    /// the space the user made by panning or zooming. That is turned off; `sync` does the following itself.
    fn keep_view_options(&mut self) {
        if self.chart.chart_options().time_scale.shift_visible_range_on_new_bar {
            let mut o = self.chart.chart_options().clone();
            o.time_scale.shift_visible_range_on_new_bar = false;
            self.chart.set_chart_options(o);
        }
    }

    /// The countdown needs the instant the forming bar ends. Left to the library it works that out from an exchange
    /// session, which has no hours for these symbols: the bars of the pre-market or after hours fall outside it and
    /// no countdown is drawn. The bar ends where the next one opens, whatever the session says. Bars of a day or
    /// more are left to the library.
    fn set_bar_close(&mut self, tf: Tf) {
        let step = tf.secs();
        let close = (step < 86_400).then(|| DateTime::from_timestamp(((now_secs() / step + 1) * step) as i64, 0)).flatten();
        self.chart.set_bar_close_time(close);
    }

    /// How far the right edge of the view is from the newest bar, in bars: positive is empty space on the right.
    fn view_offset(&self) -> Option<f32> {
        let r = self.chart.visible_logical_range()?;
        let n = self.chart.bars(SeriesId::MAIN).len();
        (n > 0).then(|| r.right - (n as f32 - 1.0))
    }

    /// Pushes new or changed candles into the chart, or replaces its data when the symbol, timeframe or
    /// history changed. The chart itself is never rebuilt, so studies and settings stay.
    fn sync(&mut self, symbol: &str, tf: Tf, candles: &[Candle], dragging: bool) {
        self.sync_data(symbol, tf, candles, dragging);
        // Changing the symbol or timeframe makes the chart forget its clock and the end of the bar, which the
        // countdown needs, so they are given again on every frame, after the data.
        self.chart.set_server_time(Some(chrono::Utc::now()));
        self.set_bar_close(tf);
    }

    fn sync_data(&mut self, symbol: &str, tf: Tf, candles: &[Candle], dragging: bool) {
        let (Some(first), Some(last)) = (candles.first(), candles.last()) else { return };
        self.keep_view_options();
        let demo = last.t < 1_000_000_000;
        // A history that starts later than before is just the rolling window sliding as bars are added: that is
        // not a reload (reloading re-centres the view), only older data or another symbol/timeframe is.
        // A history that fills a gap (bars between the cached ones and the ones built live since) or completes a bar
        // the cache held unfinished changes bars behind the newest: the chart is given the series again.
        let changed = self.symbol != symbol || self.tf != Some(tf) || first.t < self.first_t || last.t < self.last_t || behind_changed(&self.seen, candles);
        if changed {
            let symbol_changed = self.symbol != symbol;
            if symbol_changed {
                self.persist_drawings();
            }
            if demo {
                let step = tf.secs();
                self.demo_base = (now_secs() / step) * step - (candles.len() as u64 - 1) * step;
            }
            let bars: Vec<Bar> = candles.iter().map(|c| bar(self.stamp(c, demo, tf), c)).collect();
            self.chart.set_data(SeriesId::MAIN, bars);
            self.chart.set_symbol(symbol);
            self.chart.set_timeframe(to_timeframe(tf));
            self.symbol = symbol.to_string();
            self.tf = Some(tf);
            self.first_t = first.t;
            self.last_t = last.t;
            self.seen = fingerprint(candles);
            if symbol_changed {
                self.load_drawings(symbol);
            }
            return;
        }
        // update() merges a bar by its opening time: the forming bar is replaced, a new one is appended.
        // The view is the user's: a new bar moves it by one bar so the chart keeps its place, it never resets it.
        let appended = last.t > self.last_t;
        let offset = if appended && !dragging { self.view_offset() } else { None };
        let from = candles.partition_point(|c| c.t < self.last_t);
        for c in &candles[from..] {
            self.chart.update(SeriesId::MAIN, bar(self.stamp(c, demo, tf), c));
        }
        if let Some(off) = offset.filter(|o| *o >= -1.5) {
            // Near the live edge the view follows the new bar with the space on the right the user left.
            self.chart.scroll_to_position(off, false);
        }
        self.first_t = first.t;
        self.last_t = last.t;
        self.seen = fingerprint(candles);
    }

    fn on_menu(&mut self, ctx: &egui::Context, action: ChartContextAction, trade: &mut TradeUi, symbol: &str) {
        match action {
            ChartContextAction::Host { id, context } => {
                let side = if id == "bracket_sell" { Side::Sell } else { Side::Buy };
                self.new_draft(trade, symbol, side, context.price);
            }
            ChartContextAction::Chart(a) => match a {
                ContextMenuAction::OpenSettings | ContextMenuAction::OpenSeriesSettings => {
                    self.settings.open(ChartSettingsState::from_chart(&self.chart));
                }
                ContextMenuAction::OpenDataTable => self.data_table.open(),
                ContextMenuAction::ResetChart => self.chart.reset_chart_view(),
                ContextMenuAction::CopyPrice(p) => ctx.copy_text(crate::theme::fmt_price(p)),
                ContextMenuAction::RemoveAllIndicators => self.remove_all_studies(),
                _ => {}
            },
            ChartContextAction::Series(SeriesContextMenuAction::OpenSettings) => {
                self.settings.open(ChartSettingsState::from_chart(&self.chart));
            }
            ChartContextAction::Series(SeriesContextMenuAction::AddIndicator)
            | ChartContextAction::Study { action: StudyContextMenuAction::AddIndicator, .. } => self.indicators.open(),
            ChartContextAction::Drawing(DrawingContextMenuAction::Edit) => {
                if let Some(id) = self.chart.drawings().selected_ids().next() {
                    self.drawing_props.open_for_chart(&self.chart, DrawingId(id));
                }
            }
            _ => {}
        }
    }

    /// Lays out a bracket for `side` with its entry at `price`; the stop and target start a tenth of the
    /// visible price range away (at least five ticks), the target twice as far as the stop.
    fn new_draft(&mut self, trade: &mut TradeUi, symbol: &str, side: Side, price: f64) {
        if side == Side::Sell {
            // Long-only: Sell is a plain limit sell of the position at the clicked price.
            let tk = tick(price.max(0.01));
            trade.sell_at = Some((price / tk).round() * tk);
            trade.armed = None;
            trade.draft = None;
            trade.key_wait = None;
            return;
        }
        let m = self.chart.get_chart_mapping();
        let tk = tick(price.max(0.01));
        let r2 = |v: f64| (v / tk).round() * tk;
        let span = (m.y_to_price(m.rect.min.y) - m.y_to_price(m.rect.max.y)).abs();
        let dist = r2((span * 0.1).max(tk * 5.0));
        let sg = if side == Side::Buy { 1.0 } else { -1.0 };
        let entry = r2(price);
        trade.draft = Some(Draft { symbol: symbol.to_string(), slot: 0, side, entry, stop: r2((entry - sg * dist).max(tk)), tp: r2(entry + sg * 2.0 * dist), size: trade.draft_size });
        trade.armed = None;
        trade.key_wait = None;
        self.chart.drawings_mut().set_active_tool(None);
    }

    /// Writes the studies when they changed (added, removed, or their settings applied).
    fn persist_studies(&mut self) {
        let list: Vec<egui_charts::studies::StudyTemplate> = self.chart.indicators().map(|(_, i)| egui_charts::studies::StudyTemplate::from_study(i)).collect();
        if let Ok(json) = serde_json::to_string(&list) {
            if json != self.saved_studies {
                write_file(studies_path(), &json);
                self.saved_studies = json;
            }
        }
    }

    fn remove_all_studies(&mut self) {
        let ids: Vec<SeriesId> = self.chart.indicators().map(|(id, _)| id).collect();
        self.chart.user_action(|c| {
            for id in ids {
                c.remove_series(id);
            }
        });
    }

    /// Draws toolbars and chart. Returns the timeframe the user picked in the toolbar, if any, and whether
    /// the pointer is over the chart (typing a ticker works while it is).
    pub fn show(&mut self, ui: &mut egui::Ui, symbol: &str, tf: Tf, candles: &[Candle], trade: &mut TradeUi, env: &TradeEnv, live: &[LiveLine]) -> EcOut {
        let dragging = ui.input(|i| i.pointer.any_down());
        self.sync(symbol, tf, candles, dragging);
        let mut out = EcOut::default();
        let mut picked = None;
        if trade.draft.as_ref().is_some_and(|d| d.symbol != symbol) {
            trade.draft = None;
        }
        // Buy / Sell arm a bracket (click a price to place it); Cancel discards that, or else cancels the
        // symbol's working orders.
        let label = |side: Side, name: &str| if trade.armed == Some(side) { format!("{name}: click a price") } else { name.to_string() };
        self.top.host_entries[0].label = label(Side::Buy, "Buy");
        self.top.host_entries[1].label = label(Side::Sell, "Sell");
        let state = HostState { symbol: symbol.to_string(), tf: to_timeframe(tf), chart_type: self.chart_type };

        self.top.timeframe_selector.current = state.tf;
        match self.top.show_with_state(ui, &state) {
            TopToolbarAction::IntervalSelected(t) => picked = from_timeframe(&t),
            TopToolbarAction::ChartStyleSelected(t) => {
                self.chart_type = t;
                self.chart.set_chart_type(t);
            }
            TopToolbarAction::OpenIndicators => self.indicators.open(),
            TopToolbarAction::Undo => {
                self.chart.undo();
            }
            TopToolbarAction::Redo => {
                self.chart.redo();
            }
            TopToolbarAction::Host(id) => match id.as_str() {
                "buy" | "sell" => {
                    let side = if id == "buy" { Side::Buy } else { Side::Sell };
                    trade.armed = if trade.armed == Some(side) { None } else { Some(side) };
                    trade.draft_size = crate::chart::DraftSize::Settings;
                    trade.draft = None;
                    trade.key_wait = None;
                    self.chart.drawings_mut().set_active_tool(None);
                }
                "cancel" => {
                    if trade.armed.is_some() || trade.draft.is_some() || trade.key_wait.is_some() {
                        trade.armed = None;
                        trade.draft = None;
                        trade.key_wait = None;
                    } else {
                        out.cancel_orders = true;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        let theme = Theme::dark();
        if let IndicatorDialogAction::AddIndicator(ind) = self.indicators.show(ui.ctx(), &theme) {
            self.chart.add_indicator(ind);
        }

        // The library draws its toolbar at a fixed 52 px column with 38 px buttons and has no size option, so
        // it is hosted in its own layer and scaled down. Its scroll bar is hidden (the wheel still scrolls).
        let tools = egui::Panel::left("ec_draw_tools").resizable(false).exact_size(TOOLS_W).show_separator_line(false).show_inside(ui, |ui| {
            let rect = ui.max_rect();
            let id = egui::Id::new("ec_draw_tools_area");
            let layer = egui::LayerId::new(egui::Order::Middle, id);
            let k = TOOLS_SCALE;
            ui.ctx().set_transform_layer(layer, egui::emath::TSTransform::new(rect.min.to_vec2() * (1.0 - k), k));
            let mut action = DrawingToolbarAction::None;
            egui::Area::new(id).order(egui::Order::Middle).fixed_pos(rect.min).constrain(false).show(ui.ctx(), |ui| {
                ui.set_min_size(egui::vec2(LIB_TOOLS_W, rect.height() / k));
                ui.set_max_size(egui::vec2(LIB_TOOLS_W, rect.height() / k));
                let sc = &mut ui.spacing_mut().scroll;
                sc.bar_width = 0.0;
                sc.floating_width = 0.0;
                sc.floating_allocated_width = 0.0;
                action = self.draw.show_with_action(ui);
            });
            action
        });
        match tools.inner {
            DrawingToolbarAction::SelectTool(t) => {
                self.chart.drawings_mut().set_active_tool(Some(t));
            }
            DrawingToolbarAction::ClearAllDrawings | DrawingToolbarAction::RemoveAllDrawings => {
                self.chart.drawings_mut().clear_all();
            }
            DrawingToolbarAction::RemoveAllIndicators => self.remove_all_studies(),
            _ => {}
        }

        // The library draws a focus ring in the selection colour around a focused chart; hide it.
        let resp = ui
            .scope(|ui| {
                ui.visuals_mut().selection.stroke.color = egui::Color32::TRANSPARENT;
                self.chart.show(ui)
            })
            .inner;
        self.focused = resp.has_focus();
        self.persist_studies();

        // Chart trading. Esc drops whatever is pending; a click while armed places the draft; a click while
        // a hotkey order waits for a price returns that price.
        let mapping = self.chart.get_chart_mapping();
        let plot = mapping.rect;
        let y = |p: f64| mapping.price_to_y(p);
        let price_at = |yy: f32| mapping.y_to_price(yy);
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) && (trade.armed.is_some() || trade.draft.is_some() || trade.key_wait.is_some()) {
            trade.armed = None;
            trade.draft = None;
            trade.key_wait = None;
        }
        let click = resp.clicked().then(|| resp.interact_pointer_pos()).flatten().filter(|q| plot.contains(*q));
        if let (Some(q), Some(side)) = (click, trade.armed) {
            self.new_draft(trade, symbol, side, price_at(q.y));
        } else if let (Some(q), true) = (click, trade.key_wait.is_some()) {
            out.price_click = Some(price_at(q.y));
        }
        if (trade.armed.is_some() || trade.key_wait.is_some()) && resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if trade.draft.is_some() && plot.width() > 10.0 {
            let p = ui.painter().clone();
            let pc = ui.painter().with_clip_rect(plot);
            let mut o = ChartOut::default();
            draw_draft(ui, &p, &pc, plot, plot.max.x + 30.0, trade, env, 0, &y, &price_at, &mut o);
            out.confirm = o.confirm;
        }
        if !live.is_empty() && plot.width() > 10.0 {
            let p = ui.painter().clone();
            let pc = ui.painter().with_clip_rect(plot);
            let mut o = ChartOut::default();
            draw_live(ui, &p, &pc, plot, plot.max.x + 30.0, live, 0, &y, &price_at, &mut o);
            out.modify = o.modify;
        }

        // Right-click menus (chart, series, study, drawing, axes).
        if let Some(action) = self.menus.show(ui.ctx(), &mut self.chart) {
            self.on_menu(ui.ctx(), action, trade, symbol);
        }

        // The legend's gear button (or a double-click on a study) asks the host to open the study's
        // settings; the dialog previews changes live and returns the edit on Apply.
        if let Some(id) = self.chart.take_indicator_settings_request() {
            if id != SeriesId::MAIN {
                self.study_settings.open_for_chart(&self.chart, id);
            } else {
                self.settings.open(ChartSettingsState::from_chart(&self.chart));
            }
        }
        if let Some(edit) = self.study_settings.show_preview_for_chart(ui.ctx(), &theme, &mut self.chart) {
            self.chart.user_action(|c| {
                if let Some(study) = c.indicator_mut(edit.id) {
                    let _ = study.apply_settings(&edit.inputs, edit.settings);
                }
            });
        }

        // Chart settings dialog: previews live, Apply commits one undo step and is saved for next time.
        if let SettingsAction::Apply(state) = self.settings.show_preview_for_chart(ui.ctx(), &theme, &mut self.chart) {
            self.chart.user_action(|c| {
                let _ = state.apply_to_chart(c);
            });
            if let Ok(json) = serde_json::to_string(&*state) {
                write_file(settings_path(), &json);
            }
        }

        // Drawing properties and the data table.
        self.drawing_props.show_and_apply(ui.ctx(), &mut self.chart);
        if let DataTableAction::Export(csv) = self.data_table.show(ui.ctx(), &self.chart) {
            let dir = dirs::download_dir().or_else(dirs::home_dir);
            write_file(dir.map(|d| d.join(format!("{symbol}-{}.csv", tf.label()))), &csv);
        }

        // Save drawings once an edit has finished (pointer released or a key pressed).
        if ui.input(|i| i.pointer.any_released() || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))) {
            self.persist_drawings();
        }
        out.picked = picked;
        out.hover = ui.ui_contains_pointer();
        out
    }
}

/// What the host needs back from the chart each frame.
#[derive(Default)]
pub struct EcOut {
    pub picked: Option<Tf>,
    /// The pointer is over the chart (typing a ticker works while it is).
    pub hover: bool,
    /// Confirm was pressed on the bracket draft.
    pub confirm: Option<(Draft, f64)>,
    /// A price was clicked while a hotkey order waited for one.
    pub price_click: Option<f64>,
    /// The Cancel button was pressed with nothing pending: cancel the symbol's working orders.
    pub cancel_orders: bool,
    /// A line of a sent order was dropped on a new price.
    pub modify: Option<(i32, f64)>,
}

/// What identifies a bar for change detection: its opening time and its volume.
fn fingerprint(candles: &[Candle]) -> Vec<(u64, u64)> {
    candles.iter().map(|c| (c.t, c.v.to_bits())).collect()
}

/// True when the bars before the newest one are not what the chart was given last time: bars inserted between
/// old ones, or a bar whose volume changed after it closed. The newest bar is left out, it is the one forming.
/// Bars sliding off the old end or appended at the new end are not a change.
fn behind_changed(prev: &[(u64, u64)], now: &[Candle]) -> bool {
    let (Some(first), Some(prev_last)) = (now.first(), prev.last()) else { return false };
    let lo = prev[0].0.max(first.t);
    let hi = prev_last.0;
    // The new series starts after everything the chart has: nothing in common, so it is a new series.
    if lo > hi {
        return true;
    }
    let a = &prev[prev.partition_point(|p| p.0 < lo)..prev.partition_point(|p| p.0 < hi)];
    let b_from = now.partition_point(|c| c.t < lo);
    let b_to = now.partition_point(|c| c.t < hi);
    let b = &now[b_from..b_to];
    a.len() != b.len() || a.iter().zip(b).any(|(p, c)| p.0 != c.t || p.1 != c.v.to_bits())
}

#[cfg(test)]
mod view_tests {
    use super::*;

    fn candle(i: u64) -> Candle {
        let p = 10.0 + (i % 7) as f64 * 0.01;
        Candle { t: 1_700_000_000 + i * 60, o: p, h: p + 0.02, l: p - 0.02, c: p + 0.01, v: 100.0 }
    }


    fn candle_at(t: u64) -> Candle {
        Candle { t, o: 10.0, h: 10.05, l: 9.95, c: 10.02, v: 100.0 }
    }

    /// The countdown the chart draws under the last price tag (`mm:ss`), if any.
    fn countdown(ctx: &egui::Context, ec: &mut EcChart, t: f64) -> Option<String> {
        fn walk(s: &egui::Shape, out: &mut Option<String>) {
            match s {
                egui::Shape::Text(t) => {
                    // the tag holds the price, then the countdown on a line of its own
                    if let Some((_, last)) = t.galley.text().rsplit_once('\n') {
                        let b = last.as_bytes();
                        if b.len() == 5 && b[2] == b':' {
                            *out = Some(last.to_string());
                        }
                    }
                }
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 700.0)));
        input.time = Some(t);
        let mut out = ctx.run_ui(input, |ui| {
            ec.chart.show(ui);
        });
        out.textures_delta.clear();
        let mut found = None;
        for cs in &out.shapes {
            walk(&cs.shape, &mut found);
        }
        found
    }

    /// The time left until the next bar is drawn, also when the newest bar is a few minutes old (a thin stock has
    /// no trade for a while) and after the symbol changed (which makes the chart forget its clock).
    #[test]
    fn countdown_is_drawn() {
        let now = now_secs();
        for (name, back) in [("current bar", 0u64), ("bar 3 minutes old", 180)] {
            let ctx = egui::Context::default();
            let mut ec = EcChart::new();
            let last = now / 60 * 60 - back;
            let candles: Vec<Candle> = (0..200u64).map(|i| candle_at(last - (199 - i) * 60)).collect();
            ec.sync("TEST", Tf::M1, &candles, false);
            let mut seen = None;
            for k in 0..6 {
                seen = countdown(&ctx, &mut ec, k as f64 * 0.1);
            }
            let text = seen.unwrap_or_else(|| panic!("{name}: no countdown"));
            let secs: u64 = text[..2].parse::<u64>().unwrap() * 60 + text[3..].parse::<u64>().unwrap();
            assert!(secs <= 60, "{name}: {text}");
            // another symbol: the clock is given again
            ec.sync("OTHER", Tf::M1, &candles, false);
            let mut seen = None;
            for k in 0..6 {
                seen = countdown(&ctx, &mut ec, 1.0 + k as f64 * 0.1);
            }
            assert!(seen.is_some(), "{name}: no countdown after a symbol change");
        }
    }

    fn frame(ctx: &egui::Context, ec: &mut EcChart, t: f64) {
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 700.0)));
        input.time = Some(t);
        let mut out = ctx.run_ui(input, |ui| {
            ec.chart.show(ui);
        });
        out.textures_delta.clear();
    }

    /// Distance of the right edge of the view from the last bar, in bars, and the bars shown.
    fn edge(ec: &EcChart, _n: usize) -> (f64, f64) {
        // the chart keeps every bar it was given, so measure against its own count
        let n = ec.chart.bars(SeriesId::MAIN).len();
        let r = ec.chart.visible_logical_range().unwrap();
        (r.right as f64 - (n as f64 - 1.0), r.right as f64 - r.left as f64)
    }

    /// A new bar must leave the view where the user put it: the space on the right stays as it was near the
    /// live edge, and a view scrolled back stays on its bars. The window slides as in the app (oldest bar drops).
    #[test]
    fn a_new_bar_does_not_reset_the_view() {
        for pos in [2.5_f32, 30.0, 10.0, 0.0, -1.0, -10.0, -60.0] {
            let ctx = egui::Context::default();
            let mut ec = EcChart::new();
            let mut candles: Vec<Candle> = (0..200).map(candle).collect();
            ec.sync("TEST", Tf::M1, &candles, false);
            frame(&ctx, &mut ec, 0.0);
            frame(&ctx, &mut ec, 0.1);
            ec.chart.scroll_to_position(pos, false);
            frame(&ctx, &mut ec, 0.2);
            let (start, span) = edge(&ec, 200);
            for k in 0..5u64 {
                // the forming bar changes first, then a new one opens and the oldest drops
                let mut forming = candles.last().cloned().unwrap();
                forming.c += 0.05;
                *candles.last_mut().unwrap() = forming;
                ec.sync("TEST", Tf::M1, &candles, false);
                frame(&ctx, &mut ec, 0.3 + k as f64);
                candles.push(candle(200 + k));
                candles.remove(0);
                ec.sync("TEST", Tf::M1, &candles, false);
                frame(&ctx, &mut ec, 0.4 + k as f64);
                frame(&ctx, &mut ec, 0.5 + k as f64);
            }
            let (now, span_now) = edge(&ec, 200);
            // Near the live edge the space on the right is kept; scrolled back the view stays on its bars, which
            // the library measures from the newest bar, so the distance grows by one per bar.
            let want = if pos >= -1.5 { start } else { start - 5.0 };
            assert!((now - want).abs() < 0.05, "pos {pos}: offset {start} -> {now}, wanted {want}");
            assert!((span_now - span).abs() < 0.05, "pos {pos}: zoom changed {span} -> {span_now}");
        }
    }

    /// Back on a symbol: the cache gives bars up to a while ago, a trade opens a bar now, and then the history
    /// that fills what is between arrives. The chart must show those bars too.
    #[test]
    fn a_history_that_fills_a_gap_reaches_the_chart() {
        let ctx = egui::Context::default();
        let mut ec = EcChart::new();
        let cached: Vec<Candle> = (0..100).map(candle).collect();
        ec.sync("TEST", Tf::M1, &cached, false);
        frame(&ctx, &mut ec, 0.0);
        // ten minutes later a live trade opens a new bar
        let mut with_live = cached.clone();
        with_live.push(candle(110));
        ec.sync("TEST", Tf::M1, &with_live, false);
        assert_eq!(ec.chart.bars(SeriesId::MAIN).len(), 101);
        // the download arrives: the bars of the gap and the live bar
        let full: Vec<Candle> = (0..=110).map(candle).collect();
        ec.sync("TEST", Tf::M1, &full, false);
        frame(&ctx, &mut ec, 0.1);
        assert_eq!(ec.chart.bars(SeriesId::MAIN).len(), 111, "the gap bars are missing");
        // normal running afterwards does not reload: the forming bar changes, a bar opens, the oldest drops
        let mut next = full.clone();
        next.last_mut().unwrap().c += 0.1;
        next.last_mut().unwrap().v += 5.0;
        ec.sync("TEST", Tf::M1, &next, false);
        next.push(candle(111));
        next.remove(0);
        ec.sync("TEST", Tf::M1, &next, false);
        assert_eq!(ec.chart.bars(SeriesId::MAIN).len(), 112);
    }

    #[test]
    fn only_a_change_behind_the_newest_bar_counts() {
        // no overlap at all (the window jumped past what the chart has): a reload, and no panic
        let old: Vec<Candle> = (0..5).map(candle).collect();
        let later: Vec<Candle> = (50..60).map(candle).collect();
        assert!(behind_changed(&fingerprint(&old), &later));
        assert!(!behind_changed(&fingerprint(&old[..1]), &old[..1]));
        let a: Vec<Candle> = (0..10).map(candle).collect();
        let seen = fingerprint(&a);
        assert!(!behind_changed(&seen, &a));
        let mut forming = a.clone();
        forming[9].v += 1.0;
        assert!(!behind_changed(&seen, &forming));
        let mut slid: Vec<Candle> = a[2..].to_vec();
        slid.push(candle(10));
        assert!(!behind_changed(&seen, &slid));
        let mut done = a.clone();
        done[5].v += 1.0;
        assert!(behind_changed(&seen, &done));
        let mut gap: Vec<Candle> = (0..4).map(candle).collect();
        gap.extend((8..11).map(candle));
        let seen_gap = fingerprint(&gap);
        assert!(behind_changed(&seen_gap, &(0..11).map(candle).collect::<Vec<_>>()));
    }
}
