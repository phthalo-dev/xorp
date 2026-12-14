//! The one active theme, held as GPUI globals.
//!
//! [`ActiveTheme`] is what every view reads while drawing, through
//! [`ActiveThemeExt::theme`]. [`ThemeState`] is what it was resolved from:
//! the catalog, the setting, the system's appearance and any picker preview.
//! Changing any of them re-resolves, and a different result replaces the
//! global and redraws every window, cached views included.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use gpui::{App, Global, SharedString, WindowAppearance};

use super::registry::{Catalog, Fingerprint, LoadError, ThemeDirs, fingerprint, scan};
use super::resolve::{Appearance, Theme, base_for, resolve, xorp_dark};
use crate::settings::ThemeSetting;

/// How often the theme folders are checked for changes.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// The theme every view draws with.
pub struct ActiveTheme(pub Arc<Theme>);

impl Global for ActiveTheme {}

pub trait ActiveThemeExt {
    /// The active theme, or Xorp Dark before [`init`] (tests that build a
    /// view alone).
    fn theme(&self) -> &Arc<Theme>;
}

impl ActiveThemeExt for App {
    fn theme(&self) -> &Arc<Theme> {
        static FALLBACK: LazyLock<Arc<Theme>> = LazyLock::new(xorp_dark);
        self.try_global::<ActiveTheme>()
            .map_or(&*FALLBACK, |active| &active.0)
    }
}

/// What the active theme is resolved from.
pub struct ThemeState {
    pub catalog: Catalog,
    pub setting: ThemeSetting,
    pub system: Appearance,
    /// The picker's highlighted theme, shown in place of the setting's.
    preview: Option<SharedString>,
    /// Theme names already told missing this run.
    missing_told: HashSet<String>,
    /// Load errors already told this run.
    errors_told: HashSet<(PathBuf, String)>,
}

impl Global for ThemeState {}

/// Theme notices not yet shown, oldest first. A window drains them into its
/// notice slot; one raised before any window opens waits for the first.
#[derive(Default)]
pub struct ThemeNotices(Vec<String>);

impl Global for ThemeNotices {}

/// Drains the waiting theme notices.
pub fn take_theme_notices(cx: &mut App) -> Vec<String> {
    // Only touch the global mutably when there's something to take: doing so
    // notifies its observers, who call this again.
    if cx
        .try_global::<ThemeNotices>()
        .is_none_or(|n| n.0.is_empty())
    {
        return Vec::new();
    }
    std::mem::take(&mut cx.global_mut::<ThemeNotices>().0)
}

fn push_notice(message: String, cx: &mut App) {
    cx.default_global::<ThemeNotices>().0.push(message);
}

impl From<WindowAppearance> for Appearance {
    fn from(a: WindowAppearance) -> Self {
        match a {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Appearance::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Appearance::Light,
        }
    }
}

/// Sets the globals and resolves the active theme.
pub fn init(
    catalog: Catalog,
    errors: Vec<LoadError>,
    setting: ThemeSetting,
    system: Appearance,
    cx: &mut App,
) {
    cx.set_global(ThemeState {
        catalog,
        setting,
        system,
        preview: None,
        missing_told: HashSet::new(),
        errors_told: HashSet::new(),
    });
    tell_errors(errors, cx);
    apply(cx);
}

/// Polls the theme folders every [`POLL_INTERVAL`] off the UI thread; a
/// change rescans them (also off it) and applies the new catalog.
/// `baseline` is the fingerprint taken before the catalog in use was
/// scanned, so a change made since is picked up on the first poll.
pub fn spawn_watcher(dirs: ThemeDirs, baseline: Fingerprint, cx: &mut App) {
    let bg = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let mut last = baseline;
        loop {
            // Wait, off the UI thread, until the folders change.
            last = {
                let (dirs, bg2) = (dirs.clone(), bg.clone());
                bg.spawn(async move {
                    loop {
                        bg2.timer(POLL_INTERVAL).await;
                        let now = fingerprint(&dirs);
                        if now != last {
                            break now;
                        }
                    }
                })
                .await
            };
            let previous = cx.update(|cx| {
                cx.try_global::<ThemeState>()
                    .map(|s| s.catalog.clone())
                    .unwrap_or_default()
            });
            let (catalog, errors) = {
                let dirs = dirs.clone();
                bg.spawn(async move { scan(&dirs, &previous) }).await
            };
            cx.update(|cx| set_catalog(catalog, errors, cx));
        }
    })
    .detach();
}

