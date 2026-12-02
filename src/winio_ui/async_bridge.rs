//! Async bridge between background `compio::runtime::spawn_blocking` / worker
//! threads and `winio`'s single-threaded Elm `ComponentSender`.

use std::time::Duration;

use futures::{StreamExt, channel::mpsc};
use winio::prelude::*;

/// Channel-backed bridge that allows `Send` background tasks and timers to post
/// strongly-typed messages directly into a `!Send` `winio` `ComponentSender`
/// without polling.
pub struct UiAsyncBridge<M> {
    tx: mpsc::UnboundedSender<M>,
    rx: mpsc::UnboundedReceiver<M>,
}

impl<M> Default for UiAsyncBridge<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M> UiAsyncBridge<M> {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded();
        Self { tx, rx }
    }

    pub fn sender(&self) -> mpsc::UnboundedSender<M> {
        self.tx.clone()
    }

    /// Drives incoming messages into `sender.post(...)` forever. Intended to be
    /// joined inside `Component::start` (cancel-safe across `start` re-entries).
    pub async fn drive<C>(&mut self, sender: &ComponentSender<C>) -> !
    where
        C: Component<Message = M>,
    {
        while let Some(msg) = self.rx.next().await {
            sender.post(msg);
        }
        std::future::pending().await
    }
}

/// Runs a blocking closure on `compio`'s blocking thread pool (no ad-hoc
/// `std::thread::spawn`) and posts its result back to the UI component.
pub fn spawn_blocking_msg<M, F>(tx: mpsc::UnboundedSender<M>, work: F)
where
    M: Send + 'static,
    F: FnOnce() -> M + Send + 'static,
{
    compio::runtime::spawn(async move {
        if let Ok(msg) = compio::runtime::spawn_blocking(work).await {
            let _ = tx.unbounded_send(msg);
        }
    })
    .detach();
}

/// Posts `msg` after `delay` on the `compio` timer wheel.
pub fn spawn_delayed_msg<M>(tx: mpsc::UnboundedSender<M>, delay: Duration, msg: M)
where
    M: 'static,
{
    compio::runtime::spawn(async move {
        compio::time::sleep(delay).await;
        let _ = tx.unbounded_send(msg);
    })
    .detach();
}
