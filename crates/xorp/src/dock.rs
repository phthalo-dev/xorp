//! The dock layout: which panel sits in which dock, which is showing, and
//! the dock sizes. Pure data, GPUI-free.

use serde::{Deserialize, Serialize};

use crate::settings::{DockSettings, LayoutSettings};

/// A panel that can live in a dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelId {
    Resources,
    Terminal,
    Tasks,
}

impl PanelId {
    pub const ALL: [PanelId; 3] = [PanelId::Resources, PanelId::Terminal, PanelId::Tasks];

    /// The dock a panel belongs to until the user moves it.
    pub fn default_dock(self) -> DockSide {
        match self {
            PanelId::Resources => DockSide::Left,
            PanelId::Terminal | PanelId::Tasks => DockSide::Bottom,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockSide {
    Left,
    Right,
    Bottom,
}

impl DockSide {
    pub const ALL: [DockSide; 3] = [DockSide::Left, DockSide::Right, DockSide::Bottom];
}

/// The width of the left dock by default.
const LEFT_DEFAULT: f32 = crate::settings::SIDEBAR_WIDTH as f32;
const RIGHT_DEFAULT: f32 = 300.;
const SIDE_MIN: f32 = 160.;
const SIDE_MAX: f32 = 600.;
const BOTTOM_MIN: f32 = 120.;
/// The bottom dock's share of the window height when it has no saved size.
const BOTTOM_FRACTION: f32 = 0.4;
/// Room left for the centre when the bottom dock is as tall as it can be.
const BOTTOM_CENTRE_MIN: f32 = 120.;

#[derive(Clone, Debug, PartialEq)]
pub struct DockState {
    pub panels: Vec<PanelId>,
    pub active: Option<PanelId>,
    /// Logical pixels: the width of a side dock, the height of the bottom
    /// one. `None`: the default.
    pub size: Option<f32>,
    pub visible: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DockLayout {
    left: DockState,
    right: DockState,
    bottom: DockState,
    bottom_maximized: bool,
}

impl Default for DockLayout {
    fn default() -> Self {
        DockLayout::from_settings(&LayoutSettings::default())
    }
}

impl DockLayout {
    fn dock_mut(&mut self, side: DockSide) -> &mut DockState {
        match side {
            DockSide::Left => &mut self.left,
            DockSide::Right => &mut self.right,
            DockSide::Bottom => &mut self.bottom,
        }
    }

    pub fn dock(&self, side: DockSide) -> &DockState {
        match side {
            DockSide::Left => &self.left,
            DockSide::Right => &self.right,
            DockSide::Bottom => &self.bottom,
        }
    }

    pub fn dock_of(&self, panel: PanelId) -> DockSide {
        DockSide::ALL
            .into_iter()
            .find(|s| self.dock(*s).panels.contains(&panel))
            .unwrap_or_else(|| panel.default_dock())
    }

    /// Its dock is visible and it is the dock's active panel.
    pub fn is_shown(&self, panel: PanelId) -> bool {
        let d = self.dock(self.dock_of(panel));
        d.visible && d.active == Some(panel)
    }

    /// Show or hide a dock. An empty dock stays hidden. Hiding the bottom
    /// dock ends its maximize; a side dock toggled while the bottom dock is
    /// maximized ends it too, and is shown (it was not drawn).
    pub fn toggle(&mut self, side: DockSide) {
        let maximized = self.bottom_maximized;
        let d = self.dock_mut(side);
        if d.panels.is_empty() {
            return;
        }
        if side != DockSide::Bottom && maximized {
            d.visible = true;
            self.bottom_maximized = false;
            return;
        }
        d.visible = !d.visible;
        if side == DockSide::Bottom && !d.visible {
            self.bottom_maximized = false;
        }
    }

    /// Show the panel's dock and make the panel its active one. A panel
    /// outside the bottom dock ends its maximize (it would not be drawn).
    pub fn show_panel(&mut self, panel: PanelId) {
        let side = self.dock_of(panel);
        if side != DockSide::Bottom {
            self.bottom_maximized = false;
        }
        let d = self.dock_mut(side);
        d.visible = true;
        d.active = Some(panel);
    }

    /// Make the panel active within its dock; visibility is unchanged.
    pub fn activate(&mut self, panel: PanelId) {
        self.dock_mut(self.dock_of(panel)).active = Some(panel);
    }

    /// Append the panel to `to`, show it there and make it active. The dock
    /// it leaves activates a neighbour, or hides if it is now empty.
    pub fn move_panel(&mut self, panel: PanelId, to: DockSide) {
        let from = self.dock_of(panel);
        if from == to {
            return;
        }
        let src = self.dock_mut(from);
        if let Some(i) = src.panels.iter().position(|p| *p == panel) {
            src.panels.remove(i);
            if src.active == Some(panel) {
                src.active = src.panels.get(i).or_else(|| src.panels.last()).copied();
            }
        }
        if src.panels.is_empty() {
            src.active = None;
            src.visible = false;
        }
        // A side dock shown by the move must be drawn: the bottom dock
        // restores (or, emptied, is hidden).
        if (from == DockSide::Bottom && !self.bottom.visible) || to != DockSide::Bottom {
            self.bottom_maximized = false;
        }
        let dst = self.dock_mut(to);
        dst.panels.push(panel);
        dst.active = Some(panel);
        dst.visible = true;
    }

    /// Set a dock's size, clamped: 160 to 600 for the sides (the window
    /// height is ignored); for the bottom, at least 120 and at most the
    /// window height minus 120.
    pub fn set_size(&mut self, side: DockSide, size: f32, window_height: f32) {
        let clamped = clamp_size(side, size, window_height);
        self.dock_mut(side).size = Some(clamped);
    }

    pub fn size(&self, side: DockSide, window_height: f32) -> f32 {
        let default = match side {
            DockSide::Left => LEFT_DEFAULT,
            DockSide::Right => RIGHT_DEFAULT,
            DockSide::Bottom => window_height * BOTTOM_FRACTION,
        };
        clamp_size(side, self.dock(side).size.unwrap_or(default), window_height)
    }

    /// Maximize the bottom dock, showing it first if hidden; or restore it.
    /// Nothing happens while the bottom dock is empty.
    pub fn toggle_maximized(&mut self) {
        if self.bottom_maximized {
            self.bottom_maximized = false;
        } else if !self.bottom.panels.is_empty() {
            self.bottom.visible = true;
            self.bottom_maximized = true;
        }
    }

    /// Drop a maximize flag that has nothing to maximize.
    pub fn clear_maximized(&mut self) {
        self.bottom_maximized = false;
    }

    pub fn bottom_maximized(&self) -> bool {
        self.bottom_maximized
    }

    /// Build from saved settings, repairing them so that every panel is in
    /// exactly one dock: a duplicate is dropped (the first stays), a missing
    /// panel returns to its default dock, an `active` outside its dock is
    /// replaced and an empty dock is hidden.
    pub fn from_settings(s: &LayoutSettings) -> DockLayout {
        let mut seen = Vec::new();
        let mut build = |d: &DockSettings| {
            let mut panels = Vec::new();
            for p in &d.panels {
                if !seen.contains(p) {
                    seen.push(*p);
                    panels.push(*p);
                }
            }
            DockState {
                panels,
                active: d.active,
                size: d.size.map(|n| n as f32),
                visible: d.visible,
            }
        };
        let mut layout = DockLayout {
            left: build(&s.left),
            right: build(&s.right),
            bottom: build(&s.bottom),
            bottom_maximized: s.bottom_maximized,
        };
        for p in PanelId::ALL {
            if !seen.contains(&p) {
                layout.dock_mut(p.default_dock()).panels.push(p);
            }
        }
        for side in DockSide::ALL {
            let d = layout.dock_mut(side);
            if !d.active.is_some_and(|a| d.panels.contains(&a)) {
                d.active = d.panels.first().copied();
            }
            if d.panels.is_empty() {
                d.visible = false;
            }
        }
        // Maximized means a shown bottom dock.
        layout.bottom_maximized &= layout.bottom.visible;
        layout
    }

    /// The settings for saving. `selection` is not the layout's: the caller
    /// sets it.
    pub fn to_settings(&self) -> LayoutSettings {
        let dock = |d: &DockState| DockSettings {
            panels: d.panels.clone(),
            active: d.active,
            size: d.size.map(|f| f.round() as u32),
            visible: d.visible,
        };
        LayoutSettings {
            left: dock(&self.left),
            right: dock(&self.right),
            bottom: dock(&self.bottom),
            bottom_maximized: self.bottom_maximized,
            selection: None,
        }
    }
}

fn clamp_size(side: DockSide, size: f32, window_height: f32) -> f32 {
    match side {
        DockSide::Left | DockSide::Right => size.clamp(SIDE_MIN, SIDE_MAX),
        DockSide::Bottom => size.min(window_height - BOTTOM_CENTRE_MIN).max(BOTTOM_MIN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> DockLayout {
        DockLayout::default()
    }

    #[test]
    fn default_layout() {
        let l = base();
        assert_eq!(l.dock_of(PanelId::Resources), DockSide::Left);
        assert_eq!(l.dock_of(PanelId::Terminal), DockSide::Bottom);
        assert_eq!(l.dock_of(PanelId::Tasks), DockSide::Bottom);
        assert_eq!(l.dock(DockSide::Bottom).active, Some(PanelId::Terminal));
    }

    #[test]
    fn move_panel_appends_and_activates() {
        let mut l = base();
        l.move_panel(PanelId::Tasks, DockSide::Right);
        let r = l.dock(DockSide::Right);
        assert_eq!(r.panels, vec![PanelId::Tasks]);
        assert_eq!(r.active, Some(PanelId::Tasks));
        assert!(r.visible);
        assert_eq!(l.dock(DockSide::Bottom).active, Some(PanelId::Terminal));
    }

    #[test]
    fn moving_the_active_panel_activates_a_neighbour() {
        let mut l = base();
        l.move_panel(PanelId::Terminal, DockSide::Left);
        assert_eq!(l.dock(DockSide::Bottom).active, Some(PanelId::Tasks));
        assert_eq!(l.dock(DockSide::Left).active, Some(PanelId::Terminal));
    }

    #[test]
    fn emptied_dock_hides_and_toggle_is_noop() {
        let mut l = base();
        l.move_panel(PanelId::Resources, DockSide::Bottom);
        assert!(!l.dock(DockSide::Left).visible);
        l.toggle(DockSide::Left);
        assert!(!l.dock(DockSide::Left).visible);
    }

    #[test]
    fn show_panel_shows_dock() {
        let mut l = base();
        l.toggle(DockSide::Bottom);
        assert!(!l.dock(DockSide::Bottom).visible);
        l.show_panel(PanelId::Tasks);
        assert!(l.dock(DockSide::Bottom).visible);
        assert_eq!(l.dock(DockSide::Bottom).active, Some(PanelId::Tasks));
        assert!(l.is_shown(PanelId::Tasks));
        assert!(!l.is_shown(PanelId::Terminal));
    }

    #[test]
    fn sizes_clamp() {
        let mut l = base();
        l.set_size(DockSide::Left, 50., 800.);
        assert_eq!(l.size(DockSide::Left, 800.), 160.);
        l.set_size(DockSide::Left, 900., 800.);
        assert_eq!(l.size(DockSide::Left, 800.), 600.);
        l.set_size(DockSide::Bottom, 10., 1000.);
        assert_eq!(l.size(DockSide::Bottom, 1000.), 120.);
        l.set_size(DockSide::Bottom, 990., 1000.);
        assert_eq!(l.size(DockSide::Bottom, 1000.), 880.);
        let d = base();
        assert_eq!(d.size(DockSide::Bottom, 1000.), 400.);
        assert_eq!(d.size(DockSide::Left, 1000.), 260.);
        assert_eq!(d.size(DockSide::Right, 1000.), 300.);
    }

    #[test]
    fn from_settings_repairs() {
        let mut s = base().to_settings();
        s.left.panels = vec![PanelId::Terminal];
        s.left.active = Some(PanelId::Terminal);
        s.bottom.panels = vec![PanelId::Terminal];
        s.bottom.active = Some(PanelId::Tasks); // not in the dock
        s.right.panels.clear(); // Resources and Tasks are missing
        let l = DockLayout::from_settings(&s);
        for p in [PanelId::Resources, PanelId::Terminal, PanelId::Tasks] {
            let n = [DockSide::Left, DockSide::Right, DockSide::Bottom]
                .iter()
                .filter(|d| l.dock(**d).panels.contains(&p))
                .count();
            assert_eq!(n, 1, "{p:?}");
        }
        assert_eq!(l.dock_of(PanelId::Terminal), DockSide::Left);
        assert_eq!(l.dock_of(PanelId::Resources), DockSide::Left);
        assert_eq!(l.dock_of(PanelId::Tasks), DockSide::Bottom);
        for d in [DockSide::Left, DockSide::Right, DockSide::Bottom] {
            let dock = l.dock(d);
            match dock.active {
                Some(a) => assert!(dock.panels.contains(&a)),
                None => assert!(dock.panels.is_empty()),
            }
        }
    }

    #[test]
    fn settings_round_trip_and_maximize() {
        let mut l = base();
        l.move_panel(PanelId::Tasks, DockSide::Right);
        l.set_size(DockSide::Right, 333., 800.);
        l.toggle_maximized();
        assert!(l.bottom_maximized());
        let back = DockLayout::from_settings(&l.to_settings());
        assert_eq!(back, l);
    }

    #[test]
    fn maximize_shows_the_bottom_dock_and_hiding_it_clears_it() {
        let mut l = base();
        l.toggle(DockSide::Bottom);
        l.toggle_maximized();
        assert!(l.dock(DockSide::Bottom).visible && l.bottom_maximized());
        l.toggle(DockSide::Bottom);
        assert!(!l.bottom_maximized());
        l.toggle_maximized();
        l.toggle_maximized();
        assert!(!l.bottom_maximized());
    }

    #[test]
    fn maximize_does_nothing_with_an_empty_bottom_dock() {
        let mut l = base();
        l.move_panel(PanelId::Terminal, DockSide::Left);
        l.move_panel(PanelId::Tasks, DockSide::Left);
        l.toggle_maximized();
        assert!(!l.bottom_maximized());
        assert!(!l.dock(DockSide::Bottom).visible);
    }

    #[test]
    fn emptying_the_bottom_dock_or_showing_a_side_panel_clears_maximize() {
        let mut l = base();
        l.toggle_maximized();
        l.move_panel(PanelId::Tasks, DockSide::Right);
        assert!(!l.bottom_maximized(), "Tasks must be drawn on the right");
        l.toggle_maximized();
        l.move_panel(PanelId::Terminal, DockSide::Left);
        assert!(!l.bottom_maximized());

        let mut l = base();
        l.toggle_maximized();
        l.show_panel(PanelId::Resources);
        assert!(!l.bottom_maximized());

        let mut l = base();
        l.toggle_maximized();
        l.toggle(DockSide::Left);
        assert!(!l.bottom_maximized());
        assert!(l.dock(DockSide::Left).visible, "shown, not hidden");
    }

    #[test]
    fn a_saved_maximize_with_a_hidden_bottom_dock_is_repaired() {
        let mut s = LayoutSettings::default();
        s.bottom.visible = false;
        s.bottom_maximized = true;
        assert!(!DockLayout::from_settings(&s).bottom_maximized());
    }
}
