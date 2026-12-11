//! The shared tokio runtime that drives SSH I/O off the GPUI main thread.

use std::sync::OnceLock;

use tokio::runtime::{Builder, Runtime};

const WORKER_THREADS: usize = 2;

/// A multi-thread runtime, built on first use. Results come back to GPUI
/// through channels awaited inside `cx.spawn`.
pub fn tokio() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(WORKER_THREADS)
            .thread_name("xorp-tokio")
            .enable_all()
            .build()
            .expect("failed to build the tokio runtime")
    })
}
