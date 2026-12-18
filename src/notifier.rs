//! Per-channel paced outbound queue (proactive rate-limit defense).
//!
//! Discord allows ~5 msgs / 5s per channel (50 req/s global); bursting past
//! it earns 429s or worse. Every adapter funnels egress through an `Outbox`
//! that enforces a minimum interval between sends on the same channel,
//! with one independent task per channel so a busy channel cannot delay others.

use crate::error::Result;
use crate::umf::Envelope;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};

pub type Deliver =
    Arc<dyn Fn(Envelope) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync>;

struct State {
    closed: bool,
    next_id: u64,
    channels: HashMap<String, (u64, mpsc::UnboundedSender<Envelope>)>,
}

struct Inner {
    state: Mutex<State>,
    active: AtomicUsize,
    done: Notify,
}

#[derive(Clone)]
pub struct Outbox {
    inner: Arc<Inner>,
    interval: Duration,
    deliver: Deliver,
}

impl Outbox {
    pub fn spawn(interval: Duration, deliver: Deliver) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    closed: false,
                    next_id: 0,
                    channels: HashMap::new(),
                }),
                active: AtomicUsize::new(0),
                done: Notify::new(),
            }),
            interval,
            deliver,
        }
    }

    /// Enqueue an egress envelope without blocking the caller.
    pub async fn push(&self, env: Envelope) {
        let ch = env.head.source.channel_id.clone();
        if ch.is_empty() {
            tracing::error!("[outbox] envelope without channel id, dropping egress");
            return;
        }
        let mut state = self.inner.state.lock().expect("outbox mutex poisoned");
        if state.closed {
            tracing::warn!("[outbox] closed, dropping egress");
            return;
        }
        if let Some((_, tx)) = state.channels.get(&ch) {
            if tx.send(env).is_err() {
                tracing::error!("[outbox] channel queue closed, dropping egress");
            }
            return;
        }
        let id = state.next_id;
        state.next_id += 1;
        // ponytail: unbounded per-channel queue; bounded memory needs a drop/backpressure policy, upgrade if inbound rate exceeds outbound pacing for long periods.
        let (tx, mut rx) = mpsc::unbounded_channel::<Envelope>();
        if tx.send(env).is_err() {
            tracing::error!("[outbox] channel queue closed, dropping egress");
            return;
        }
        state.channels.insert(ch.clone(), (id, tx));
        self.inner.active.fetch_add(1, Ordering::AcqRel);
        let interval = self.interval;
        let deliver = self.deliver.clone();
        let inner = self.inner.clone();
        drop(state);
        tokio::spawn(async move {
            let mut last: Option<Instant> = None;
            let idle = (interval * 10).max(Duration::from_secs(1));
            loop {
                match tokio::time::timeout(idle, rx.recv()).await {
                    Ok(Some(env)) => send_paced(&deliver, interval, &mut last, env).await,
                    Ok(None) => break,
                    Err(_) => {
                        let removed = {
                            let mut state = inner.state.lock().expect("outbox mutex poisoned");
                            let mine = state.channels.get(&ch).is_some_and(|(cid, _)| *cid == id);
                            if mine {
                                state.channels.remove(&ch);
                            }
                            mine
                        };
                        if !removed {
                            continue;
                        }
                        while let Ok(env) = rx.try_recv() {
                            send_paced(&deliver, interval, &mut last, env).await;
                        }
                        break;
                    }
                }
            }
            inner.active.fetch_sub(1, Ordering::AcqRel);
            inner.done.notify_one();
        });
    }

    /// Stop accepting messages and wait up to `timeout` for queued sends.
    pub async fn shutdown(&self, timeout: Duration) {
        {
            let mut state = self.inner.state.lock().expect("outbox mutex poisoned");
            state.closed = true;
            state.channels.clear();
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.inner.done.notified();
            if self.inner.active.load(Ordering::Acquire) == 0 {
                break;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                tracing::warn!("[outbox] drain timed out, dropping queued egress");
                break;
            }
        }
    }
}

async fn send_paced(
    deliver: &Deliver,
    interval: Duration,
    last: &mut Option<Instant>,
    env: Envelope,
) {
    if let Some(t) = *last {
        let wait = interval.saturating_sub(t.elapsed());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
    *last = Some(Instant::now());
    if let Err(e) = deliver(env.clone()).await {
        tracing::warn!("[outbox] send failed, retrying once: {e}");
        if let Some(t) = *last {
            let wait = interval.saturating_sub(t.elapsed());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        *last = Some(Instant::now());
        if let Err(e) = deliver(env).await {
            tracing::error!("[outbox] send failed after retry: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::umf::{create_envelope, EnvelopeParams};

    fn ok_deliver() -> Deliver {
        Arc::new(|_| Box::pin(async { Ok(()) }))
    }

    fn env(channel: &str) -> Envelope {
        create_envelope(EnvelopeParams {
            platform: "discord".into(),
            channel_id: channel.into(),
            user_id: "u".into(),
            username: "dev".into(),
            avatar: None,
            kind: "pr".into(),
            title: None,
            text: "x".into(),
            url: None,
            color: None,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn channel_ids_are_unique() {
        let outbox = Outbox::spawn(Duration::ZERO, ok_deliver());
        outbox.push(env("A")).await;
        outbox.push(env("B")).await;
        let ids: Vec<u64> = {
            let state = outbox.inner.state.lock().expect("outbox mutex poisoned");
            assert_eq!(state.channels.len(), 2);
            state.channels.values().map(|(id, _)| *id).collect()
        };
        assert_ne!(ids[0], ids[1]);
        outbox.shutdown(Duration::from_secs(1)).await;
    }

    #[tokio::test]
    async fn idle_worker_is_evicted() {
        let outbox = Outbox::spawn(Duration::from_millis(200), ok_deliver());
        outbox.push(env("A")).await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(outbox.inner.active.load(Ordering::Acquire), 1);
        assert_eq!(
            outbox
                .inner
                .state
                .lock()
                .expect("outbox mutex poisoned")
                .channels
                .len(),
            1
        );
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(outbox.inner.active.load(Ordering::Acquire), 0);
        assert!(outbox
            .inner
            .state
            .lock()
            .expect("outbox mutex poisoned")
            .channels
            .is_empty());
        outbox.shutdown(Duration::from_secs(1)).await;
    }
}
