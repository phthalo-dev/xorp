use gpui::*;
use gpui_platform::application;
use xorp_ssh::{PtyChannel, SshConnection, SshError, resolve_host};

pub mod keymap;
pub mod runtime;
pub mod terminal;
pub mod theme;

use terminal::{INITIAL_SIZE, TerminalView};
use theme::TerminalTheme;

const HOST_ENV: &str = "XORP_HOST";
const NO_HOST_HINT: &str = "Set XORP_HOST=<host> to connect";

enum Screen {
    Message(SharedString),
    Terminal(Entity<TerminalView>),
}

/// Temporary root until Task 10's connect UI: connects to `$XORP_HOST` and
/// shows the terminal, or a centered message.
struct Root {
    screen: Screen,
    _connect: Option<Task<()>>,
}

impl Root {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let host = std::env::var(HOST_ENV)
            .ok()
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty());
        let Some(host) = host else {
            eprintln!("xorp: {NO_HOST_HINT}");
            return Self {
                screen: Screen::Message(NO_HOST_HINT.into()),
                _connect: None,
            };
        };

        let (tx, rx) = tokio::sync::oneshot::channel();
        let target = host.clone();
        runtime::tokio().spawn(async move {
            let _ = tx.send(open_session(&target).await);
        });
        let connecting = format!("Connecting to {host}…").into();
        let connect = cx.spawn_in(window, async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err(SshError::Protocol("connection task stopped".into())));
            let _ = this.update_in(cx, |root, window, cx| {
                root.screen = match result {
                    Ok(channel) => {
                        let view = cx.new(|cx| TerminalView::new(channel, window, cx));
                        window.focus(&view.focus_handle(cx), cx);
                        window.set_window_title(&host);
                        Screen::Terminal(view)
                    }
                    Err(e) => {
                        let message = format!("Could not connect to {host}: {e}");
                        eprintln!("xorp: {message}");
                        Screen::Message(message.into())
                    }
                };
                cx.notify();
            });
        });
        Self {
            screen: Screen::Message(connecting),
            _connect: Some(connect),
        }
    }
}

async fn open_session(host: &str) -> Result<PtyChannel, SshError> {
    let home = dirs::home_dir().ok_or_else(|| SshError::Config("no home directory".into()))?;
    let spec = resolve_host(host, Some(&home.join(".ssh/config")))?;
    let connection = SshConnection::connect(&spec, &home.join(".ssh/known_hosts")).await?;
    connection.open_pty(INITIAL_SIZE, None).await
}

impl Render for Root {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        match &self.screen {
            Screen::Terminal(view) => div().size_full().child(view.clone()),
            Screen::Message(text) => {
                let theme = TerminalTheme::default_dark();
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(24.))
                    .bg(theme.background)
                    .text_color(theme.foreground)
                    .child(text.clone())
            }
        }
    }
}

fn main() {
    application().run(|cx: &mut App| {
        keymap::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Xorp".into()),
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
