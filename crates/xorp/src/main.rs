use gpui::*;
use gpui_platform::application;
use xorp_ssh::{HostSpec, PtyChannel};

pub mod connect_view;
pub mod host_key_prompt;
pub mod keymap;
pub mod runtime;
pub mod session;
pub mod settings;
pub mod terminal;
pub mod text_input;
pub mod theme;

use connect_view::ConnectView;
use terminal::TerminalView;

const APP_TITLE: &str = "Xorp";

enum Screen {
    Connect(Entity<ConnectView>),
    Terminal(Entity<TerminalView>),
}

/// The window's root: the connect screen, then the terminal once connected.
struct Root {
    screen: Screen,
}

impl Root {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root = cx.weak_entity();
        let on_connected: connect_view::OnConnected =
            Box::new(move |host, spec, channel, window, cx| {
                let _ = root.update(cx, |root, cx| {
                    root.show_terminal(host, spec, channel, window, cx);
                });
            });
        let connect =
            cx.new(|cx| ConnectView::new(settings::settings_path(), on_connected, window, cx));
        window.set_window_title(APP_TITLE);
        Self {
            screen: Screen::Connect(connect),
        }
    }

    fn show_terminal(
        &mut self,
        host: String,
        spec: HostSpec,
        channel: PtyChannel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.set_window_title(&host);
        let view = cx.new(|cx| TerminalView::new(channel, host, spec, window, cx));
        window.focus(&view.focus_handle(cx), cx);
        self.screen = Screen::Terminal(view);
        cx.notify();
    }
}

impl Render for Root {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let child: AnyView = match &self.screen {
            Screen::Connect(view) => view.clone().into(),
            Screen::Terminal(view) => view.clone().into(),
        };
        div().size_full().child(child)
    }
}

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
            |window, cx| cx.new(|cx| Root::new(window, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
