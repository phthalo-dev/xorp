//! `PaneIo`: where a `TerminalPane`'s input goes. A plain shell writes to its
//! PTY channel; a tmux pane sends `send-keys -H` command lines through the
//! node's control client; a detached pane drops input.

use xorp_ssh::PtyChannel;
use xorp_tmux::PaneId;

pub enum PaneIo {
    Pty(PtyChannel),
    Tmux {
        pane: PaneId,
        sink: TmuxSink,
    },
    /// Disconnected: input is dropped.
    Detached,
}

impl PaneIo {
    /// Input bytes (keys, paste, mouse reports, query answers) to wherever
    /// this pane's shell reads them.
    pub fn send(&self, bytes: Vec<u8>) {
        match self {
            PaneIo::Pty(channel) => channel.write(bytes),
            PaneIo::Tmux { pane, sink } => sink.send_keys(*pane, &bytes),
            PaneIo::Detached => {}
        }
    }
}

/// Whether the model's answers to terminal queries (`TermEvent::PtyWrite`)
/// go back to the shell. Only for a PTY: tmux answers queries itself.
pub fn forwards_pty_write(io: &PaneIo) -> bool {
    matches!(io, PaneIo::Pty(_))
}

/// Clone + Send; writes command lines to the node's control channel.
///
/// Every line goes through the receiving side's `ControlClient::send`, never
/// as raw bytes on the channel: each line gets one reply block, and the
/// client matches replies to commands in order.
#[derive(Clone, Debug)]
pub struct TmuxSink(async_channel::Sender<String>);

impl TmuxSink {
    pub fn new(tx: async_channel::Sender<String>) -> Self {
        Self(tx)
    }

    /// `send-keys -H` lines carrying `bytes` to `pane`, in order.
    pub fn send_keys(&self, pane: PaneId, bytes: &[u8]) {
        for line in xorp_tmux::send_keys(pane, bytes) {
            self.command(line);
        }
    }

    /// One command line, without its trailing newline. Dropped once the
    /// node's control channel is gone.
    pub fn command(&self, line: String) {
        let _ = self.0.try_send(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmux_io() -> (PaneIo, async_channel::Receiver<String>) {
        let (tx, rx) = async_channel::unbounded();
        let io = PaneIo::Tmux {
            pane: PaneId(3),
            sink: TmuxSink::new(tx),
        };
        (io, rx)
    }

    fn drain(rx: &async_channel::Receiver<String>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn pty_write_dropped_for_tmux_panes() {
        let (io, _rx) = tmux_io();
        assert!(!forwards_pty_write(&io));
        assert!(!forwards_pty_write(&PaneIo::Detached));
    }

    #[test]
    fn send_keys_enqueues_send_keys_command_lines() {
        let (tx, rx) = async_channel::unbounded();
        let sink = TmuxSink::new(tx);
        let bytes: Vec<u8> = (0..600u32).map(|i| i as u8).collect();
        sink.send_keys(PaneId(7), &bytes);
        let lines = drain(&rx);
        assert_eq!(lines, xorp_tmux::send_keys(PaneId(7), &bytes));
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("send-keys -H -t %7 00 01 02"));

        sink.command("kill-pane -t %7".into());
        assert_eq!(drain(&rx), ["kill-pane -t %7"]);
    }

    #[test]
    fn tmux_pane_input_goes_through_send_keys() {
        let (io, rx) = tmux_io();
        io.send(b"ls\r".to_vec());
        assert_eq!(drain(&rx), ["send-keys -H -t %3 6c 73 0d"]);
    }

    #[test]
    fn detached_and_closed_sinks_drop_input() {
        PaneIo::Detached.send(b"x".to_vec());
        let (io, rx) = tmux_io();
        drop(rx);
        io.send(b"x".to_vec());
    }
}
