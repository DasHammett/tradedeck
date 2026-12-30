//! Connection settings, saved as JSON in the user's config directory.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Fonts: a font file for the numbers and data (empty = the built-in Kibernetyk Mono) and one for the rest of
/// the interface (empty = egui's default), each with its size in points (14 is the built-in size).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontCfg {
    pub data_path: String,
    pub data_size: f32,
    pub ui_path: String,
    pub ui_size: f32,
}

impl Default for FontCfg {
    fn default() -> Self {
        Self { data_path: String::new(), data_size: 14.0, ui_path: String::new(), ui_size: 14.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub client_id: i32,
    /// Empty means "use the first account TWS reports".
    pub account: String,
    /// Connect automatically when the app starts.
    pub auto_connect: bool,
    /// Refuse to connect to a port that is not a paper-trading port.
    pub paper_only: bool,
    /// Symbol to stream when connected.
    pub symbol: String,
    /// Which kind of market data to ask TWS for.
    pub data_kind: DataKind,
    /// Include pre-market and after-hours in the historical bars.
    pub extended_hours: bool,
    /// Scanner filters (applied by IBKR on the last price) and rows requested per scan.
    pub scan_min_price: f64,
    pub scan_max_price: f64,
    pub scan_rows: u16,
    /// Weight of each scan in the merged score: GAIN, VOL3, HOT, GAP, HALT.
    pub scan_weights: [f32; 5],
    /// How many rows the scanner shows (5..=20).
    pub scan_show: u16,
    /// How many scanner symbols get live quotes (the pool the burst detector watches).
    pub scan_pool: u16,
    /// Burst detector settings.
    pub burst: crate::burst::BurstParams,
    /// Order entry settings (off by default).
    pub orders: crate::orders::OrderCfg,
    /// User-defined order hotkeys.
    pub keymaps: Vec<crate::keymap::KeyMap>,
    /// The built-in hotkeys (F1-F5, Ctrl+B, Ctrl+Shift+S) were added to `keymaps` once; deleted ones stay deleted.
    pub keymaps_seeded: bool,
    /// Weight of volume per minute in the final ranking.
    pub scan_vol_weight: f32,
    /// Rows trading less than this many dollars per minute are hidden.
    pub scan_min_dollar_min: f64,
    /// Download SEC / FINRA data for the scanner columns (FLOAT, MCAP, SQZ, INTEL).
    pub enrich: bool,
    /// E-mail address sent to the SEC in the User-Agent, as its fair-access rule requires.
    pub sec_contact: String,
    /// Show a news icon in the scanner for stocks named in a fresh press release.
    pub news: bool,
    /// How many minutes an item counts as breaking.
    pub news_minutes: u32,
    /// RSS feeds polled for press releases (one per line in Settings).
    pub news_feeds: Vec<String>,
    /// Weights of the squeeze score (see `intel::squeeze`).
    pub sqz: crate::intel::SqzWeights,
    pub font: FontCfg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DataKind {
    #[default]
    Live,
    Delayed,
    Frozen,
    DelayedFrozen,
}

impl DataKind {
    pub const ALL: [DataKind; 4] = [DataKind::Live, DataKind::Delayed, DataKind::Frozen, DataKind::DelayedFrozen];
    pub fn label(self) -> &'static str {
        match self {
            DataKind::Live => "Live (needs market data subscription)",
            DataKind::Delayed => "Delayed (15-20 min, free)",
            DataKind::Frozen => "Frozen (last close, market closed)",
            DataKind::DelayedFrozen => "Delayed frozen",
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 7497,
            client_id: 21,
            account: String::new(),
            auto_connect: false,
            paper_only: true,
            symbol: "AAPL".into(),
            data_kind: DataKind::Live,
            extended_hours: true,
            scan_min_price: 0.5,
            scan_max_price: 50.0,
            scan_rows: 50,
            scan_weights: [1.0, 1.0, 0.8, 0.6, 0.4],
            scan_show: 10,
            scan_pool: 60,
            burst: crate::burst::BurstParams::default(),
            orders: crate::orders::OrderCfg::default(),
            keymaps: Vec::new(),
            keymaps_seeded: false,
            scan_vol_weight: 2.0,
            scan_min_dollar_min: 5000.0,
            enrich: true,
            sec_contact: String::new(),
            news: true,
            news_minutes: 60,
            news_feeds: crate::news::DEFAULT_FEEDS.iter().map(|s| s.to_string()).collect(),
            sqz: Default::default(),
            font: FontCfg::default(),
        }
    }
}

/// (label, port, is_paper)
pub const PRESETS: &[(&str, u16, bool)] = &[
    ("TWS paper", 7497, true),
    ("TWS live", 7496, false),
    ("IB Gateway paper", 4002, true),
    ("IB Gateway live", 4001, false),
];

impl Config {
    pub fn address(&self) -> String {
        format!("{}:{}", self.host.trim(), self.port)
    }

    /// True when the port is one of the standard paper ports.
    pub fn is_paper_port(&self) -> bool {
        PRESETS.iter().any(|(_, p, paper)| *p == self.port && *paper)
    }

    /// Returns a reason the config must not be used, if any.
    pub fn problem(&self) -> Option<String> {
        if self.host.trim().is_empty() {
            return Some("Host is empty.".into());
        }
        if self.port == 0 {
            return Some("Port must be between 1 and 65535.".into());
        }
        if self.symbol.trim().is_empty() {
            return Some("Symbol is empty.".into());
        }
        if self.paper_only && !self.is_paper_port() {
            return Some(format!(
                "Port {} is not a standard paper port (7497 or 4002). Untick \"Paper only\" to allow it.",
                self.port
            ));
        }
        let mut seen: Vec<String> = Vec::new();
        for k in self.keymaps.iter().filter(|k| k.enabled) {
            if k.hotkey.is_empty() {
                continue;
            }
            match crate::keymap::Hotkey::parse(&k.hotkey) {
                None => return Some(format!("Keymap \"{}\": \"{}\" is not a valid key combination.", k.name, k.hotkey)),
                Some(h) => {
                    if let Some(why) = h.problem() {
                        return Some(format!("Keymap \"{}\": {why}.", k.name));
                    }
                    if seen.contains(&h.text()) {
                        return Some(format!("Keymap \"{}\": {} is used by another keymap.", k.name, h.text()));
                    }
                    seen.push(h.text());
                }
            }
        }
        None
    }

    fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("tradedeck").join("config.json"))
    }

