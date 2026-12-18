//! Regression: per-channel pacing must not block other channels.

use nyokot::notifier::{Deliver, Outbox};
use nyokot::umf::{create_envelope, EnvelopeParams};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn env(channel: &str, text: &str) -> nyokot::umf::Envelope {
    create_envelope(EnvelopeParams {
        platform: "discord".into(),
        channel_id: channel.into(),
        user_id: "u".into(),
        username: "dev".into(),
        avatar: None,
        kind: "pr".into(),
        title: None,
        text: text.into(),
        url: None,
        color: None,
    })
    .unwrap()
}

#[tokio::test]
async fn busy_channel_does_not_delay_other_channels() {
    let sent: Arc<Mutex<Vec<(String, Instant)>>> = Arc::new(Mutex::new(vec![]));
    let record = sent.clone();
    let deliver: Deliver = Arc::new(move |e| {
        let record = record.clone();
        Box::pin(async move {
            record
                .lock()
                .unwrap()
                .push((e.head.source.channel_id.clone(), Instant::now()));
            Ok(())
        })
    });
    let outbox = Outbox::spawn(Duration::from_secs(2), deliver);

    outbox.push(env("A", "a1")).await;
    outbox.push(env("A", "a2")).await; // A worker now sleeps 2s
    let start = Instant::now();
    outbox.push(env("B", "b1")).await;

    let mut got_b = false;
    for _ in 0..50 {
        if sent.lock().unwrap().iter().any(|(ch, _)| ch == "B") {
            got_b = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(got_b, "channel B was blocked by channel A");
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "B took too long: {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn shutdown_drains_and_rejects_new_messages() {
    let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![]));
    let record = sent.clone();
    let deliver: Deliver = Arc::new(move |e| {
        let record = record.clone();
        Box::pin(async move {
            record.lock().unwrap().push(e.body.text.clone());
            Ok(())
        })
    });
    let outbox = Outbox::spawn(Duration::ZERO, deliver);
    outbox.push(env("A", "queued")).await;
    outbox.shutdown(Duration::from_secs(1)).await;
    assert_eq!(sent.lock().unwrap().as_slice(), ["queued"]);

    let start = Instant::now();
    outbox.push(env("A", "after-close")).await;
    outbox.shutdown(Duration::from_secs(1)).await;
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "closed outbox must not wait or respawn"
    );
    assert_eq!(sent.lock().unwrap().as_slice(), ["queued"]);
}

#[tokio::test]
async fn retries_failed_delivery_once() {
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = attempts.clone();
    let deliver: Deliver = Arc::new(move |_e| {
        let count = count.clone();
        Box::pin(async move {
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                Err(nyokot::error::Error::Umf("transient".into()))
            } else {
                Ok(())
            }
        })
    });
    let outbox = Outbox::spawn(Duration::ZERO, deliver);
    outbox.push(env("A", "x")).await;
    outbox.shutdown(Duration::from_secs(1)).await;
    assert_eq!(
        attempts.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "expected one retry"
    );
}

#[tokio::test]
async fn paces_consecutive_messages_on_same_channel() {
    let times: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(vec![]));
    let record = times.clone();
    let deliver: Deliver = Arc::new(move |_e| {
        let record = record.clone();
        Box::pin(async move {
            record.lock().unwrap().push(Instant::now());
            Ok(())
        })
    });
    let outbox = Outbox::spawn(Duration::from_millis(200), deliver);
    outbox.push(env("A", "1")).await;
    outbox.push(env("A", "2")).await;
    outbox.shutdown(Duration::from_secs(2)).await;
    let t = times.lock().unwrap();
    assert_eq!(t.len(), 2);
    assert!(
        t[1].duration_since(t[0]) >= Duration::from_millis(150),
        "second message was not paced: {:?}",
        t[1].duration_since(t[0])
    );
}

#[tokio::test]
async fn paces_retry_after_failure() {
    let attempts: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(vec![]));
    let record = attempts.clone();
    let deliver: Deliver = Arc::new(move |_e| {
        let record = record.clone();
        Box::pin(async move {
            let n = {
                let mut v = record.lock().unwrap();
                v.push(Instant::now());
                v.len()
            };
            if n == 1 {
                Err(nyokot::error::Error::Umf("transient".into()))
            } else {
                Ok(())
            }
        })
    });
    let outbox = Outbox::spawn(Duration::from_millis(200), deliver);
    outbox.push(env("A", "x")).await;
    outbox.shutdown(Duration::from_secs(2)).await;
    let t = attempts.lock().unwrap();
    assert_eq!(t.len(), 2);
    assert!(
        t[1].duration_since(t[0]) >= Duration::from_millis(150),
        "retry was not paced: {:?}",
        t[1].duration_since(t[0])
    );
}
