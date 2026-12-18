//! Generic HTTP egress shim for Stoat and Fluxer.
//!
//! Ingress pending platform gateway docs; outbound delivery POSTs
//! `{text,title,url}` to `{BASE}/channels/{id}/messages` with
//! `Authorization: Bot <token>`. If the real API shape differs, only `post` changes.

use super::Adapter;
use crate::command_exec::{handle_text, RepoSource, Role, Target};
use crate::db::Db;
use crate::error::{Error, Result};
use crate::notifier::{Deliver, Outbox};
use crate::umf::Envelope;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// HTTP egress adapter for a platform without gateway ingress yet.
pub struct HttpShimAdapter {
    platform: &'static str,
    token: Option<String>,
    base_url: String,
    prefixes: Vec<String>,
    db: Db,
    notify_interval: Duration,
    http: reqwest::Client,
    outbox: Mutex<Option<Outbox>>,
}

impl HttpShimAdapter {
    /// Build the adapter; `base_url` is trimmed of trailing slashes.
    #[must_use]
    pub fn new(
        platform: &'static str,
        token: Option<String>,
        base_url: &str,
        prefixes: Vec<String>,
        db: Db,
        notify_interval: Duration,
    ) -> Self {
        Self {
            platform,
            token,
            base_url: base_url.trim_end_matches('/').to_string(),
            prefixes,
            db,
            notify_interval,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .connect_timeout(Duration::from_secs(5))
                .build()
                .expect("reqwest client builder"),
            outbox: Mutex::new(None),
        }
    }

    /// Ingress entry point: the platform gateway calls this per inbound
    /// message once the gateway API is confirmed. (Covered by tests.)
    pub async fn inbound_text<S: RepoSource>(
        &self,
        gh: &S,
        guild_id: &str,
        channel_id: &str,
        role: Role,
        text: &str,
    ) -> Option<String> {
        let target = Target {
            platform: self.platform,
            guild_id,
            channel_id,
        };
        handle_text(&self.db, gh, &self.prefixes, &target, role, text).await
    }
}

// ponytail: provisional Stoat/Fluxer payload and URL shape until public API docs; only post() changes.
async fn post(http: &reqwest::Client, token: &str, url: &str, env: &Envelope) -> Result<()> {
    let res = http
        .post(url)
        .header("Authorization", format!("Bot {token}"))
        .json(&serde_json::json!({
            "text": env.body.text,
            "title": env.body.title,
            "url": env.body.url,
        }))
        .send()
        .await?;
    if !res.status().is_success() {
        return Err(Error::HttpStatus(res.status().as_u16()));
    }
    Ok(())
}

impl Adapter for HttpShimAdapter {
    fn platform_name(&self) -> &'static str {
        self.platform
    }

    async fn start(&self) -> Result<()> {
        let Some(token) = self.token.clone() else {
            tracing::warn!("{}_TOKEN not set — adapter disabled.", self.platform);
            return Ok(());
        };
        // Egress path is live; ingress gateway wiring awaits platform docs.
        tracing::warn!(
            "[{}] live ingress pending API docs; egress delivery active.",
            self.platform
        );
        let base_url = self.base_url.clone();
        let http = self.http.clone();
        let deliver: Deliver = Arc::new(move |env: Envelope| {
            let (token, base_url, http) = (token.clone(), base_url.clone(), http.clone());
            Box::pin(async move {
                let url = format!(
                    "{}/channels/{}/messages",
                    base_url, env.head.source.channel_id
                );
                post(&http, &token, &url, &env).await
            })
        });
        *self.outbox.lock().expect("outbox mutex poisoned") =
            Some(Outbox::spawn(self.notify_interval, deliver));
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        let outbox = self.outbox.lock().expect("outbox mutex poisoned").take();
        if let Some(o) = outbox {
            o.shutdown(Duration::from_secs(5)).await;
        }
        tracing::info!("[{}] stopped", self.platform);
        Ok(())
    }

    async fn process_egress(&self, envelope: &Envelope) -> Result<()> {
        let outbox = self.outbox.lock().expect("outbox mutex poisoned").clone();
        match outbox {
            Some(o) => o.push(envelope.clone()).await,
            None => tracing::warn!("[{}] egress with no outbox (not started?)", self.platform),
        }
        Ok(())
    }
}