/// Replaces the catalog (a rescan) and re-resolves: an edited theme in use
/// shows its new colours.
pub fn set_catalog(catalog: Catalog, errors: Vec<LoadError>, cx: &mut App) {
    if let Some(state) = state_mut(cx) {
        state.catalog = catalog;
        tell_errors(errors, cx);
        apply(cx);
    }
}

/// The `theme` setting couldn't be read, so the default stands in.
pub fn tell_setting_malformed(cx: &mut App) {
    push_notice(
        "The theme setting couldn't be read; using Xorp Light/Dark.".into(),
        cx,
    );
}

/// The system's light/dark appearance changed.
pub fn set_system_appearance(a: Appearance, cx: &mut App) {
    if let Some(state) = state_mut(cx) {
        state.system = a;
        apply(cx);
    }
}

/// The theme setting changed (the picker saved, say).
pub fn set_setting(setting: ThemeSetting, cx: &mut App) {
    if let Some(state) = state_mut(cx) {
        state.setting = setting;
        apply(cx);
    }
}

/// `Some`: show that theme in place of the setting's. `None`: back to the
/// setting's.
pub fn preview(name: Option<SharedString>, cx: &mut App) {
    if let Some(state) = state_mut(cx) {
        state.preview = name;
        apply(cx);
    }
}

/// The state, if [`init`] has run.
fn state_mut(cx: &mut App) -> Option<&mut ThemeState> {
    if cx.has_global::<ThemeState>() {
        Some(cx.global_mut::<ThemeState>())
    } else {
        None
    }
}

/// A notice for each load error not told before. `errors` is the whole
/// scan's: a file missing from it loaded clean (or is gone), so its errors
/// are forgotten and a later break is told again.
fn tell_errors(errors: Vec<LoadError>, cx: &mut App) {
    let failing: HashSet<PathBuf> = errors.iter().map(|e| e.path.clone()).collect();
    cx.global_mut::<ThemeState>()
        .errors_told
        .retain(|(path, _)| failing.contains(path));
    for e in errors {
        let state = cx.global_mut::<ThemeState>();
        if !state
            .errors_told
            .insert((e.path.clone(), e.message.clone()))
        {
            continue;
        }
        let file = e.path.file_name().map_or_else(
            || e.path.display().to_string(),
            |f| f.to_string_lossy().into_owned(),
        );
        push_notice(format!("Couldn't load theme {file}: {}", e.message), cx);
    }
}

