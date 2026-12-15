//! Resolves a parsed Zed theme into the named colour roles Xorp paints with.
//!
//! A Zed key is the theme's own value, or else the base theme's (Xorp Dark or
//! Xorp Light, by appearance). An `xorp.*` key is the theme's own value, or
//! else the first hit in its fallback chain, or else the base's. A chain
//! reads only the theme's own keys, never base-filled ones; a step naming
//! another `xorp.*` key uses that key's resolved value.

use std::sync::{Arc, LazyLock};

use gpui::{Hsla, SharedString};
use serde::Deserialize;

use super::schema::{ThemeContent, ThemeFamilyContent, parse_family};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: SharedString,
    pub appearance: Appearance,
    pub colors: ThemeColors,
}

/// `status.X`, `status.X.background` and `status.X.border`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusColor {
    pub color: Hsla,
    pub background: Hsla,
    pub border: Hsla,
}

/// One field per role, named after its key with `.` replaced by `_`.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeColors {
    pub background: Hsla,
    pub surface_background: Hsla,
    /// Zed's main pane (the editor). Xorp's centre pages play that role.
    pub editor_background: Hsla,
    pub elevated_surface_background: Hsla,

    pub border: Hsla,
    pub border_variant: Hsla,
    pub border_focused: Hsla,
    pub border_selected: Hsla,
    pub border_disabled: Hsla,

    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_placeholder: Hsla,
    pub text_disabled: Hsla,
    pub text_accent: Hsla,

    pub icon: Hsla,
    pub icon_muted: Hsla,
    pub icon_accent: Hsla,

    pub element_background: Hsla,
    pub element_hover: Hsla,
    pub element_active: Hsla,
    pub element_selected: Hsla,
    pub element_disabled: Hsla,

    pub ghost_element_background: Hsla,
    pub ghost_element_hover: Hsla,
    pub ghost_element_active: Hsla,
    pub ghost_element_selected: Hsla,

    pub panel_background: Hsla,
    pub panel_focused_border: Hsla,
    /// The sidebar's nesting lines.
    pub panel_indent_guide: Hsla,

    pub tab_bar_background: Hsla,
    pub tab_active_background: Hsla,
    pub tab_inactive_background: Hsla,

    pub status_bar_background: Hsla,
    pub title_bar_background: Hsla,
    pub title_bar_inactive_background: Hsla,
    pub toolbar_background: Hsla,

    pub scrollbar_thumb_background: Hsla,
    pub scrollbar_thumb_hover_background: Hsla,
    pub scrollbar_track_background: Hsla,

    pub terminal_background: Hsla,
    pub terminal_foreground: Hsla,
    /// Black, red, green, yellow, blue, magenta, cyan, white, then the
    /// bright eight.
    pub terminal_ansi: [Hsla; 16],

    pub error: StatusColor,
    pub warning: StatusColor,
    pub success: StatusColor,
    pub info: StatusColor,
    pub hint: StatusColor,

    // Xorp's own keys (`xorp.*`).
    pub chart_series: [Hsla; 4],
    pub chart_band: Hsla,
    pub chart_grid: Hsla,
    pub chart_axis: Hsla,
    pub chart_limit: Hsla,
    pub chart_crosshair: Hsla,
    pub chart_readout_background: Hsla,
    pub meter_track: Hsla,
    pub meter_fill: Hsla,
    pub meter_warning: Hsla,
    pub status_online: Hsla,
    pub status_offline: Hsla,
    /// A guest in a state other than running, stopped or paused.
    pub status_other: Hsla,
    /// A solid, neutral button's fill.
    pub button_background: Hsla,
    pub terminal_cursor: Hsla,
    pub terminal_selection: Hsla,
}

const ANSI_NAMES: [&str; 16] = [
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "bright_black",
    "bright_red",
    "bright_green",
    "bright_yellow",
    "bright_blue",
    "bright_magenta",
    "bright_cyan",
    "bright_white",
];

/// The ANSI colour each chart series falls back to, after its accent.
const SERIES_ANSI: [&str; 4] = ["blue", "magenta", "cyan", "green"];

