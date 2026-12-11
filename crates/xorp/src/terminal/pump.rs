//! Output pump batching: one UI update per burst of PTY output.

use async_channel::{Receiver, TryRecvError};
use xorp_ssh::PtyEvent;

const SESSION_ENDED: &str = "session ended";

/// Everything that arrived since the last batch.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// All pending output, in order.
    pub data: Vec<u8>,
    /// Set once the session is over, with the reason to show.
    pub closed: Option<String>,
}

/// Wait for the next event, then drain every chunk already queued behind it
/// without waiting again, so a flood of output costs one model update and
/// one repaint rather than one per chunk. Stops at the close event.
pub async fn next_batch(rx: &Receiver<PtyEvent>) -> Batch {
    let mut batch = Batch::default();
    let mut event = rx.recv().await.ok();
    loop {
        match event {
            Some(PtyEvent::Data(bytes)) => batch.data.extend_from_slice(&bytes),
            Some(PtyEvent::Closed { reason, .. }) => {
                batch.closed = Some(reason.unwrap_or_else(|| SESSION_ENDED.into()));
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
}
