//! A PTY session channel, driven by tokio tasks and usable from any thread.
//!
//! Ownership: `open` splits the russh channel. A reader task owns the read
//! half and feeds [`PtyChannel::events`]; a writer task owns the write half and
//! drains the commands sent by [`PtyChannel::write`] / [`PtyChannel::resize`].
//! Both hold an `Arc` of the russh `Handle`, so the SSH session outlives the
//! `SshConnection` for as long as a channel is open. The reader stops the
//! writer when the channel closes; the writer closes the channel when every
//! `PtyChannel` clone is dropped.

use std::sync::Arc;

use russh::ChannelMsg;
use russh::client::{Handle, Msg};
use russh::{Channel, ChannelReadHalf, ChannelWriteHalf};
use tokio::sync::{mpsc, oneshot};
use xorp_terminal::TermSize;

use crate::connection::ClientHandler;
use crate::error::SshError;

const TERM: &str = "xterm-256color";
/// Chunks buffered for the UI before the session applies backpressure.
const EVENT_BUFFER: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyEvent {
    /// Output from the remote side: stdout, and stderr too on a PTY
    /// channel. A stream without a PTY carries stdout only; its stderr goes
    /// to the app's own stderr, so it never mixes into a protocol.
    Data(Vec<u8>),
    /// The channel is gone; always the last event. `reason` is `None` for an
    /// orderly close and says what happened otherwise.
    Closed {
        exit_status: Option<u32>,
        reason: Option<String>,
    },
}

enum Command {
    Write(Vec<u8>),
    Resize(TermSize),
}

/// Handle to a remote PTY. `Clone + Send`; `write` and `resize` never block
/// and are silently dropped once the channel has closed. Clones share one
/// event stream: each event is delivered to only one receiver.
#[derive(Clone)]
pub struct PtyChannel {
    pub events: async_channel::Receiver<PtyEvent>,
    commands: mpsc::UnboundedSender<Command>,
}

impl PtyChannel {
    pub fn write(&self, bytes: Vec<u8>) {
        let _ = self.commands.send(Command::Write(bytes));
    }

    pub fn resize(&self, size: TermSize) {
        let _ = self.commands.send(Command::Resize(size));
    }

    /// A channel with no SSH behind it, for tests: the other end
    /// ([`FakePty`]) reads what is written and feeds output.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub fn fake() -> (PtyChannel, FakePty) {
        let (events_tx, events) = async_channel::unbounded();
        let (commands, commands_rx) = mpsc::unbounded_channel();
        (
            PtyChannel { events, commands },
            FakePty {
                events: events_tx,
                commands: commands_rx,
            },
        )
    }
}

/// The far end of [`PtyChannel::fake`].
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub struct FakePty {
    events: async_channel::Sender<PtyEvent>,
    commands: mpsc::UnboundedReceiver<Command>,
}

#[cfg(feature = "test-util")]
impl FakePty {
    /// Everything written since the last call, in order (resizes dropped).
    pub fn written(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            if let Command::Write(bytes) = command {
                out.extend(bytes);
            }
        }
        out
    }

    /// Output from the remote side.
    pub fn output(&self, data: &[u8]) {
        let _ = self.events.try_send(PtyEvent::Data(data.to_vec()));
    }

    /// The channel drops, as on a lost connection.
    pub fn lose(&self, reason: &str) {
        let _ = self.events.try_send(PtyEvent::Closed {
            exit_status: None,
            reason: Some(reason.to_owned()),
        });
    }
}