pub fn resolve(content: &ThemeContent, base: &Theme) -> Theme {
    let style = &content.style;
    let b = &base.colors;
    // The theme's own value of a key, if it set one.
    let own = |key: &str| style.get(key);
    // A Zed key: the theme's own value, else the base's.
    let zed = |key: &str, base: Hsla| own(key).unwrap_or(base);
    // An `xorp.*` key: its own value, else the first hit in `chain`, else the
    // base's.
    let xorp = |key: &str, chain: &[Option<Hsla>], base: Hsla| {
        own(&format!("xorp.{key}"))
            .or_else(|| chain.iter().flatten().next().copied())
            .unwrap_or(base)
    };
    let at = |c: Option<Hsla>, factor: f32| c.map(|c| c.opacity(factor));
    let status = |name: &str, base: StatusColor| StatusColor {
        color: zed(&format!("status.{name}"), base.color),
        background: zed(&format!("status.{name}.background"), base.background),
        border: zed(&format!("status.{name}.border"), base.border),
    };
    let ansi = |name: &str| own(&format!("terminal.ansi.{name}"));
    let player = style.players.first().copied().unwrap_or_default();

    let chart_series: [Hsla; 4] = std::array::from_fn(|i| {
        let accent = style.accents.get(i).copied().flatten();
        xorp(
            &format!("chart.series.{i}"),
            &[accent, ansi(SERIES_ANSI[i])],
            b.chart_series[i],
        )
    });

    let title_bar_background = zed("title_bar.background", b.title_bar_background);
    let border_variant = zed("border.variant", b.border_variant);

    Theme {
        name: content.name.clone().into(),
        appearance: content.appearance,
        colors: ThemeColors {
            background: zed("background", b.background),
            surface_background: zed("surface.background", b.surface_background),
            editor_background: zed("editor.background", b.editor_background),
            elevated_surface_background: zed(
                "elevated_surface.background",
                b.elevated_surface_background,
            ),

            border: zed("border", b.border),
            border_variant,
            border_focused: zed("border.focused", b.border_focused),
            border_selected: zed("border.selected", b.border_selected),
            border_disabled: zed("border.disabled", b.border_disabled),

            text: zed("text", b.text),
            text_muted: zed("text.muted", b.text_muted),
            text_placeholder: zed("text.placeholder", b.text_placeholder),
            text_disabled: zed("text.disabled", b.text_disabled),
            text_accent: zed("text.accent", b.text_accent),

            icon: zed("icon", b.icon),
            icon_muted: zed("icon.muted", b.icon_muted),
            icon_accent: zed("icon.accent", b.icon_accent),

            element_background: zed("element.background", b.element_background),
            element_hover: zed("element.hover", b.element_hover),
            element_active: zed("element.active", b.element_active),
            element_selected: zed("element.selected", b.element_selected),
            element_disabled: zed("element.disabled", b.element_disabled),

            ghost_element_background: zed("ghost_element.background", b.ghost_element_background),
            ghost_element_hover: zed("ghost_element.hover", b.ghost_element_hover),
            ghost_element_active: zed("ghost_element.active", b.ghost_element_active),
            ghost_element_selected: zed("ghost_element.selected", b.ghost_element_selected),

            panel_background: zed("panel.background", b.panel_background),
            panel_focused_border: zed("panel.focused_border", b.panel_focused_border),
            panel_indent_guide: zed("panel.indent_guide", border_variant),

            tab_bar_background: zed("tab_bar.background", b.tab_bar_background),
            tab_active_background: zed("tab.active_background", b.tab_active_background),
            tab_inactive_background: zed("tab.inactive_background", b.tab_inactive_background),

            status_bar_background: zed("status_bar.background", b.status_bar_background),
            title_bar_background,
            title_bar_inactive_background: zed(
                "title_bar.inactive_background",
                title_bar_background,
            ),
            toolbar_background: zed("toolbar.background", b.toolbar_background),

            scrollbar_thumb_background: zed(
                "scrollbar.thumb.background",
                b.scrollbar_thumb_background,
            ),
            scrollbar_thumb_hover_background: zed(
                "scrollbar.thumb.hover_background",
                b.scrollbar_thumb_hover_background,
            ),
            scrollbar_track_background: zed(
                "scrollbar.track.background",
                b.scrollbar_track_background,
            ),

            terminal_background: zed("terminal.background", b.terminal_background),
            terminal_foreground: zed("terminal.foreground", b.terminal_foreground),
            terminal_ansi: std::array::from_fn(|i| {
                ansi(ANSI_NAMES[i]).unwrap_or(b.terminal_ansi[i])
            }),

            error: status("error", b.error),
            warning: status("warning", b.warning),
            success: status("success", b.success),
            info: status("info", b.info),
            hint: status("hint", b.hint),

            chart_series,
            chart_band: xorp(
                "chart.band",
                &[Some(chart_series[0].opacity(0.32))],
                b.chart_band,
            ),
            chart_grid: xorp(
                "chart.grid",
                &[at(own("border.variant"), 0.5)],
                b.chart_grid,
            ),
            chart_axis: xorp("chart.axis", &[own("text.muted")], b.chart_axis),
            chart_limit: xorp("chart.limit", &[own("text.muted")], b.chart_limit),
            chart_crosshair: xorp("chart.crosshair", &[own("border")], b.chart_crosshair),
            chart_readout_background: xorp(
                "chart.readout.background",
                &[own("elevated_surface.background")],
                b.chart_readout_background,
            ),
            meter_track: xorp("meter.track", &[own("element.background")], b.meter_track),
            meter_fill: xorp("meter.fill", &[Some(chart_series[0])], b.meter_fill),
            meter_warning: xorp("meter.warning", &[own("status.warning")], b.meter_warning),
            status_online: xorp(
                "status.online",
                &[own("status.success"), ansi("green")],
                b.status_online,
            ),
            status_offline: xorp("status.offline", &[own("text.muted")], b.status_offline),
            status_other: xorp("status.other", &[ansi("magenta")], b.status_other),
            button_background: xorp(
                "button.background",
                &[own("element.background")],
                b.button_background,
            ),
            terminal_cursor: xorp(
                "terminal.cursor",
                &[player.cursor, own("text.accent")],
                b.terminal_cursor,
            ),
            terminal_selection: xorp(
                "terminal.selection",
                &[player.selection, own("element.selected")],
                b.terminal_selection,
            ),
        },
    }
}