    pub fn load_exists() -> bool {
        Self::path().map(|p| p.exists()).unwrap_or(false)
    }

    pub fn load() -> Self {
        let mut cfg: Self = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if !cfg.keymaps_seeded {
            cfg.add_default_keymaps();
            cfg.keymaps_seeded = true;
        }
        cfg
    }

    /// Adds the built-in hotkeys that are not there yet (same hotkey already taken, or same name, means
    /// it is left alone). Returns how many were added.
    pub fn add_default_keymaps(&mut self) -> usize {
        let mut added = 0;
        for k in crate::keymap::default_keymaps(self.orders.offset) {
            if self.keymaps.iter().any(|e| e.hotkey == k.hotkey || e.name == k.name) {
                continue;
            }
            self.keymaps.push(k);
            added += 1;
        }
        added
    }

    pub fn save(&self) -> Result<PathBuf, String> {
        let path = Self::path().ok_or("no config directory on this system")?;
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, json).map_err(|e| e.to_string())?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_paper_and_valid() {
        let c = Config::default();
        assert!(c.is_paper_port());
        assert!(c.problem().is_none());
        assert_eq!(c.address(), "127.0.0.1:7497");
    }

    #[test]
    fn live_port_is_refused_in_paper_only_mode() {
        let mut c = Config::default();
        c.port = 7496;
        assert!(c.problem().is_some());
        c.paper_only = false;
        assert!(c.problem().is_none());
    }

    #[test]
    fn json_roundtrip_and_missing_fields() {
        let c: Config = serde_json::from_str(r#"{"port": 4002}"#).unwrap();
        assert_eq!(c.port, 4002);
        assert_eq!(c.host, "127.0.0.1");
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&s).unwrap(), c);
    }
}
