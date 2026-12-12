//! Output pump batching: one UI update per burst of PTY output, with a yield
//! to the UI between updates so a flood cannot starve input and painting.

use std::future::Future;
use std::time::Duration;

use async_channel::{Receiver, TryRecvError};
use gpui::AsyncWindowContext;
use xorp_ssh::PtyEvent;

/// Banner text for an orderly end of the session.
pub const SESSION_ENDED: &str = "session ended";

/// Soft cap on one batch. Draining stops after the chunk that reaches it
/// (chunks are never split); the rest stays queued for the next batch.
pub const MAX_BATCH_BYTES: usize = 1 << 20;

/// Everything that arrived since the last batch.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// Pending output, in order.
    pub data: Vec<u8>,
    /// Set once the session is over, with the reason to show.
    pub closed: Option<String>,
}

/// Wait for the next event, then drain the chunks already queued behind it
/// without waiting again (up to `MAX_BATCH_BYTES`), so a flood of output
/// costs one model update and one repaint per batch rather than per chunk.
/// Stops at the close event, which is always reported after earlier data.
pub async fn next_batch(rx: &Receiver<PtyEvent>) -> Batch {
    let mut batch = Batch::default();
    let mut event = rx.recv().await.ok();
    loop {
        match event {
            Some(PtyEvent::Data(bytes)) => {
                batch.data.extend_from_slice(&bytes);
                if batch.data.len() >= MAX_BATCH_BYTES {
                    return batch;
                }
            }
            Some(PtyEvent::Closed {
                exit_status,
                reason,
            }) => {
                batch.closed = Some(closed_reason(exit_status, reason));
                return batch;
            }
            // Senders gone without a close event: treat as an orderly end.
            None => {
                batch.closed = Some(SESSION_ENDED.into());
                return batch;
            }
        }
        event = match rx.try_recv() {
            Ok(e) => Some(e),
            Err(TryRecvError::Empty) => return batch,
            Err(TryRecvError::Closed) => None,
        };
    }
}

/// What the Disconnected banner says: the channel's reason if it gave one,
/// else "session ended", with a non-zero exit status appended.
fn closed_reason(exit_status: Option<u32>, reason: Option<String>) -> String {
    match (reason.filter(|r| !r.is_empty()), exit_status) {
        (Some(reason), _) => reason,
        (None, Some(code)) if code != 0 => format!("{SESSION_ENDED} (exit {code})"),
        (None, _) => SESSION_ENDED.into(),
    }
}

/// The pump loop: batch, `apply` (returns `false` once the consumer is
/// gone), then await `yield_to_ui` before the next batch. `recv` resolves
/// immediately while output is queued and the GPUI executor has no
/// cooperative budget, so without the yield a flood would never let a frame
/// or an input event through.
pub async fn run_pump<Y: Future<Output = ()>>(
    rx: &Receiver<PtyEvent>,
    mut apply: impl FnMut(Batch) -> bool,
    mut yield_to_ui: impl FnMut() -> Y,
) {
    loop {
        let batch = next_batch(rx).await;
        let closed = batch.closed.is_some();
        if !apply(batch) || closed {
            return;
        }
        yield_to_ui().await;
    }
}

/// Upper bound on the wait for a frame, so output keeps flowing while the
/// window is hidden and the display link is paused.
const FRAME_WAIT_FALLBACK: Duration = Duration::from_millis(16);