const XORP_DARK_JSON: &str = include_str!("../../assets/themes/xorp-dark.json");
const XORP_LIGHT_JSON: &str = include_str!("../../assets/themes/xorp-light.json");

/// The one theme in an embedded family file.
fn builtin_content(json: &str) -> ThemeContent {
    parse_family(json)
        .expect("built-in theme parses")
        .themes
        .into_iter()
        .next()
        .expect("built-in family holds a theme")
}

/// A theme with every role set to `c`. The built-ins resolve against it;
/// they set every key, so none of it shows.
fn placeholder(c: Hsla) -> Theme {
    let status = StatusColor {
        color: c,
        background: c,
        border: c,
    };
    Theme {
        name: SharedString::default(),
        appearance: Appearance::Dark,
        colors: ThemeColors {
            background: c,
            surface_background: c,
            editor_background: c,
            elevated_surface_background: c,
            border: c,
            border_variant: c,
            border_focused: c,
            border_selected: c,
            border_disabled: c,
            text: c,
            text_muted: c,
            text_placeholder: c,
            text_disabled: c,
            text_accent: c,
            icon: c,
            icon_muted: c,
            icon_accent: c,
            element_background: c,
            element_hover: c,
            element_active: c,
            element_selected: c,
            element_disabled: c,
            ghost_element_background: c,
            ghost_element_hover: c,
            ghost_element_active: c,
            ghost_element_selected: c,
            panel_background: c,
            panel_focused_border: c,
            panel_indent_guide: c,
            tab_bar_background: c,
            tab_active_background: c,
            tab_inactive_background: c,
            status_bar_background: c,
            title_bar_background: c,
            title_bar_inactive_background: c,
            toolbar_background: c,
            scrollbar_thumb_background: c,
            scrollbar_thumb_hover_background: c,
            scrollbar_track_background: c,
            terminal_background: c,
            terminal_foreground: c,
            terminal_ansi: [c; 16],
            error: status,
            warning: status,
            success: status,
            info: status,
            hint: status,
            chart_series: [c; 4],
            chart_band: c,
            chart_grid: c,
            chart_axis: c,
            chart_limit: c,
            chart_crosshair: c,
            chart_readout_background: c,
            meter_track: c,
            meter_fill: c,
            meter_warning: c,
            status_online: c,
            status_offline: c,
            status_other: c,
            button_background: c,
            terminal_cursor: c,
            terminal_selection: c,
        },
    }
}