/// Open a session channel. With `pty` a PTY of that size is requested;
/// without one `command` must be `Some` (exec) and `resize` is a no-op.
pub(crate) async fn open(
    handle: Arc<Handle<ClientHandler>>,
    pty: Option<TermSize>,
    command: Option<&str>,
) -> Result<PtyChannel, SshError> {
    let mut channel = handle.channel_open_session().await?;
    let mut early = Vec::new();
    if let Some(size) = pty {
        channel
            .request_pty(true, TERM, size.cols.into(), size.rows.into(), 0, 0, &[])
            .await?;
        await_reply(&mut channel, &mut early, "pty request").await?;
    }
    match command {
        None if pty.is_some() => channel.request_shell(true).await?,
        None => {
            return Err(SshError::Protocol(
                "a channel without a pty needs a command".into(),
            ));
        }
        Some(cmd) => channel.exec(true, cmd).await?,
    }
    await_reply(&mut channel, &mut early, "shell request").await?;

    let (read, write) = channel.split();
    let (events_tx, events_rx) = async_channel::bounded(EVENT_BUFFER);
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let merge_stderr = pty.is_some();
    tokio::spawn(read_loop(
        read,
        early,
        merge_stderr,
        events_tx,
        stop_tx,
        handle.clone(),
    ));
    tokio::spawn(write_loop(
        write,
        commands_rx,
        stop_rx,
        pty.is_some(),
        handle,
    ));
    Ok(PtyChannel {
        events: events_rx,
        commands: commands_tx,
    })
}

/// Result of [`SshConnection::exec`](crate::SshConnection::exec). Each of
/// `stdout` and `stderr` is capped at 1 MiB; output beyond that is silently
/// discarded so a runaway command cannot exhaust memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub status: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

const EXEC_CAP: usize = 1024 * 1024;
/// Bound on closing the channel after a timeout, so a stalled session cannot
/// stretch `exec` past its deadline.
const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
pub(crate) const EXEC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn append_capped(buf: &mut Vec<u8>, data: &[u8]) {
    let room = EXEC_CAP.saturating_sub(buf.len());
    buf.extend_from_slice(&data[..data.len().min(room)]);
}

/// Run `command` on a fresh no-PTY channel and collect its output. Waits for
/// the channel to close (not merely EOF). Gives up after `timeout` with
/// `Protocol("command timed out")`. The channel is closed on every exit path,
/// which takes at most `CLOSE_TIMEOUT` more.
pub(crate) async fn exec(
    handle: Arc<Handle<ClientHandler>>,
    command: &str,
    timeout: std::time::Duration,
) -> Result<ExecOutput, SshError> {
    // Held out here so it can be closed after a timeout or error too.
    let mut slot: Option<Channel<Msg>> = None;
    let result = tokio::time::timeout(timeout, async {
        let channel = slot.insert(handle.channel_open_session().await?);
        let mut early = Vec::new();
        channel.exec(true, command).await?;
        await_reply(channel, &mut early, "exec request").await?;
        let mut out = ExecOutput::default();
        let mut early = early.into_iter();
        loop {
            let msg = match early.next() {
                Some(m) => Some(m),
                None => channel.wait().await,
            };
            match msg {
                Some(ChannelMsg::Data { data }) => append_capped(&mut out.stdout, &data),
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    append_capped(&mut out.stderr, &data)
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => out.status = Some(exit_status),
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            }
        }
        Ok(out)
    })
    .await
    .unwrap_or_else(|_| Err(SshError::Protocol("command timed out".into())));
    if let Some(channel) = slot {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, channel.close()).await;
    }
    result
}

/// Wait for the server's answer to a `want_reply` request, keeping any
/// messages that arrive first.
async fn await_reply(
    channel: &mut Channel<Msg>,
    early: &mut Vec<ChannelMsg>,
    what: &str,
) -> Result<(), SshError> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => {
                return Err(SshError::Protocol(format!("{what} refused by server")));
            }
            Some(msg) => early.push(msg),
            None => {
                return Err(SshError::Protocol(format!("channel closed during {what}")));
            }
        }
    }
}

#[derive(Default)]
struct Exit {
    status: Option<u32>,
    signal: Option<String>,
    /// Forward stderr as data (a PTY); else it is logged, not forwarded.
    merge_stderr: bool,
}