/// Wait until the next frame has started (so the batch just applied gets
/// painted, and input queued meanwhile is handled), or `FRAME_WAIT_FALLBACK`,
/// whichever comes first. Paces the pump at the display rate during a flood.
pub async fn yield_to_ui(mut cx: AsyncWindowContext) {
    let (tx, rx) = async_channel::bounded::<()>(1);
    let frame_tx = tx.clone();
    let scheduled = cx.update(|window, _| {
        window.on_next_frame(move |_, _| {
            let _ = frame_tx.try_send(());
        });
    });
    if scheduled.is_err() {
        return; // window gone; the next apply fails and stops the pump
    }
    let timer = cx.background_executor().timer(FRAME_WAIT_FALLBACK);
    let _fallback = cx.background_executor().spawn(async move {
        timer.await;
        let _ = tx.try_send(());
    });
    let _ = rx.recv().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    fn data(s: &str) -> PtyEvent {
        PtyEvent::Data(s.as_bytes().to_vec())
    }

    #[test]
    fn drains_all_pending_chunks_into_one_batch() {
        let (tx, rx) = async_channel::unbounded();
        for chunk in ["a", "bc", "def"] {
            tx.try_send(data(chunk)).unwrap();
        }
        let batch = block_on(next_batch(&rx));
        assert_eq!(batch.data, b"abcdef");
        assert_eq!(batch.closed, None);
        assert!(rx.is_empty());

        tx.try_send(data("g")).unwrap();
        assert_eq!(block_on(next_batch(&rx)).data, b"g");
    }

    #[test]
    fn close_ends_the_batch_with_its_reason() {
        let (tx, rx) = async_channel::unbounded();
        tx.try_send(data("bye")).unwrap();
        tx.try_send(PtyEvent::Closed {
            exit_status: None,
            reason: Some("connection reset".into()),
        })
        .unwrap();
        let batch = block_on(next_batch(&rx));
        assert_eq!(batch.data, b"bye");
        assert_eq!(batch.closed.as_deref(), Some("connection reset"));
    }

    #[test]
    fn orderly_close_and_dropped_sender_say_session_ended() {
        let (tx, rx) = async_channel::unbounded();
        tx.try_send(PtyEvent::Closed {
            exit_status: Some(0),
            reason: None,
        })
        .unwrap();
        assert_eq!(
            block_on(next_batch(&rx)).closed.as_deref(),
            Some(SESSION_ENDED)
        );

        let (tx, rx) = async_channel::unbounded::<PtyEvent>();
        tx.try_send(data("x")).unwrap();
        drop(tx);
        let batch = block_on(next_batch(&rx));
        assert_eq!(batch.data, b"x");
        assert_eq!(batch.closed.as_deref(), Some(SESSION_ENDED));
    }

    #[test]
    fn nonzero_exit_status_is_shown() {
        let (tx, rx) = async_channel::unbounded();
        tx.try_send(PtyEvent::Closed {
            exit_status: Some(130),
            reason: None,
        })
        .unwrap();
        assert_eq!(
            block_on(next_batch(&rx)).closed.as_deref(),
            Some("session ended (exit 130)")
        );
    }

    #[test]
    fn empty_reason_says_session_ended() {
        let (tx, rx) = async_channel::unbounded();
        tx.try_send(PtyEvent::Closed {
            exit_status: None,
            reason: Some(String::new()),
        })
        .unwrap();
        assert_eq!(
            block_on(next_batch(&rx)).closed.as_deref(),
            Some(SESSION_ENDED)
        );
    }

    #[test]
    fn waits_for_output_before_returning() {
        let (tx, rx) = async_channel::unbounded();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .unwrap();
        rt.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            tx.send(data("late")).await.unwrap();
        });
        assert_eq!(rt.block_on(next_batch(&rx)).data, b"late");
    }

    #[test]
    fn next_batch_respects_byte_cap() {
        const CHUNK: usize = 64 * 1024;
        let chunks = 3 * MAX_BATCH_BYTES / CHUNK;
        let (tx, rx) = async_channel::unbounded();
        for i in 0..chunks {
            tx.try_send(PtyEvent::Data(vec![i as u8; CHUNK])).unwrap();
        }
        let mut seen = Vec::new();
        while seen.len() < chunks * CHUNK {
            let batch = block_on(next_batch(&rx));
            assert!(!batch.data.is_empty());
            assert!(batch.data.len() <= MAX_BATCH_BYTES + CHUNK);
            assert_eq!(batch.data.len() % CHUNK, 0, "a chunk was split");
            seen.extend(batch.data);
        }
        assert!(rx.is_empty());
        let expected: Vec<u8> = (0..chunks).flat_map(|i| vec![i as u8; CHUNK]).collect();
        assert!(seen == expected, "chunks reordered or lost");
    }

    #[test]
    fn next_batch_keeps_order_and_closed_last() {
        let (tx, rx) = async_channel::unbounded();
        let big = vec![b'x'; MAX_BATCH_BYTES];
        tx.try_send(PtyEvent::Data(big.clone())).unwrap();
        tx.try_send(data("tail")).unwrap();
        tx.try_send(PtyEvent::Closed {
            exit_status: Some(0),
            reason: None,
        })
        .unwrap();
        let first = block_on(next_batch(&rx));
        assert_eq!(first.data, big);
        assert_eq!(first.closed, None, "close jumped ahead of queued data");
        let second = block_on(next_batch(&rx));
        assert_eq!(second.data, b"tail");
        assert_eq!(second.closed.as_deref(), Some(SESSION_ENDED));
    }

    #[test]
    fn pump_yields_between_batches_under_continuous_output() {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (tx, rx) = async_channel::bounded(256);
        let stop = Arc::new(AtomicBool::new(false));
        let producer = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if tx.send_blocking(data("y\n")).is_err() {
                        break;
                    }
                }
            })
        };
        let log = Rc::new(RefCell::new(Vec::new()));
        let (apply_log, yield_log) = (log.clone(), log.clone());
        block_on(run_pump(
            &rx,
            move |batch| {
                assert!(!batch.data.is_empty());
                apply_log.borrow_mut().push("apply");
                apply_log.borrow().len() < 41
            },
            move || {
                yield_log.borrow_mut().push("yield");
                async {}
            },
        ));
        stop.store(true, Ordering::Relaxed);
        drop(rx);
        producer.join().unwrap();
        let log = log.borrow();
        // 21 batches applied (the last one stops the pump), a yield between each.
        assert_eq!(log.len(), 41);
        assert!(
            log.iter()
                .enumerate()
                .all(|(i, e)| *e == if i % 2 == 0 { "apply" } else { "yield" }),
            "{log:?}"
        );
    }
}
