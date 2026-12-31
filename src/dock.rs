//! Dockable workspace: every panel is a tab that can be dragged next to, above or below any other, and
//! the arrangements are saved by name so several layouts can be tried and switched between.

use egui_dock::{DockState, NodeIndex};
use serde::{Deserialize, Serialize};

/// A panel of the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tab {
    Scanner,
    /// Chart slot 0..=3 (the timeframe of each slot is picked in the chart's own header).
    Chart(u8),
    Depth,
    Order,
    Tape,
    /// Trades / summary / log.
    Orders,
    /// Open positions and the orders working on them.
    Positions,
}

impl Tab {
    pub const ALL: [Tab; 10] = [Tab::Scanner, Tab::Chart(0), Tab::Chart(1), Tab::Chart(2), Tab::Chart(3), Tab::Depth, Tab::Order, Tab::Tape, Tab::Orders, Tab::Positions];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Scanner => "Scanner",
            Tab::Chart(0) => "Chart A",
            Tab::Chart(1) => "Chart B",
            Tab::Chart(2) => "Chart C",
            Tab::Chart(_) => "Chart D",
            Tab::Depth => "Depth",
            Tab::Order => "Order",
            Tab::Tape => "Time & sales",
            Tab::Orders => "Trades",
            Tab::Positions => "Open positions",
        }
    }
}

/// The arrangement Tradedeck starts with: scanner on the left, three charts on top, the fourth chart with
/// depth, order ticket and tape below, and the orders panel along the bottom.
pub fn default_state() -> DockState<Tab> {
    let mut ds = DockState::new(vec![Tab::Chart(0)]);
    let t = ds.main_surface_mut();
    let [main, _scan] = t.split_left(NodeIndex::root(), 0.22, vec![Tab::Scanner]);
    let [main, orders] = t.split_below(main, 0.82, vec![Tab::Orders]);
    let [_positions, _orders] = t.split_left(orders, 0.5, vec![Tab::Positions]);
    let [top, mid] = t.split_below(main, 0.36, vec![Tab::Chart(3)]);
    let [_a, b] = t.split_right(top, 0.48, vec![Tab::Chart(1)]);
    let [_b, _c] = t.split_right(b, 0.5, vec![Tab::Chart(2)]);
    let [_d, rest] = t.split_right(mid, 0.48, vec![Tab::Depth]);
    let [depth, _tape] = t.split_right(rest, 0.73, vec![Tab::Tape]);
    let [_depth, _order] = t.split_below(depth, 0.62, vec![Tab::Order]);
    ds
}

pub const DEFAULT_NAME: &str = "Default";

/// A named arrangement.
#[derive(Clone, Serialize, Deserialize)]
pub struct Named {
    pub name: String,
    pub state: DockState<Tab>,
}

/// All saved arrangements and which one is in use. Edits to the arrangement in use are saved into it.
#[derive(Serialize, Deserialize)]
pub struct Layouts {
    pub current: String,
    pub list: Vec<Named>,
    /// Show the title bar of panels that stand alone (off: only a thin strip to drag them by).
    #[serde(default)]
    pub show_titles: bool,
    #[serde(skip)]
    last_saved: String,
}

impl Layouts {
    pub fn new() -> Self {
        Self { current: DEFAULT_NAME.into(), list: vec![Named { name: DEFAULT_NAME.into(), state: default_state() }], show_titles: false, last_saved: String::new() }
    }

    fn path() -> Option<std::path::PathBuf> {
        crate::ecchart::store_dir().map(|d| d.join("dock-layouts.json"))
    }

