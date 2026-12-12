//! Drives a real local tmux in control mode through `ControlClient`.
//!
//! Each test gets its own server (`tmux -L xorp-test-{pid}-{n} -f /dev/null`)
//! running `/bin/sh` in a cleared environment, and kills it on drop. Without
//! `tmux` on PATH every test prints `skipping: tmux not installed` and passes.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xorp_tmux::{
    Axis, ClientEvent, ControlClient, Divider, LayoutNode, PaneId, kill_pane, resize_pane,
    send_keys, split_window,
};

const TIMEOUT: Duration = Duration::from_secs(10);

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn tmux_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("tmux"))
        .find(|p| p.is_file())
}

macro_rules! tmux_or_skip {
    () => {
        match Server::start() {
            Some(server) => server,
            None => {
                eprintln!("skipping: tmux not installed");
                return;
            }
        }
    };
}

/// One tmux server on its own socket, killed on drop.
struct Server {
    tmux: PathBuf,
    socket: String,
    n: usize,
}

impl Server {
    /// A server with session `xorp` running `/bin/sh`.
    fn start() -> Option<Server> {
        let server = Server::none()?;
        let status = server
            .command()
            .args([
                "new-session",
                "-d",
                "-s",
                "xorp",
                "-x",
                "80",
                "-y",
                "24",
                "/bin/sh",
            ])
            .stdin(Stdio::null())
            .status()
            .expect("run tmux new-session");
        assert!(status.success(), "tmux new-session failed: {status}");
        Some(server)
    }

    /// A socket with no server yet: the first client's `new-session -A`
    /// starts it.
    fn none() -> Option<Server> {
        let tmux = tmux_path()?;
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        Some(Server {
            tmux,
            socket: format!("xorp-test-{}-{n}", std::process::id()),
            n,
        })
    }

    /// Where `-L` puts the socket with `TMUX_TMPDIR` unset, as in
    /// [`Server::command`]'s environment.
    fn socket_path(&self) -> PathBuf {
        let uid = Command::new("id").arg("-u").output().expect("run id -u");
        let uid = String::from_utf8_lossy(&uid.stdout).trim().to_string();
        PathBuf::from(format!("/tmp/tmux-{uid}/{}", self.socket))
    }

    /// `tmux -L {socket} -f /dev/null` in a cleared, deterministic environment.
    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.tmux);
        cmd.env_clear()
            .env("HOME", std::env::var_os("HOME").unwrap_or_default())
            .env("TERM", "xterm-256color")
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .args(["-L", &self.socket, "-f", "/dev/null"]);
        cmd
    }

    /// A control client attached the way the app attaches, with `Attached`
    /// already received.
    fn attach(&self) -> Client {
        self.attach_with_latency(Duration::ZERO)
    }

    /// Like [`Server::attach`], but the client's commands reach tmux
    /// `latency` after the output that prompted them, as over SSH.
    fn attach_with_latency(&self, latency: Duration) -> Client {
        let mut child = self
            .command()
            .args(["-C", "new-session", "-A", "-s", "xorp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tmux -C");
        let mut stderr_pipe = child.stderr.take().unwrap();
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr_pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        let mut stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 65536];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let stdin = child.stdin.take();
        let mut client = Client {
            child,
            stdin,
            rx,
            control: ControlClient::new(),
            events: Vec::new(),
            outputs: HashMap::new(),
            raw: Vec::new(),
            latency,
            stderr,
        };
        let start = client.control.start();
        client.write(&start);
        client.wait_for("Attached", Duration::from_secs(5), |c| {
            c.events.contains(&ClientEvent::Attached)
        });
        client
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self
            .command()
            .arg("kill-server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // `kill-server` (or the last session ending) leaves the socket file.
        let _ = std::fs::remove_file(self.socket_path());
    }
}