/// Resolves the theme in force and, if it differs, makes it active and
/// redraws every window. A preview whose theme is gone is dropped, quietly:
/// the setting's theme shows instead.
fn apply(cx: &mut App) {
    let state = cx.global_mut::<ThemeState>();
    if state
        .preview
        .as_ref()
        .is_some_and(|name| state.catalog.find(name).is_none())
    {
        state.preview = None;
    }
    let state = cx.global::<ThemeState>();
    let name = match &state.preview {
        Some(name) => name.to_string(),
        None => state.setting.name_for(state.system).to_owned(),
    };
    let theme = match state.catalog.find(&name) {
        Some(entry) => Arc::new(resolve(&entry.content, &base_for(entry.appearance))),
        None => {
            let base = base_for(state.setting.effective_appearance(state.system));
            if cx
                .global_mut::<ThemeState>()
                .missing_told
                .insert(name.clone())
            {
                push_notice(
                    format!("Theme “{name}” wasn't found; using {}.", base.name),
                    cx,
                );
            }
            base
        }
    };
    if cx
        .try_global::<ActiveTheme>()
        .is_some_and(|active| *active.0 == *theme)
    {
        return;
    }
    cx.set_global(ActiveTheme(theme));
    // Also redraws `.cached()` views, which a notify would skip.
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui::TestAppContext;

    use super::*;
    use crate::settings::{ThemeMode, ThemeSetting};
    use crate::theme::registry::{Catalog, ThemeDirs, scan};
    use crate::theme::resolve::tests::*;
    use crate::theme::resolve::{Appearance, xorp_dark};
    use crate::theme::{ChartTheme, TerminalTheme};

    fn family(name: &str, background: &str) -> String {
        format!(
            r#"{{"name":"F","themes":[{{"name":"{name}","appearance":"dark","style":{{"background":"{background}"}}}}]}}"#
        )
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn builtins() -> Catalog {
        let tmp = tempfile::tempdir().unwrap();
        scan(&ThemeDirs::for_home(tmp.path()), &Catalog::default()).0
    }

    fn active(cx: &TestAppContext) -> String {
        cx.update(|cx| cx.theme().name.to_string())
    }

    fn notices(cx: &mut TestAppContext) -> Vec<String> {
        cx.update(take_theme_notices)
    }

    fn dynamic(mode: ThemeMode) -> ThemeSetting {
        ThemeSetting::Dynamic {
            mode,
            light: "Xorp Light".into(),
            dark: "Xorp Dark".into(),
        }
    }

    #[gpui::test]
    fn init_resolves_setting_for_system_appearance(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(
                builtins(),
                Vec::new(),
                ThemeSetting::default(),
                Appearance::Light,
                cx,
            )
        });
        assert_eq!(active(cx), "Xorp Light");
        assert!(notices(cx).is_empty());
    }

    #[gpui::test]
    fn appearance_change_switches_slot(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(
                builtins(),
                Vec::new(),
                dynamic(ThemeMode::System),
                Appearance::Light,
                cx,
            )
        });
        assert_eq!(active(cx), "Xorp Light");
        cx.update(|cx| set_system_appearance(Appearance::Dark, cx));
        assert_eq!(active(cx), "Xorp Dark");
        cx.update(|cx| set_system_appearance(Appearance::Light, cx));
        assert_eq!(active(cx), "Xorp Light");
        // A fixed mode ignores the system.
        cx.update(|cx| set_setting(dynamic(ThemeMode::Dark), cx));
        assert_eq!(active(cx), "Xorp Dark");
        cx.update(|cx| set_system_appearance(Appearance::Dark, cx));
        cx.update(|cx| set_system_appearance(Appearance::Light, cx));
        assert_eq!(active(cx), "Xorp Dark");
    }

    #[gpui::test]
    fn static_setting_ignores_appearance(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(
                builtins(),
                Vec::new(),
                ThemeSetting::Static("Xorp Dark".into()),
                Appearance::Light,
                cx,
            )
        });
        assert_eq!(active(cx), "Xorp Dark");
        cx.update(|cx| set_system_appearance(Appearance::Dark, cx));
        cx.update(|cx| set_system_appearance(Appearance::Light, cx));
        assert_eq!(active(cx), "Xorp Dark");
    }

    #[gpui::test]
    fn unknown_name_falls_back_with_one_notice(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(
                builtins(),
                Vec::new(),
                ThemeSetting::Static("Nope".into()),
                Appearance::Light,
                cx,
            )
        });
        // A static name follows the system's appearance for its fallback.
        assert_eq!(active(cx), "Xorp Light");
        // A second apply of the same name tells nothing new.
        cx.update(|cx| set_system_appearance(Appearance::Dark, cx));
        assert_eq!(active(cx), "Xorp Dark");
        assert_eq!(
            notices(cx),
            ["Theme “Nope” wasn't found; using Xorp Light."]
        );
        assert!(notices(cx).is_empty(), "drained");
    }

    #[gpui::test]
    fn preview_then_none_restores(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(
                builtins(),
                Vec::new(),
                ThemeSetting::default(),
                Appearance::Dark,
                cx,
            )
        });
        let before = cx.update(|cx| cx.theme().clone());
        cx.update(|cx| preview(Some("Xorp Light".into()), cx));
        assert_eq!(active(cx), "Xorp Light");
        cx.update(|cx| preview(None, cx));
        assert_eq!(cx.update(|cx| cx.theme().clone()), before);
    }

    #[gpui::test]
    fn catalog_reload_reapplies_in_use_theme(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        let file = dirs.xorp.join("custom.json");
        write(&file, &family("Custom", "#112233"));
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        cx.update(|cx| {
            init(
                catalog.clone(),
                errors,
                ThemeSetting::Static("Custom".into()),
                Appearance::Dark,
                cx,
            )
        });
        let before = cx.update(|cx| cx.theme().clone());
        assert_eq!(before.name.as_ref(), "Custom");

        write(&file, &family("Custom", "#445566"));
        let (catalog, errors) = scan(&dirs, &catalog);
        cx.update(|cx| set_catalog(catalog, errors, cx));
        let after = cx.update(|cx| cx.theme().clone());
        assert_eq!(after.name.as_ref(), "Custom");
        assert_ne!(after.colors.background, before.colors.background);
        assert!(notices(cx).is_empty());
    }

    #[gpui::test]
    fn load_error_notice_once(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        let file = dirs.xorp.join("custom.json");
        write(&file, &family("Custom", "#112233"));
        let (catalog, _) = scan(&dirs, &Catalog::default());
        cx.update(|cx| {
            init(
                catalog.clone(),
                Vec::new(),
                ThemeSetting::Static("Custom".into()),
                Appearance::Dark,
                cx,
            )
        });
        let good = cx.update(|cx| cx.theme().clone());

        write(&file, "{ not json");
        let (catalog, errors) = scan(&dirs, &catalog);
        assert_eq!(errors.len(), 1);
        cx.update(|cx| set_catalog(catalog.clone(), errors, cx));
        let told = notices(cx);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].starts_with("Couldn't load theme custom.json: "),
            "{told:?}"
        );
        // The last good version stays on screen.
        assert_eq!(cx.update(|cx| cx.theme().clone()), good);

        // The same failure on the next poll isn't told again.
        let (catalog, errors) = scan(&dirs, &catalog);
        assert_eq!(errors.len(), 1);
        cx.update(|cx| set_catalog(catalog, errors, cx));
        assert!(notices(cx).is_empty());
    }

    #[gpui::test]
    fn load_error_told_again_after_a_clean_load(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        let file = dirs.xorp.join("custom.json");
        write(&file, "{ not json");
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        cx.update(|cx| {
            init(
                catalog.clone(),
                errors,
                ThemeSetting::default(),
                Appearance::Dark,
                cx,
            )
        });
        assert_eq!(notices(cx).len(), 1);

        // Fixed: loads clean.
        write(&file, &family("Custom", "#112233"));
        let (catalog, errors) = scan(&dirs, &catalog);
        assert!(errors.is_empty());
        cx.update(|cx| set_catalog(catalog.clone(), errors, cx));
        assert!(notices(cx).is_empty());

        // Broken again, the same way: told again.
        write(&file, "{ not json");
        let (catalog, errors) = scan(&dirs, &catalog);
        cx.update(|cx| set_catalog(catalog, errors, cx));
        let told = notices(cx);
        assert_eq!(told.len(), 1, "{told:?}");
    }

    #[gpui::test]
    fn vanished_preview_falls_back_to_setting_quietly(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        let file = dirs.xorp.join("custom.json");
        write(&file, &family("Custom", "#112233"));
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        cx.update(|cx| {
            init(
                catalog,
                errors,
                ThemeSetting::Static("Xorp Light".into()),
                Appearance::Dark,
                cx,
            )
        });
        cx.update(|cx| preview(Some("Custom".into()), cx));
        assert_eq!(active(cx), "Custom");

        std::fs::remove_file(&file).unwrap();
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        cx.update(|cx| set_catalog(catalog, errors, cx));
        // The setting's theme, not the fallback for a missing one.
        assert_eq!(active(cx), "Xorp Light");
        assert!(notices(cx).is_empty());
        cx.update(|cx| {
            let state = cx.global::<ThemeState>();
            assert!(state.preview.is_none());
            assert!(state.missing_told.is_empty());
        });
    }

    #[gpui::test]
    fn malformed_setting_is_told(cx: &mut TestAppContext) {
        cx.update(tell_setting_malformed);
        assert_eq!(
            notices(cx),
            ["The theme setting couldn't be read; using Xorp Light/Dark."]
        );
    }

    /// Starts the watcher on `dirs` from `baseline` and lets it settle.
    fn watch(dirs: &ThemeDirs, baseline: Fingerprint, cx: &mut TestAppContext) {
        let dirs = dirs.clone();
        cx.update(|cx| spawn_watcher(dirs, baseline, cx));
        cx.run_until_parked();
    }

    fn tick(cx: &mut TestAppContext) {
        cx.executor()
            .advance_clock(POLL_INTERVAL + Duration::from_millis(50));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn watcher_applies_an_edit(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        let file = dirs.xorp.join("custom.json");
        write(&file, &family("Custom", "#112233"));
        let baseline = fingerprint(&dirs);
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        cx.update(|cx| {
            init(
                catalog,
                errors,
                ThemeSetting::Static("Custom".into()),
                Appearance::Dark,
                cx,
            )
        });
        watch(&dirs, baseline, cx);
        let before = cx.update(|cx| cx.theme().clone());

        // A different length, so the fingerprint changes whatever the
        // file system's mtime granularity.
        write(&file, &family("Custom", "#445566ff"));
        write(&dirs.xorp.join("more.json"), &family("More", "#000000"));
        tick(cx);
        let after = cx.update(|cx| cx.theme().clone());
        assert_eq!(after.name.as_ref(), "Custom");
        assert_ne!(after.colors.background, before.colors.background);
        cx.update(|cx| {
            assert!(cx.global::<ThemeState>().catalog.find("More").is_some());
        });
    }

    #[gpui::test]
    fn watcher_sees_an_edit_made_during_startup(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ThemeDirs::for_home(tmp.path());
        let file = dirs.xorp.join("custom.json");
        write(&file, &family("Custom", "#112233"));
        // Taken before the startup scan...
        let baseline = fingerprint(&dirs);
        let (catalog, errors) = scan(&dirs, &Catalog::default());
        // ...and the file is edited before the watcher starts.
        write(&file, &family("Custom", "#445566ff"));
        cx.update(|cx| {
            init(
                catalog,
                errors,
                ThemeSetting::Static("Custom".into()),
                Appearance::Dark,
                cx,
            )
        });
        let before = cx.update(|cx| cx.theme().clone());
        watch(&dirs, baseline, cx);
        tick(cx);
        let after = cx.update(|cx| cx.theme().clone());
        assert_ne!(after.colors.background, before.colors.background);
    }

    #[gpui::test]
    fn theme_without_global_is_xorp_dark(cx: &mut TestAppContext) {
        assert_eq!(cx.update(|cx| cx.theme().clone()), xorp_dark());
    }

    #[test]
    fn from_theme_matches_xorp_dark() {
        let t = TerminalTheme::from_theme(&xorp_dark());
        assert_close(t.background, lit(TERMINAL_BACKGROUND, 1.));
        assert_close(t.foreground, lit(TERMINAL_FOREGROUND, 1.));
        assert_close(t.cursor, lit(TERMINAL_CURSOR, 1.));
        assert_close(t.selection, lit(TERMINAL_SELECTION, 1.));
        for (actual, rgb) in t.ansi.iter().zip(TERMINAL_ANSI) {
            assert_close(*actual, lit(rgb, 1.));
        }

        let c = ChartTheme::from_theme(&xorp_dark());
        for (actual, rgb) in c.series.iter().zip(CHART_SERIES) {
            assert_close(*actual, lit(rgb, 1.));
        }
        assert_close(c.band, lit(CHART_BAND.0, CHART_BAND.1));
        assert_eq!(c.fill_alpha, 0.30);
        assert_close(c.limit, lit(CHART_LIMIT, 1.));
        assert_close(c.grid, lit(CHART_GRID.0, CHART_GRID.1));
        assert_close(c.axis_text, lit(CHART_AXIS, 1.));
        assert_close(c.foreground, lit(CHART_FOREGROUND, 1.));
        assert_close(c.crosshair, lit(CHART_CROSSHAIR.0, CHART_CROSSHAIR.1));
        assert_close(
            c.readout_bg,
            lit(CHART_READOUT_BACKGROUND.0, CHART_READOUT_BACKGROUND.1),
        );
    }
}
