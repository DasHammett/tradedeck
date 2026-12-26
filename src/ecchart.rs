//! Experiment: the 1-minute chart drawn by the egui-charts crate, fed from the same candles,
//! with the crate's top toolbar and left drawing toolbar.

use chrono::DateTime;
use eframe::egui;
use egui_charts::config::NavigationButtons;
use egui_charts::model::{Bar, BarData, ChartType, Timeframe};
use egui_charts::studies::Indicator;
use egui_charts::theme::Theme;
use egui_charts::ui::dialogs::indicator_dialog::IndicatorSettingsDialog;
use egui_charts::ui::app_state::ChartAppState;
use egui_charts::ui::drawing_toolbar::{DrawingToolbar, DrawingToolbarAction};
use egui_charts::ui::top_toolbar::{IndicatorDialog, IndicatorDialogAction, TopToolbar, TopToolbarAction};
use egui_charts::ui::Control;
use egui_charts::widget::{Chart, SeriesId};

use crate::market::Tf;
use crate::model::Candle;

pub struct EcChart {
    chart: Chart,
    symbol: String,
    first_t: u64,
    last_t: u64,
    top: TopToolbar,
    draw: DrawingToolbar,
    indicators: IndicatorDialog,
    study_settings: IndicatorSettingsDialog,
    chart_type: ChartType,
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

fn bar(c: &Candle) -> Bar {
    let time = DateTime::from_timestamp(c.t as i64, 0).unwrap_or_default();
    Bar::new(time, c.o, c.h, c.l, c.c, c.v)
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
        Self {
            chart: Self::fresh(Vec::new(), ""),
            symbol: String::new(),
            first_t: 0,
            last_t: 0,
            top,
            draw: DrawingToolbar::new(),
            indicators: IndicatorDialog::new(),
            study_settings: IndicatorSettingsDialog::default(),
            chart_type: ChartType::Candles,
        }
    }

    fn fresh(bars: Vec<Bar>, symbol: &str) -> Chart {
        let mut chart = Chart::new(BarData::from_bars(bars));
        chart.set_symbol(symbol);
        chart.set_tooltip_enabled(false); // no hover readout box
        chart.config_mut().navigation_buttons = NavigationButtons::Never; // no -, +, <, > strip
        chart
    }

    /// Pushes new or changed candles into the chart, or rebuilds it when the symbol or history changed.
    fn sync(&mut self, symbol: &str, candles: &[Candle]) {
        let (Some(first), Some(last)) = (candles.first(), candles.last()) else { return };
        if self.symbol != symbol || self.first_t != first.t || last.t < self.last_t {
            self.chart = Self::fresh(candles.iter().map(bar).collect(), symbol);
            self.chart.set_chart_type(self.chart_type);
            self.symbol = symbol.to_string();
            self.first_t = first.t;
            self.last_t = last.t;
            return;
        }
        // update() merges a bar by its opening time: the forming bar is replaced, a new one is appended.
        let from = candles.partition_point(|c| c.t < self.last_t);
        for c in &candles[from..] {
            self.chart.update(SeriesId::MAIN, bar(c));
        }
        self.last_t = last.t;
    }

    /// Draws toolbars and chart. Returns the timeframe the user picked in the toolbar, if any.
    pub fn show(&mut self, ui: &mut egui::Ui, symbol: &str, tf: Tf, candles: &[Candle]) -> Option<Tf> {
        self.sync(symbol, candles);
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
        if let IndicatorDialogAction::AddIndicator(ind) = self.indicators.show(ui.ctx(), &Theme::dark()) {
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
                _ => {}
            }
        });

        self.chart.show(ui);

        // The legend's gear button (or a double-click on a study) asks the host to open the study's
        // settings; the dialog previews changes live and returns the edit on Apply.
        if let Some(id) = self.chart.take_indicator_settings_request() {
            if id != SeriesId::MAIN {
                self.study_settings.open_for_chart(&self.chart, id);
            }
        }
        if let Some(edit) = self.study_settings.show_preview_for_chart(ui.ctx(), &Theme::dark(), &mut self.chart) {
            self.chart.user_action(|c| {
                if let Some(study) = c.indicator_mut(edit.id) {
                    let _ = study.apply_settings(&edit.inputs, edit.settings);
                }
            });
        }

        picked
    }
}