/// A `tmux -C` process fed through a `ControlClient`.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Vec<u8>>,
    control: ControlClient,
    /// Every event so far.
    events: Vec<ClientEvent>,
    /// Each pane's `PaneOutput` so far, seed first.
    outputs: HashMap<PaneId, Vec<u8>>,
    /// Everything tmux wrote, raw.
    raw: Vec<u8>,
    /// Delay before writing commands the client asked for while reading.
    latency: Duration,
    /// What `tmux -C` wrote to stderr, for failure messages.
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Client {
    fn write(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(bytes).expect("write to tmux -C");
        stdin.flush().expect("flush tmux -C");
    }

    fn send(&mut self, command: &str) {
        let bytes = self.control.send(command);
        self.write(&bytes);
    }

    fn keys(&mut self, pane: PaneId, bytes: &[u8]) {
        for line in send_keys(pane, bytes) {
            self.send(&line);
        }
    }

    /// Types `line` and Enter into the pane's shell.
    fn run(&mut self, pane: PaneId, line: &str) {
        self.keys(pane, format!("{line}\r").as_bytes());
    }

    /// Feeds tmux output into the client until `done` holds, writing back
    /// the commands it asks for. Panics after `timeout`.
    fn wait_for(&mut self, what: &str, timeout: Duration, mut done: impl FnMut(&Client) -> bool) {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(bytes) => {
                    self.raw.extend_from_slice(&bytes);
                    let (events, commands) = self.control.feed(&bytes);
                    for e in &events {
                        if let ClientEvent::PaneOutput { pane, data } = e {
                            self.outputs
                                .entry(*pane)
                                .or_default()
                                .extend_from_slice(data);
                        }
                    }
                    self.events.extend(events);
                    if !commands.is_empty() {
                        std::thread::sleep(self.latency);
                    }
                    self.write(&commands);
                }
                Err(RecvTimeoutError::Timeout) => panic!(
                    "timed out after {timeout:?} waiting for {what}; events: {}; stderr: {:?}",
                    self.describe(),
                    self.stderr()
                ),
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "tmux -C exited while waiting for {what}; events: {}; stderr: {:?}",
                    self.describe(),
                    self.stderr()
                ),
            }
        }
    }

    /// Waits until the pane's output so far contains `needle`.
    fn wait_output(&mut self, pane: PaneId, needle: &[u8]) {
        let what = format!("{:?} in {pane}", String::from_utf8_lossy(needle));
        // Only search what is new since the last look.
        let mut from = 0;
        self.wait_for(&what, TIMEOUT, |c| {
            let out = c.output(pane);
            let found = contains(&out[from..], needle);
            from = out.len().saturating_sub(needle.len());
            found
        });
    }

    /// All of the pane's `PaneOutput` so far, seed first.
    fn output(&self, pane: PaneId) -> &[u8] {
        self.outputs.get(&pane).map_or(&[], Vec::as_slice)
    }

    /// The pane's seed: its first `PaneOutput`.
    fn seed(&self, pane: PaneId) -> Vec<u8> {
        self.events
            .iter()
            .find_map(|e| match e {
                ClientEvent::PaneOutput { pane: p, data } if *p == pane => Some(data.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no seed for {pane}"))
    }

    fn panes(&self) -> Vec<PaneId> {
        self.control
            .windows()
            .iter()
            .flat_map(|w| w.layout.panes())
            .map(|(p, _)| p)
            .collect()
    }

    fn first_pane(&self) -> PaneId {
        *self.panes().first().expect("a pane")
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }

    fn describe(&self) -> String {
        let shown: Vec<String> = self
            .events
            .iter()
            .map(|e| match e {
                ClientEvent::PaneOutput { pane, data } => {
                    let tail = &data[data.len().saturating_sub(200)..];
                    format!(
                        "PaneOutput({pane}, {} bytes, ..{:?})",
                        data.len(),
                        String::from_utf8_lossy(tail)
                    )
                }
                e => format!("{e:?}"),
            })
            .collect();
        shown.join(", ")
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Closing stdin detaches the control client.
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Removes a temp file on drop.
struct Cleanup<'a>(&'a str);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    find(hay, needle).is_some()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Removes ESC sequences (CSI, and two-byte ESC x), leaving the text.
fn strip_escapes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        if bytes.get(i) == Some(&b'[') {
            i += 1;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
        }
        i += 1;
    }
    out
}

#[test]
fn attach_and_list() {
    let server = tmux_or_skip!();
    let client = server.attach();
    let windows = client.control.windows();
    assert_eq!(windows.len(), 1, "{windows:?}");
    assert_eq!(client.panes().len(), 1, "{windows:?}");
    let pane = client.first_pane();
    assert_eq!(client.control.window_of(pane), Some(windows[0].id));
}

#[test]
fn paste_arrives_byte_exact() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();

    // Every byte value, repeated to ~100 KB.
    let input: Vec<u8> = (0..400 * 256).map(|i| (i % 256) as u8).collect();
    let path = format!("/tmp/xorp-paste-{}-{}", std::process::id(), server.n);
    let _ = std::fs::remove_file(&path);
    let _cleanup = Cleanup(&path);

    // Raw mode: a canonical tty would cut long lines and act on control
    // bytes. The marker is computed so the echoed command line can't match.
    client.run(
        pane,
        &format!(
            "stty raw -echo; echo READY_$((40+2)); head -c {} > {path}",
            input.len()
        ),
    );
    client.wait_output(pane, b"READY_42");
    client.keys(pane, &input);

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if len as usize >= input.len() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "paste file has {len} of {} bytes after 30 s",
            input.len()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let got = std::fs::read(&path).unwrap();
    assert_eq!(got.len(), input.len());
    if let Some(i) = got.iter().zip(&input).position(|(a, b)| a != b) {
        panic!(
            "paste differs at byte {i}: got {:02x?}, want {:02x?}",
            &got[i..(i + 16).min(got.len())],
            &input[i..(i + 16).min(input.len())]
        );
    }
}

