//! Regression: a broadcast lag must not kill an adapter egress loop.

use nyokot::adapters::{egress_loop, Adapter};
use nyokot::bus::{new_bus, BusMsg};
use nyokot::error::Result;
use nyokot::umf::{create_envelope, Envelope, EnvelopeParams};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Recorder {
    seen: Arc<Mutex<Vec<String>>>,
}

impl Adapter for Recorder {
    fn platform_name(&self) -> &'static str {
        "discord"
    }
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn process_egress(&self, envelope: &Envelope) -> Result<()> {
        self.seen.lock().unwrap().push(envelope.body.text.clone());
        Ok(())
    }
}

fn env(text: &str) -> Envelope {
    create_envelope(EnvelopeParams {
        platform: "github".into(),
        channel_id: "A".into(),
        user_id: "u".into(),
        username: "dev".into(),
        avatar: None,
        kind: "pr".into(),
        title: Some("t".into()),
        text: text.into(),
        url: None,
        color: None,
    })
    .unwrap()
}

#[tokio::test]
async fn egress_loop_survives_broadcast_lag() {
    let bus = new_bus();
    let rx = bus.subscribe();
    let seen = Arc::new(Mutex::new(vec![]));
    let adapter = Arc::new(Recorder { seen: seen.clone() });
    let handle = tokio::spawn(egress_loop(adapter, rx));

    // Overflow the 1024-message broadcast buffer while the loop is busy.
    for i in 0..1300 {
        let _ = bus.send(BusMsg::Egress {
            target: "discord".into(),
            envelope: env(&format!("burst-{i}")),
        });
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = bus.send(BusMsg::Egress {
        target: "discord".into(),
        envelope: env("marker"),
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        seen.lock().unwrap().iter().any(|t| t == "marker"),
        "loop stopped after lag; saw {} messages",
        seen.lock().unwrap().len()
    );
    handle.abort();
}
