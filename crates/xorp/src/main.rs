use gpui::*;
use gpui_platform::application;

pub mod action_menu;
pub mod add_server;
pub mod charts;
pub mod connect_view;
pub mod container_picker;
pub mod dock;
pub mod guest_addr;
pub mod guest_detail;
pub mod health;
pub mod host_key_prompt;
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

fn main() {
    application().run(|cx: &mut App| {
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
        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_TITLE.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| Workspace::new(window, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