#[test]
fn split_then_kill() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let first = client.first_pane();

    client.send(&split_window(first, true));
    client.wait_for("a second pane", TIMEOUT, |c| c.panes().len() == 2);
    let second = *client.panes().iter().find(|p| **p != first).unwrap();
    client.wait_for("the new pane's seed", TIMEOUT, |c| {
        c.events
            .iter()
            .any(|e| matches!(e, ClientEvent::PaneOutput { pane, .. } if *pane == second))
    });

    client.send(&kill_pane(second));
    client.wait_for("PaneClosed", TIMEOUT, |c| {
        c.events.contains(&ClientEvent::PaneClosed(second))
    });
    assert_eq!(client.panes(), vec![first]);
}

impl Client {
    fn layout(&self) -> LayoutNode {
        self.control.windows()[0].layout.clone()
    }

    /// Splits `pane` and returns the new one.
    fn split(&mut self, pane: PaneId, horizontal: bool) -> PaneId {
        let before = self.panes();
        self.send(&split_window(pane, horizontal));
        self.wait_for("the split", TIMEOUT, |c| {
            c.panes().len() == before.len() + 1
        });
        *self.panes().iter().find(|p| !before.contains(p)).unwrap()
    }

    /// Moves `d` to `at` through its resize target and waits for tmux's layout.
    fn drag(&mut self, d: &Divider, at: u16) {
        let target = d.resize.expect("a resize target");
        let moved = i32::from(at) - i32::from(d.at);
        let size = if target.after {
            i32::from(target.current) - moved
        } else {
            i32::from(target.current) + moved
        };
        let axis = if d.vertical {
            Axis::Width
        } else {
            Axis::Height
        };
        self.send(&resize_pane(target.pane, axis, size as u16));
        let (vertical, from) = (d.vertical, d.from);
        self.wait_for("the divider to move", TIMEOUT, |c| {
            c.layout()
                .dividers()
                .iter()
                .any(|x| x.vertical == vertical && x.from == from && x.at == at)
        });
    }
}

/// `{{A,B},C}` (kept nested by tmux after `{[{A,B},D],C}` loses D): each
/// divider's resize target moves that divider.
#[test]
fn nested_divider_targets_move_their_border() {
    let server = tmux_or_skip!();
    let mut c = server.attach();
    let a = c.first_pane();
    c.split(a, true);
    let d = c.split(a, false);
    c.split(a, true);
    c.send(&kill_pane(d));
    c.wait_for("{{A,B},C}", TIMEOUT, |c| {
        matches!(c.layout(), LayoutNode::Row { ref children, .. }
            if matches!(children[0], LayoutNode::Row { .. }))
    });
    let layout = c.layout();
    let outer = layout.dividers()[0];
    let inner = layout.dividers()[1];
    assert!(outer.resize.unwrap().after, "{layout:?}");
    c.drag(&outer, outer.at + 5);
    // The outer move rescales the inner row; drag its divider as it is now.
    let inner_now = c
        .layout()
        .dividers()
        .into_iter()
        .find(|x| x.at != outer.at + 5)
        .unwrap_or_else(|| panic!("inner divider in {:?}", c.layout()));
    assert!(!inner.resize.unwrap().after);
    c.drag(&inner_now, inner_now.at - 3);
    assert_eq!(
        c.layout().dividers()[0].at,
        outer.at + 5,
        "outer stayed: {:?}",
        c.layout()
    );
}