    pub fn load() -> Self {
        let mut l = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<Layouts>(&s).ok())
            .filter(|l| !l.list.is_empty())
            .unwrap_or_else(Self::new);
        l.repair();
        l.last_saved = l.json();
        l
    }

    /// Makes sure the saved arrangements are usable: the one in use exists and no panel is missing.
    fn repair(&mut self) {
        if !self.list.iter().any(|n| n.name == self.current) {
            self.current = self.list[0].name.clone();
        }
        for n in &mut self.list {
            let present: Vec<Tab> = n.state.iter_all_tabs().map(|(_, t)| *t).collect();
            for t in Tab::ALL {
                if present.contains(&t) {
                    continue;
                }
                // The open positions window goes to the left of the trades panel; anything else joins the first panel.
                let beside = (t == Tab::Positions).then(|| n.state.find_tab(&Tab::Orders)).flatten();
                match beside {
                    Some(path) if path.surface == egui_dock::SurfaceIndex::main() => {
                        n.state.main_surface_mut().split_left(path.node, 0.5, vec![t]);
                    }
                    _ => n.state.push_to_first_leaf(t),
                }
            }
        }
    }

    /// The layouts as JSON with every screen rectangle zeroed: they are recomputed on the first frame, an
    /// unshown one holds infinities that JSON writes as null (which would not load again), and resizing
    /// the window must not count as a layout change.
    fn json(&self) -> String {
        fn zero_rects(v: &mut serde_json::Value) {
            match v {
                serde_json::Value::Object(m) => {
                    if m.len() == 2 && m.contains_key("min") && m.contains_key("max") {
                        *v = serde_json::json!({"min": {"x": 0.0, "y": 0.0}, "max": {"x": 0.0, "y": 0.0}});
                    } else {
                        m.values_mut().for_each(zero_rects);
                    }
                }
                serde_json::Value::Array(a) => a.iter_mut().for_each(zero_rects),
                _ => {}
            }
        }
        match serde_json::to_value(self) {
            Ok(mut v) => {
                zero_rects(&mut v);
                v.to_string()
            }
            Err(_) => String::new(),
        }
    }

    /// Writes the layouts when something changed.
    pub fn save_if_changed(&mut self) {
        let j = self.json();
        if j != self.last_saved {
            crate::ecchart::write_file(Self::path(), &j);
            self.last_saved = j;
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.list.iter().map(|n| n.name.clone()).collect()
    }

    fn index(&self, name: &str) -> Option<usize> {
        self.list.iter().position(|n| n.name == name)
    }

    /// Takes the arrangement in use out so it can be shown while the app is borrowed mutably; give it back with `put`.
    pub fn take(&mut self) -> DockState<Tab> {
        std::mem::replace(self.state_mut(), DockState::new(Vec::new()))
    }

    /// A panel on its own has no tab bar to show unless titles are on; panels stacked as tabs always do.
    pub fn apply_title_mode(&self, ds: &mut DockState<Tab>) {
        for (_, node) in ds.iter_all_nodes_mut() {
            if let egui_dock::Node::Leaf(leaf) = node {
                leaf.tab_bar_hidden = !self.show_titles && leaf.tabs.len() == 1;
            }
        }
    }

    pub fn put(&mut self, s: DockState<Tab>) {
        *self.state_mut() = s;
    }

    /// The arrangement in use.
    pub fn state_mut(&mut self) -> &mut DockState<Tab> {
        let i = self.index(&self.current).unwrap_or(0);
        &mut self.list[i].state
    }

    pub fn select(&mut self, name: &str) {
        if self.index(name).is_some() {
            self.current = name.to_string();
        }
    }

    /// Saves a copy of the arrangement in use under `name` and switches to it (an existing one of that name is replaced).
    pub fn save_as(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let state = self.state_mut().clone();
        match self.index(name) {
            Some(i) => self.list[i].state = state,
            None => self.list.push(Named { name: name.to_string(), state }),
        }
        self.current = name.to_string();
    }

    /// Puts the arrangement in use back to the built-in one.
    pub fn reset_current(&mut self) {
        *self.state_mut() = default_state();
    }

    /// Deletes the arrangement in use (the last one cannot be deleted).
    pub fn delete_current(&mut self) {
        if self.list.len() > 1 {
            if let Some(i) = self.index(&self.current) {
                self.list.remove(i);
                self.current = self.list[0].name.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_every_panel_once() {
        let ds = default_state();
        let tabs: Vec<Tab> = ds.iter_all_tabs().map(|(_, t)| *t).collect();
        assert_eq!(tabs.len(), Tab::ALL.len());
        for t in Tab::ALL {
            assert_eq!(tabs.iter().filter(|x| **x == t).count(), 1, "{t:?}");
        }
    }

    #[test]
    fn round_trips_and_repairs() {
        let mut l = Layouts::new();
        l.save_as("Scalp");
        let mut back: Layouts = serde_json::from_str(&l.json()).unwrap();
        assert_eq!(back.names(), vec!["Default", "Scalp"]);
        // a panel missing from a saved layout is added back
        let s = back.state_mut();
        let path = s.iter_all_tabs().find(|(_, t)| **t == Tab::Tape).map(|(p, _)| p).unwrap();
        s.remove_tab(path);
        back.repair();
        assert!(back.state_mut().iter_all_tabs().any(|(_, t)| *t == Tab::Tape));
        back.delete_current();
        assert_eq!(back.names(), vec!["Default"]);
        back.delete_current();
        assert_eq!(back.names().len(), 1);
    }
}
