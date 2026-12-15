use gpui::*;
use gpui_platform::application;

pub mod action_menu;
pub mod add_server;
pub mod button;
pub mod charts;
pub mod connect_view;
pub mod container_picker;
pub mod dock;
pub mod guest_addr;
pub mod guest_detail;
pub mod health;
pub mod host_key_prompt;
pub mod icons;
pub mod keymap;
pub mod meter;
pub mod node;
pub mod pane_tree;
pub mod plain_shell;
pub mod poll;
pub mod runtime;
pub mod servers;
pub mod session;
pub mod settings;
pub mod sidebar;
pub mod ssh_address_form;
pub mod storage_group;
pub mod tab_bar;
pub mod tasks;
pub mod tasks_panel;
pub mod terminal;
pub mod text_input;
pub mod theme;
pub mod tree;
pub mod tree_shell;
pub mod window_view;
pub mod workspace;

use theme::registry::{Catalog, ThemeDirs, fingerprint, scan};
use workspace::{APP_TITLE, Workspace};

/// The menu bar. Copy and Paste dispatch the terminal's own actions, so they
/// are enabled while a terminal has focus.
fn app_menus() -> Vec<Menu> {
    vec![
        Menu::new(APP_TITLE).items([MenuItem::action("Quit Xorp", keymap::Quit)]),
        Menu::new("Edit").items([
            MenuItem::action("Copy", keymap::Copy),
            MenuItem::action("Paste", keymap::Paste),
        ]),
    ]
}

fn open_main_window(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // Xorp draws the title bar; the traffic lights sit centred in it.
            titlebar: Some(TitlebarOptions {
                title: Some(APP_TITLE.into()),
                appears_transparent: true,
                // Zed's offset: the buttons centre in a 34 px bar.
                traffic_light_position: Some(point(px(9.), px(9.))),
            }),
            // The title bar moves the window itself (`start_window_move`), so
            // AppKit neither drags from it nor delays its clicks.
            app_owns_titlebar_drag: true,
            ..Default::default()
        },
        |window, cx| cx.new(|cx| Workspace::new(window, cx)),
    )
    .detach_and_log_err(cx);
}

fn main() {
    application()
        .with_assets(icons::Assets)
        .run(|cx: &mut App| {
            keymap::bind_keys(cx);
            cx.on_action(|_: &keymap::Quit, cx| cx.quit());
            cx.set_menus(app_menus());
            // One window per app in M1: closing it ends the app.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let settings = settings::settings_path()
                .as_deref()
                .map(settings::Settings::load_or_default)
                .unwrap_or_default();
            let setting_malformed = settings.theme_malformed();
            let setting = settings.theme;
            // With no home folder (never on macOS), an empty system folder:
            // the built-ins only.
            let home = dirs::home_dir().unwrap_or_else(|| "/var/empty".into());
            let dirs = ThemeDirs::for_home(&home);
            // The themes are read off the UI thread; the window opens once they
            // are, already in the user's theme. The watcher's baseline is taken
            // first, so an edit made during the scan is picked up.
            let scanned = cx.background_executor().spawn({
                let dirs = dirs.clone();
                async move {
                    let baseline = fingerprint(&dirs);
                    (baseline, scan(&dirs, &Catalog::default()))
                }
            });
            cx.spawn(async move |cx| {
                let (baseline, (catalog, errors)) = scanned.await;
                cx.update(|cx| {
                    let system = cx.window_appearance().into();
                    theme::global::init(catalog, errors, setting, system, cx);
                    if setting_malformed {
                        theme::global::tell_setting_malformed(cx);
                    }
                    open_main_window(cx);
                    theme::global::spawn_watcher(dirs, baseline, cx);
                    cx.activate(true);
                });
            })
            .detach();
        });
}