#[test]
fn output_survives_reattach() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();
    client.run(pane, "echo MARK_$((6*7))");
    client.wait_output(pane, b"MARK_42");
    drop(client);

    let fresh = server.attach();
    assert_eq!(fresh.first_pane(), pane);
    let seed = fresh.seed(pane);
    assert!(
        contains(&seed, b"MARK_42"),
        "seed lacks the marker: {:?}",
        String::from_utf8_lossy(&seed)
    );
}

#[test]
fn bracketed_paste_bytes_pass_through() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();
    // No echo: the tty's own `^[` echo would match without cat.
    client.run(
        pane,
        "printf '\\033[?2004h'; stty -echo; echo GO_$((1+1)); cat -v",
    );
    client.wait_output(pane, b"GO_2");
    client.keys(pane, b"\x1b[200~x\x1b[201~\r");
    client.wait_output(pane, b"^[[200~x^[[201~");
}

#[test]
fn seed_alternate_screen_pane() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();
    // `%s` keeps the markers out of the echoed command line.
    client.run(
        pane,
        "printf 'normal-%s\\n' marker; printf '\\033[?1049h\\033[Halt-%s' marker; sleep 30",
    );
    client.wait_output(pane, b"alt-marker");

    let fresh = server.attach();
    let seed = fresh.seed(pane);
    let text = String::from_utf8_lossy(&seed);
    let switch = find(&seed, b"\x1b[?1049h")
        .unwrap_or_else(|| panic!("seed never enters the alternate screen: {text:?}"));
    let (normal, alternate) = seed.split_at(switch);
    assert!(contains(normal, b"normal-marker"), "{text:?}");
    assert!(!contains(normal, b"alt-marker"), "{text:?}");
    assert!(contains(alternate, b"alt-marker"), "{text:?}");
    assert!(!contains(alternate, b"normal-marker"), "{text:?}");
}

#[test]
fn seed_batch_is_atomic_under_output() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();
    let stop = format!("/tmp/xorp-stop-{}-{}", std::process::id(), server.n);
    let _ = std::fs::remove_file(&stop);
    let _cleanup = Cleanup(&stop);
    client.run(
        pane,
        &format!(
            "i=0; while [ ! -e {stop} ]; do printf 'x%d\\n' $i; i=$((i+1)); done; echo END_$((2+3))"
        ),
    );
    client.wait_output(pane, b"x100\r\n");

    // Several fresh clients attach while the loop prints; each must see the
    // loop's output go on live after its seed. The latency lets output reach
    // the client between the list-panes reply and the seed batch, as it
    // does over SSH.
    let mut fresh = Vec::new();
    for ms in [0, 20, 50, 20, 50] {
        let mut c = server.attach_with_latency(Duration::from_millis(ms));
        let seeded = c.output(pane).len();
        c.wait_for("live counters after the seed", TIMEOUT, |c| {
            c.output(pane).len() > seeded + 1000
        });
        fresh.push(c);
    }
    std::fs::write(&stop, b"").unwrap();
    for c in &mut fresh {
        c.wait_output(pane, b"END_5");
        check_counters(c, pane);
        check_batch_uninterrupted(c);
    }
}

/// tmux wrote no `%output` inside the seed batch (from the modes reply's
/// `%begin` to the last capture's `%end`): it ran the batch's commands
/// without reading pane output in between.
fn check_batch_uninterrupted(c: &Client) {
    let lines: Vec<&[u8]> = c.raw.split(|b| *b == b'\n').collect();
    // The modes reply: 18 numbers, as `command::pane_modes` asks for (the
    // last is empty on tmux without `bracket_paste_flag`). The batch is that
    // reply and the two captures (`seed::SEED_CAPTURES`), as `client.rs`
    // sends them: 3 replies in all.
    let modes = lines
        .iter()
        .position(|l| {
            let fields: Vec<&[u8]> = l.split(|b| *b == b' ').collect();
            fields.len() == 18
                && fields
                    .iter()
                    .enumerate()
                    .all(|(i, f)| (i == 17 || !f.is_empty()) && f.iter().all(u8::is_ascii_digit))
        })
        .expect("a modes reply in the raw stream");
    assert!(
        modes > 0 && lines[modes - 1].starts_with(b"%begin "),
        "the modes reply is not inside a block"
    );
    let mut closes = 0;
    for line in &lines[modes..] {
        assert!(
            !line.starts_with(b"%output "),
            "tmux wrote pane output inside the seed batch: {:?}",
            String::from_utf8_lossy(line)
        );
        if line.starts_with(b"%end ") || line.starts_with(b"%error ") {
            closes += 1;
            if closes == 3 {
                return;
            }
        }
    }
    panic!("the seed batch never finished");
}