fn load_builtin(json: &str) -> Arc<Theme> {
    Arc::new(resolve(&builtin_content(json), &placeholder(gpui::black())))
}

pub fn xorp_dark() -> Arc<Theme> {
    static THEME: LazyLock<Arc<Theme>> = LazyLock::new(|| load_builtin(XORP_DARK_JSON));
    THEME.clone()
}

pub fn xorp_light() -> Arc<Theme> {
    static THEME: LazyLock<Arc<Theme>> = LazyLock::new(|| load_builtin(XORP_LIGHT_JSON));
    THEME.clone()
}

/// Both built-ins as one family, for the catalog.
pub fn builtin_family() -> ThemeFamilyContent {
    ThemeFamilyContent {
        name: "Xorp".into(),
        author: Some("Xorp".into()),
        themes: vec![
            builtin_content(XORP_DARK_JSON),
            builtin_content(XORP_LIGHT_JSON),
        ],
    }
}

/// The built-in that fills the keys a theme of `appearance` leaves out.
pub fn base_for(appearance: Appearance) -> Arc<Theme> {
    match appearance {
        Appearance::Dark => xorp_dark(),
        Appearance::Light => xorp_light(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::theme::schema::parse_family;
    use gpui::Rgba;

    // Literal copies of the terminal and chart colours as hard-coded before
    // M8: `0xRRGGBB`, with an opacity where one was applied.
    pub(crate) const TERMINAL_BACKGROUND: u32 = 0x282c34;
    pub(crate) const TERMINAL_FOREGROUND: u32 = 0xabb2bf;
    pub(crate) const TERMINAL_CURSOR: u32 = 0x528bff;
    pub(crate) const TERMINAL_SELECTION: u32 = 0x3e4451;
    pub(crate) const TERMINAL_ANSI: [u32; 16] = [
        0x3f4451, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd7dae0, 0x5c6370,
        0xea858b, 0xaad581, 0xffd885, 0x85c1ff, 0xd398eb, 0x6ed5de, 0xfafafa,
    ];
    pub(crate) const CHART_SERIES: [u32; 4] = [0x61afef, 0xc678dd, 0x56b6c2, 0x98c379];
    pub(crate) const CHART_BAND: (u32, f32) = (0xa8d2f7, 0.32);
    pub(crate) const CHART_GRID: (u32, f32) = (0xabb2bf, 0.07);
    pub(crate) const CHART_AXIS: u32 = 0x7f848e;
    pub(crate) const CHART_LIMIT: u32 = 0x7f848e;
    pub(crate) const CHART_FOREGROUND: u32 = 0xabb2bf;
    pub(crate) const CHART_CROSSHAIR: (u32, f32) = (0xabb2bf, 0.28);
    pub(crate) const CHART_READOUT_BACKGROUND: (u32, f32) = (0x21252b, 0.96);

    fn content(appearance: &str, style: &str) -> ThemeContent {
        let json = format!(
            r#"{{"name": "F", "themes": [
                {{"name": "T", "appearance": "{appearance}", "style": {style}}}
            ]}}"#
        );
        parse_family(&json).expect("family parses").themes.remove(0)
    }

    fn rgba(c: Hsla) -> [f32; 4] {
        let c = c.to_rgb();
        [c.r, c.g, c.b, c.a]
    }

    #[track_caller]
    pub(crate) fn assert_close(actual: Hsla, expected: Hsla) {
        let (a, e) = (rgba(actual), rgba(expected));
        assert!(
            a.iter()
                .zip(e)
                .all(|(x, y)| (x - y).abs() <= 1. / 255. + 1e-4),
            "{a:?} != {e:?}"
        );
    }

    /// `0xRRGGBB` at alpha `a`, as today's theme code builds its colours.
    pub(crate) fn lit(rgb: u32, a: f32) -> Hsla {
        let c: Hsla = Rgba {
            r: ((rgb >> 16) & 0xff) as f32 / 255.,
            g: ((rgb >> 8) & 0xff) as f32 / 255.,
            b: (rgb & 0xff) as f32 / 255.,
            a: 1.,
        }
        .into();
        c.opacity(a)
    }

    #[test]
    fn sparse_theme_fills_from_base() {
        let base = xorp_dark();
        let t = resolve(
            &content("dark", r##"{"background": "#000000", "text": "#ffffff"}"##),
            &base,
        );
        let (c, b) = (&t.colors, &base.colors);
        assert_close(c.background, lit(0x000000, 1.));
        assert_close(c.text, lit(0xffffff, 1.));
        assert_eq!(c.border, b.border);
        assert_eq!(c.text_muted, b.text_muted);
        assert_eq!(c.terminal_ansi, b.terminal_ansi);
        assert_eq!(c.error, b.error);
        // No accents or ANSI of its own: the series come from the base.
        assert_eq!(c.chart_series, b.chart_series);
        // `band` and `meter.fill` chain to the resolved series 0.
        assert_close(c.chart_band, b.chart_series[0].opacity(0.32));
        assert_eq!(c.meter_fill, c.chart_series[0]);
        // Every other chain names Zed keys this theme doesn't set.
        assert_eq!(c.chart_grid, b.chart_grid);
        assert_eq!(c.chart_axis, b.chart_axis);
        assert_eq!(c.chart_limit, b.chart_limit);
        assert_eq!(c.chart_crosshair, b.chart_crosshair);
        assert_eq!(c.chart_readout_background, b.chart_readout_background);
        assert_eq!(c.meter_track, b.meter_track);
        assert_eq!(c.meter_warning, b.meter_warning);
        assert_eq!(c.status_online, b.status_online);
        assert_eq!(c.status_offline, b.status_offline);
        assert_eq!(c.status_other, b.status_other);
        assert_eq!(c.button_background, b.button_background);
        assert_eq!(c.terminal_cursor, b.terminal_cursor);
        assert_eq!(c.terminal_selection, b.terminal_selection);
        assert_eq!(t.appearance, Appearance::Dark);
        assert_eq!(t.name.as_ref(), "T");
    }

    #[test]
    fn light_theme_fills_from_light_base() {
        let c = content("light", r##"{"background": "#ffffff"}"##);
        let t = resolve(&c, &base_for(c.appearance));
        assert_eq!(t.colors.border, xorp_light().colors.border);
        assert_ne!(t.colors.border, xorp_dark().colors.border);
    }

    #[test]
    fn chart_series_prefer_accents() {
        let t = resolve(
            &content(
                "dark",
                r##"{"accents": ["#ff0000"], "terminal.ansi.magenta": "#00ff00"}"##,
            ),
            &xorp_dark(),
        );
        assert_close(t.colors.chart_series[0], lit(0xff0000, 1.));
        assert_close(t.colors.chart_series[1], lit(0x00ff00, 1.));
    }

    #[test]
    fn chain_uses_own_keys_not_base() {
        // A base whose series 0 differs from its own ANSI blue, so a chain
        // that fell through to the base's blue would show.
        let base = resolve(
            &content(
                "dark",
                r##"{"xorp.chart.series.0": "#aa0000", "terminal.ansi.blue": "#0000aa"}"##,
            ),
            &xorp_dark(),
        );
        assert_close(base.colors.chart_series[0], lit(0xaa0000, 1.));
        assert_close(base.colors.terminal_ansi[4], lit(0x0000aa, 1.));

        // No accents, no blue of its own: the base's series 0.
        let t = resolve(&content("dark", "{}"), &base);
        assert_eq!(t.colors.chart_series[0], base.colors.chart_series[0]);
        // Its own blue only: that blue.
        let t = resolve(
            &content("dark", r##"{"terminal.ansi.blue": "#00aa00"}"##),
            &base,
        );
        assert_close(t.colors.chart_series[0], lit(0x00aa00, 1.));
    }

    #[test]
    fn band_derives_from_resolved_series() {
        let t = resolve(
            &content("dark", r##"{"accents": ["#ff0000ff"]}"##),
            &xorp_dark(),
        );
        assert_close(t.colors.chart_band, lit(0xff0000, 0.32));
    }

    #[test]
    fn cursor_from_players_then_accent() {
        let t = resolve(
            &content(
                "dark",
                r##"{"text.accent": "#0000ff", "players": [{"cursor": "#00ff00"}]}"##,
            ),
            &xorp_dark(),
        );
        assert_close(t.colors.terminal_cursor, lit(0x00ff00, 1.));
        let t = resolve(
            &content("dark", r##"{"text.accent": "#0000ff"}"##),
            &xorp_dark(),
        );
        assert_close(t.colors.terminal_cursor, lit(0x0000ff, 1.));
    }

    #[test]
    fn status_other_chains_to_magenta() {
        let t = resolve(
            &content("dark", r##"{"terminal.ansi.magenta": "#00ff00"}"##),
            &xorp_dark(),
        );
        assert_close(t.colors.status_other, lit(0x00ff00, 1.));
        let t = resolve(
            &content(
                "dark",
                r##"{"terminal.ansi.magenta": "#00ff00", "xorp.status.other": "#0000ff"}"##,
            ),
            &xorp_dark(),
        );
        assert_close(t.colors.status_other, lit(0x0000ff, 1.));
        let base = xorp_dark();
        let t = resolve(&content("dark", "{}"), &base);
        assert_eq!(t.colors.status_other, base.colors.status_other);
        // Today's sidebar dot for a guest in another state: ANSI magenta.
        assert_close(base.colors.status_other, lit(TERMINAL_ANSI[5], 1.));
    }

    #[test]
    fn inactive_title_bar_falls_back_to_title_bar() {
        let t = resolve(
            &content("dark", r##"{"title_bar.background": "#112233"}"##),
            &xorp_dark(),
        );
        assert_eq!(
            t.colors.title_bar_inactive_background,
            t.colors.title_bar_background
        );
        let t = resolve(
            &content(
                "dark",
                r##"{"title_bar.background": "#112233", "title_bar.inactive_background": "#445566"}"##,
            ),
            &xorp_dark(),
        );
        assert_ne!(
            t.colors.title_bar_inactive_background,
            t.colors.title_bar_background
        );
        assert_close(t.colors.title_bar_inactive_background, lit(0x445566, 1.));
    }

    /// The bundled themes' nesting lines stand out from the panel.
    #[test]
    fn bundled_indent_guides_are_visible() {
        for theme in [xorp_dark(), xorp_light()] {
            let c = &theme.colors;
            let line = c.panel_background.blend(c.panel_indent_guide);
            assert!(
                (line.l - c.panel_background.l).abs() >= 0.06,
                "{}: {line:?} on {:?}",
                theme.name,
                c.panel_background
            );
        }
    }

    #[test]
    fn indent_guide_falls_back_to_border_variant() {
        let t = resolve(
            &content("dark", r##"{"border.variant": "#112233"}"##),
            &xorp_dark(),
        );
        assert_eq!(t.colors.panel_indent_guide, t.colors.border_variant);
        let t = resolve(
            &content(
                "dark",
                r##"{"border.variant": "#112233", "panel.indent_guide": "#445566"}"##,
            ),
            &xorp_dark(),
        );
        assert_close(t.colors.panel_indent_guide, lit(0x445566, 1.));
    }

    #[test]
    fn button_background_chains_to_element_background() {
        let t = resolve(
            &content(
                "dark",
                r##"{"element.background": "#00ff00", "xorp.button.background": "#0000ff"}"##,
            ),
            &xorp_dark(),
        );
        assert_close(t.colors.button_background, lit(0x0000ff, 1.));
        let t = resolve(
            &content("dark", r##"{"element.background": "#00ff00"}"##),
            &xorp_dark(),
        );
        assert_close(t.colors.button_background, lit(0x00ff00, 1.));
        let base = xorp_dark();
        let t = resolve(&content("dark", "{}"), &base);
        assert_eq!(t.colors.button_background, base.colors.button_background);
        // Today's solid dialog-button fill: the terminal selection colour.
        assert_close(base.colors.button_background, lit(TERMINAL_SELECTION, 1.));
    }

    #[test]
    fn explicit_xorp_key_wins() {
        let t = resolve(
            &content(
                "dark",
                r##"{"accents": ["#ff0000"], "xorp.chart.series.0": "#00ff00",
                    "players": [{"cursor": "#ff0000"}], "xorp.terminal.cursor": "#0000ff",
                    "xorp.chart.band": "#123456"}"##,
            ),
            &xorp_dark(),
        );
        assert_close(t.colors.chart_series[0], lit(0x00ff00, 1.));
        assert_close(t.colors.terminal_cursor, lit(0x0000ff, 1.));
        assert_close(t.colors.chart_band, lit(0x123456, 1.));
        assert_close(t.colors.meter_fill, lit(0x00ff00, 1.));
    }

    #[test]
    fn builtins_set_every_key() {
        // Resolved against two different bases, a theme that sets every key
        // comes out the same.
        for theme in builtin_family().themes {
            let a = resolve(&theme, &placeholder(gpui::black()));
            let b = resolve(&theme, &placeholder(gpui::white()));
            assert_eq!(a.colors, b.colors, "{} leaves keys unset", theme.name);
        }
    }

    #[test]
    fn builtin_family_holds_both() {
        let f = builtin_family();
        let names: Vec<_> = f.themes.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Xorp Dark", "Xorp Light"]);
        assert_eq!(xorp_dark().appearance, Appearance::Dark);
        assert_eq!(xorp_light().appearance, Appearance::Light);
        assert_eq!(base_for(Appearance::Light).name.as_ref(), "Xorp Light");
        assert_eq!(base_for(Appearance::Dark).name.as_ref(), "Xorp Dark");
    }

    #[test]
    fn xorp_dark_matches_today() {
        let c = &xorp_dark().colors;
        assert_close(c.terminal_background, lit(TERMINAL_BACKGROUND, 1.));
        assert_close(c.terminal_foreground, lit(TERMINAL_FOREGROUND, 1.));
        assert_close(c.terminal_cursor, lit(TERMINAL_CURSOR, 1.));
        assert_close(c.terminal_selection, lit(TERMINAL_SELECTION, 1.));
        for (actual, rgb) in c.terminal_ansi.iter().zip(TERMINAL_ANSI) {
            assert_close(*actual, lit(rgb, 1.));
        }
        for (actual, rgb) in c.chart_series.iter().zip(CHART_SERIES) {
            assert_close(*actual, lit(rgb, 1.));
        }
        assert_close(c.chart_band, lit(CHART_BAND.0, CHART_BAND.1));
        assert_close(c.chart_grid, lit(CHART_GRID.0, CHART_GRID.1));
        assert_close(c.chart_axis, lit(CHART_AXIS, 1.));
        assert_close(c.chart_limit, lit(CHART_LIMIT, 1.));
        assert_close(c.chart_crosshair, lit(CHART_CROSSHAIR.0, CHART_CROSSHAIR.1));
        assert_close(
            c.chart_readout_background,
            lit(CHART_READOUT_BACKGROUND.0, CHART_READOUT_BACKGROUND.1),
        );
    }

    /// WCAG 2 relative luminance of an opaque colour.
    fn luminance(c: Hsla) -> f32 {
        let c = c.to_rgb();
        let lin = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn xorp_light_is_readable() {
        let c = &xorp_light().colors;
        assert!(contrast(c.text, c.background) >= 4.5);
        assert!(contrast(c.terminal_foreground, c.background) >= 4.5);
        assert!(contrast(c.terminal_foreground, c.terminal_background) >= 4.5);
        assert!(contrast(c.terminal_selection, c.terminal_background) >= 3.0);
        // A button stands out from what it sits on.
        assert!(contrast(c.button_background, c.background) >= 1.2);
        assert!(contrast(c.button_background, c.surface_background) >= 1.2);
        for (i, a) in c.chart_series.iter().enumerate() {
            for b in &c.chart_series[i + 1..] {
                let gap = (a.h - b.h).abs() * 360.;
                let gap = gap.min(360. - gap);
                assert!(gap >= 30., "series hues {a:?} and {b:?} are {gap}° apart");
            }
        }
    }
}
