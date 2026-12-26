//! Experiment: the 1-minute chart drawn by the egui-charts crate, fed from the same candles.

use chrono::DateTime;
use egui_charts::model::{Bar, BarData};
use egui_charts::widget::{Chart, SeriesId};

use crate::model::Candle;

pub struct EcChart {
    chart: Chart,
    symbol: String,
    first_t: u64,
    last_t: u64,
}

fn bar(c: &Candle) -> Bar {
    let time = DateTime::from_timestamp(c.t as i64, 0).unwrap_or_default();
    Bar::new(time, c.o, c.h, c.l, c.c, c.v)
}

impl EcChart {
    pub fn new() -> Self {
        Self { chart: Chart::new(BarData::from_bars(Vec::new())), symbol: String::new(), first_t: 0, last_t: 0 }
    }

    /// Pushes new or changed candles into the chart, or rebuilds it when the symbol or history changed.
    fn sync(&mut self, symbol: &str, candles: &[Candle]) {
        let (Some(first), Some(last)) = (candles.first(), candles.last()) else { return };
        if self.symbol != symbol || self.first_t != first.t || last.t < self.last_t {
            self.chart = Chart::new(BarData::from_bars(candles.iter().map(bar).collect()));
            self.chart.set_symbol(symbol);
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

    pub fn show(&mut self, ui: &mut eframe::egui::Ui, symbol: &str, candles: &[Candle]) {
        self.sync(symbol, candles);
        self.chart.show(ui);

        // Proof that the host can reach the chart's coordinates: a line of our own at the last close
        // (it must sit on the chart's own last-price tag), and the price under the pointer.
        let m = self.chart.get_chart_mapping();
        let painter = ui.painter().with_clip_rect(m.rect);
        if let Some(last) = candles.last() {
            let y = m.price_to_y(last.c);
            painter.hline(m.rect.x_range(), y, eframe::egui::Stroke::new(1.0, eframe::egui::Color32::from_rgb(255, 170, 0)));
        }
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| m.rect.contains(*p)) {
            let price = m.y_to_price(p.y);
            painter.text(
                p + eframe::egui::vec2(12.0, -14.0),
                eframe::egui::Align2::LEFT_BOTTOM,
                format!("{price:.3}"),
                eframe::egui::FontId::monospace(13.0),
                eframe::egui::Color32::from_rgb(255, 170, 0),
            );
        }
    }
}