/// The pane's seed and live output, escapes removed, hold one gap-free,
/// duplicate-free run of `x{n}` lines.
fn check_counters(c: &Client, pane: PaneId) {
    let seed = c.seed(pane);
    let all = strip_escapes(c.output(pane));
    let text = String::from_utf8_lossy(&all).replace('\r', "");
    let counters: Vec<&str> = text
        .lines()
        .skip_while(|l| !is_counter(l))
        .take_while(|l| !l.starts_with("END_"))
        .collect();
    let seed_lines = String::from_utf8_lossy(&strip_escapes(&seed))
        .replace('\r', "")
        .lines()
        .filter(|l| is_counter(l))
        .count();
    assert!(
        seed_lines > 0 && counters.len() > seed_lines,
        "want counters in the seed and after it: {seed_lines} in the seed, {} in all",
        counters.len()
    );
    let mut prev: Option<u64> = None;
    for (i, line) in counters.iter().enumerate() {
        let around = &counters[i.saturating_sub(3)..(i + 3).min(counters.len())];
        let n = line
            .strip_prefix('x')
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or_else(|| {
                panic!("line {i} ({seed_lines} from the seed) is not a counter: {around:?}")
            });
        if let Some(p) = prev {
            assert_eq!(
                n,
                p + 1,
                "counter {i} breaks the sequence ({seed_lines} from the seed): {around:?}"
            );
        }
        prev = Some(n);
    }
}

fn is_counter(line: &str) -> bool {
    line.strip_prefix('x')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[test]
fn mouse_modes_seeded() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();
    client.run(
        pane,
        "printf '\\033[?1000h\\033[?1006h'; echo MOUSE_$((3*3))",
    );
    client.wait_output(pane, b"MOUSE_9");

    let fresh = server.attach();
    let seed = fresh.seed(pane);
    let text = String::from_utf8_lossy(&seed);
    assert!(contains(&seed, b"\x1b[?1000h"), "{text:?}");
    assert!(contains(&seed, b"\x1b[?1006h"), "{text:?}");
    assert!(!contains(&seed, b"\x1b[?1003h"), "{text:?}");
}

#[test]
fn bracketed_paste_seeded() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();
    client.run(pane, "printf '\\033[?2004h'; echo PASTE_$((2*3))");
    client.wait_output(pane, b"PASTE_6");

    let fresh = server.attach();
    let seed = fresh.seed(pane);
    let text = String::from_utf8_lossy(&seed);
    assert!(contains(&seed, b"\x1b[?2004h"), "{text:?}");
    assert!(!contains(&seed, b"\x1b[?2004l"), "{text:?}");
    drop(fresh);

    // Off is seeded off: tmux said so, rather than leaving it unknown.
    client.run(pane, "printf '\\033[?2004l'; echo PASTE_$((2*4))");
    client.wait_output(pane, b"PASTE_8");
    let fresh = server.attach();
    let seed = fresh.seed(pane);
    let text = String::from_utf8_lossy(&seed);
    assert!(contains(&seed, b"\x1b[?2004l"), "{text:?}");
    assert!(!contains(&seed, b"\x1b[?2004h"), "{text:?}");
}

#[test]
fn last_pane_exit_ends_session() {
    let server = tmux_or_skip!();
    let mut client = server.attach();
    let pane = client.first_pane();
    client.run(pane, "exit");
    client.wait_for("Exit", TIMEOUT, |c| {
        c.events.iter().any(|e| matches!(e, ClientEvent::Exit(_)))
    });
    // Versions differ in what comes before `%exit` (3.8a sends nothing
    // else; 3.5a differs during attach), so only `Exit` being last is
    // pinned: the app treats it as "session ended".
    assert!(
        matches!(client.events.last(), Some(ClientEvent::Exit(_))),
        "{}",
        client.describe()
    );
}

#[test]
fn attach_creates_session_when_no_server() {
    let Some(server) = Server::none() else {
        eprintln!("skipping: tmux not installed");
        return;
    };
    // The app's first attach: `-C new-session -A -s xorp` starts the server
    // and the session.
    let client = server.attach();
    assert_eq!(client.control.windows().len(), 1, "{}", client.describe());
    assert_eq!(client.panes().len(), 1);
    assert!(!client.output(client.first_pane()).is_empty());
}
