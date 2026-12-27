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
use egui_charts::ui::context_menu::{ChartContextAction, ChartMenus, ContextMenuAction};
use egui_charts::ui::dialogs::drawing_properties::{DrawingId, DrawingPropertiesDialog};
use egui_charts::ui::dialogs::indicator_dialog::IndicatorSettingsDialog;
use egui_charts::ui::dialogs::{
    DataTableAction, DataTableDialog, DrawingContextMenuAction, SeriesContextMenuAction, StudyContextMenuAction,
};
use egui_charts::ui::drawing_toolbar::{DrawingToolbar, DrawingToolbarAction};
use egui_charts::ui::top_toolbar::{
    IndicatorDialog, IndicatorDialogAction, SettingsAction, SettingsDialog, TopToolbar, TopToolbarAction,
};
use egui_charts::ui::Control;
use egui_charts::widget::settings::ChartSettingsState;
use egui_charts::widget::{Chart, SeriesId};

use crate::market::Tf;
use crate::model::Candle;

pub struct EcChart {
    chart: Chart,
    /// Symbol and timeframe the chart currently shows.
    symbol: String,
    tf: Option<Tf>,
    first_t: u64,
    last_t: u64,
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

fn store_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("tradedeck"))
}

fn drawings_path(symbol: &str) -> Option<PathBuf> {
    let safe: String = symbol.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    store_dir().map(|d| d.join("drawings").join(format!("{safe}.json")))
}

fn settings_path() -> Option<PathBuf> {
    store_dir().map(|d| d.join("chart-settings.json"))
}

fn write_file(path: Option<PathBuf>, text: &str) {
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

        let mut chart = Chart::new(BarData::from_bars(Vec::new()));
        chart.set_tooltip_enabled(false); // no hover readout box
        chart.config_mut().navigation_buttons = NavigationButtons::Never; // no -, +, <, > strip
        // Saved chart settings (colours, scales, canvas...) from the settings dialog.
        if let Some(saved) = settings_path().and_then(|p| std::fs::read_to_string(p).ok()) {
            if let Ok(state) = serde_json::from_str::<ChartSettingsState>(&saved) {
                let _ = state.apply_to_chart(&mut chart);
            }
        }

        Self {
            chart,
            symbol: String::new(),
            tf: None,
            first_t: 0,
            last_t: 0,
            demo_base: 0,
            top,
            draw: DrawingToolbar::new(),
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

    /// Pushes new or changed candles into the chart, or replaces its data when the symbol, timeframe or
    /// history changed. The chart itself is never rebuilt, so studies and settings stay.
    fn sync(&mut self, symbol: &str, tf: Tf, candles: &[Candle]) {
        let (Some(first), Some(last)) = (candles.first(), candles.last()) else { return };
        let demo = last.t < 1_000_000_000;
        let changed = self.symbol != symbol || self.tf != Some(tf) || self.first_t != first.t || last.t < self.last_t;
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
            if symbol_changed {
                self.load_drawings(symbol);
            }
            return;
        }
        // update() merges a bar by its opening time: the forming bar is replaced, a new one is appended.
        let from = candles.partition_point(|c| c.t < self.last_t);
        for c in &candles[from..] {
            self.chart.update(SeriesId::MAIN, bar(self.stamp(c, demo, tf), c));
        }
        self.last_t = last.t;
    }

    fn on_menu(&mut self, ctx: &egui::Context, action: ChartContextAction) {
        match action {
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
    pub fn show(&mut self, ui: &mut egui::Ui, symbol: &str, tf: Tf, candles: &[Candle]) -> (Option<Tf>, bool) {
        self.sync(symbol, tf, candles);
        let mut picked = None;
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
            _ => {}
        }
        let theme = Theme::dark();
        if let IndicatorDialogAction::AddIndicator(ind) = self.indicators.show(ui.ctx(), &theme) {
            self.chart.add_indicator(ind);
        }

        egui::Panel::left("ec_draw_tools").resizable(false).exact_size(46.0).show_separator_line(false).show_inside(ui, |ui| {
            match self.draw.show_with_action(ui) {
                DrawingToolbarAction::SelectTool(t) => {
                    self.chart.drawings_mut().set_active_tool(Some(t));
                }
                DrawingToolbarAction::ClearAllDrawings | DrawingToolbarAction::RemoveAllDrawings => {
                    self.chart.drawings_mut().clear_all();
                }
                DrawingToolbarAction::RemoveAllIndicators => self.remove_all_studies(),
                _ => {}
            }
        });

        self.chart.show(ui);

        // Right-click menus (chart, series, study, drawing, axes).
        if let Some(action) = self.menus.show(ui.ctx(), &mut self.chart) {
            self.on_menu(ui.ctx(), action);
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
        (picked, ui.ui_contains_pointer())
    }
}