impl Exit {
    /// Track exit info; returns the bytes to forward, if any, or `None` once
    /// the channel is closed.
    fn handle(&mut self, msg: ChannelMsg) -> Option<Option<Vec<u8>>> {
        match msg {
            ChannelMsg::Data { data } => Some(Some(data.to_vec())),
            ChannelMsg::ExtendedData { data, .. } if self.merge_stderr => Some(Some(data.to_vec())),
            ChannelMsg::ExtendedData { data, .. } => {
                eprintln!(
                    "xorp: remote stderr: {}",
                    String::from_utf8_lossy(&data).trim_end()
                );
                Some(None)
            }
            ChannelMsg::ExitStatus { exit_status } => {
                self.status = Some(exit_status);
                Some(None)
            }
            ChannelMsg::ExitSignal {
                signal_name,
                error_message,
                ..
            } => {
                let mut s = format!("killed by signal {signal_name:?}");
                if !error_message.is_empty() {
                    s.push_str(&format!(": {error_message}"));
                }
                self.signal = Some(s);
                Some(None)
            }
            ChannelMsg::Close => None,
            _ => Some(None),
        }
    }

    fn closed(self) -> PtyEvent {
        PtyEvent::Closed {
            exit_status: self.status,
            reason: self.signal,
        }
    }
}

async fn read_loop(
    mut read: ChannelReadHalf,
    early: Vec<ChannelMsg>,
    merge_stderr: bool,
    events: async_channel::Sender<PtyEvent>,
    _stop_writer: oneshot::Sender<()>,
    _session: Arc<Handle<ClientHandler>>,
) {
    let mut exit = Exit {
        merge_stderr,
        ..Exit::default()
    };
    let mut early = early.into_iter();
    let closed = loop {
        let msg = match early.next() {
            Some(msg) => Some(msg),
            None => read.wait().await,
        };
        let Some(msg) = msg else {
            // The session ended without closing this channel.
            break if exit.status.is_some() || exit.signal.is_some() {
                exit.closed()
            } else {
                PtyEvent::Closed {
                    exit_status: None,
                    reason: Some("connection lost".into()),
                }
            };
        };
        match exit.handle(msg) {
            None => break exit.closed(),
            Some(Some(bytes)) => {
                if events.send(PtyEvent::Data(bytes)).await.is_err() {
                    return; // Nobody is listening any more.
                }
            }
            Some(None) => {}
        }
    };
    let _ = events.send(closed).await;
    // Dropping `_stop_writer` ends the writer task.
}

async fn write_loop(
    write: ChannelWriteHalf<Msg>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut stop: oneshot::Receiver<()>,
    has_pty: bool,
    _session: Arc<Handle<ClientHandler>>,
) {
    loop {
        // Racing the whole step against `stop` also abandons a write that is
        // waiting for window space on a channel that has since closed.
        let step = async {
            match commands.recv().await {
                Some(Command::Write(bytes)) => write.data_bytes(bytes).await.is_ok(),
                // No PTY: there is no window to resize.
                Some(Command::Resize(_)) if !has_pty => true,
                Some(Command::Resize(size)) => write
                    .window_change(size.cols.into(), size.rows.into(), 0, 0)
                    .await
                    .is_ok(),
                // Every PtyChannel was dropped.
                None => false,
            }
        };
        let keep_going = tokio::select! {
            biased;
            keep_going = step => keep_going,
            _ = &mut stop => false,
        };
        if !keep_going {
            break;
        }
    }
    // Always hang up on the way out: covers the last handle being dropped
    // whichever of `commands` or `stop` noticed first. Errors (the channel is
    // already closed) are irrelevant.
    let _ = write.eof().await;
    let _ = write.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_capped_truncates_at_one_mib() {
        let mut buf = Vec::new();
        append_capped(&mut buf, &vec![1; EXEC_CAP - 10]);
        append_capped(&mut buf, &[2; 100]);
        assert_eq!(buf.len(), EXEC_CAP);
        assert_eq!(buf[EXEC_CAP - 11], 1);
        assert_eq!(buf[EXEC_CAP - 10], 2);
        append_capped(&mut buf, &[3; 5]);
        assert_eq!(buf.len(), EXEC_CAP);
    }
}
