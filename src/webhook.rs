//! Central `/webhook` endpoint (axum).
//!
//! The RAW body is verified with HMAC-SHA256 BEFORE any JSON parsing —
//! altering a single byte (even whitespace) must invalidate the signature.

use crate::bus::{Bus, BusMsg};
use crate::db::Db;
use crate::github::{parse_event, verify_signature};
use crate::umf::create_envelope;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use serde_json::Value;

/// Shared state for the webhook axum router.
#[derive(Clone)]
pub struct WebhookState {
    pub secret: String,
    pub db: Db,
    pub bus: Bus,
}

/// Build the axum router exposing `POST /webhook`.
pub fn router(state: WebhookState) -> Router {
    Router::new()
        .route("/webhook", post(handle))
        .layer(DefaultBodyLimit::max(25 * 1024 * 1024))
        .with_state(state)
}

async fn handle(
    State(st): State<WebhookState>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let sig = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_signature(st.secret.as_bytes(), &body, sig) {
        tracing::warn!("[webhook] rejected: bad signature");
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"ok": false})),
        );
    }
    let event = headers
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if event == "ping" {
        return (StatusCode::OK, Json(serde_json::json!({"ok": true})));
    }
    let delivery = headers
        .get("x-github-delivery")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"ok": false})),
            )
        }
    };
    let Some(ev) = parse_event(&event, &payload) else {
        return (
            StatusCode::OK,
            Json(serde_json::json!({"ok": true, "ignored": true})),
        );
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if !delivery.is_empty() {
        // ponytail: at-most-once claim before dispatch; a crash between this insert and bus send loses that delivery, use a transactional outbox if that matters.
        // Atomic claim: two concurrent copies of the same delivery cannot both route.
        match sqlx::query(
            "INSERT OR IGNORE INTO deliveries(delivery_id, received_at) VALUES(?1, ?2)",
        )
        .bind(&delivery)
        .bind(now)
        .execute(&st.db)
        .await
        {
            Ok(r) if r.rows_affected() == 0 => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({"ok": true, "duplicate": true})),
                )
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("[webhook] delivery claim failed: {e}"),
        }
    }
    // Cache the repo row (best effort) so filters resolve by id.
    if let Err(e) =
        sqlx::query("INSERT OR IGNORE INTO github_repos(repo_id, full_name) VALUES(?1, ?2)")
            .bind(ev.repo_id)
            .bind(&ev.repo_full_name)
            .execute(&st.db)
            .await
    {
        tracing::warn!("[webhook] repo cache write failed: {e}");
    }
    let targets = match crate::db::resolve_channels(&st.db, ev.kind, ev.repo_id).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("[webhook] routing query failed: {e}");
            if !delivery.is_empty() {
                let _ = sqlx::query("DELETE FROM deliveries WHERE delivery_id = ?1")
                    .bind(&delivery)
                    .execute(&st.db)
                    .await;
            }
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"ok": false})),
            );
        }
    };
    let mut dispatched = 0u32;
    for (channel_id, platform) in targets {
        let mut env = match create_envelope(crate::umf::EnvelopeParams {
            platform: "github".into(),
            channel_id,
            user_id: "github".into(),
            username: ev.author.clone(),
            avatar: None,
            kind: ev.kind.into(),
            title: Some(ev.title.clone()),
            text: ev.text.clone(),
            url: Some(ev.url.clone()),
            color: Some(ev.color),
        }) {
            Ok(e) => e,
            Err(_) => continue,
        };
        env.head.trace_path.push(platform.clone());
        if st
            .bus
            .send(BusMsg::Egress {
                target: platform,
                envelope: env,
            })
            .is_ok()
        {
            dispatched += 1;
        } else {
            if !delivery.is_empty() {
                let _ = sqlx::query("DELETE FROM deliveries WHERE delivery_id = ?1")
                    .bind(&delivery)
                    .execute(&st.db)
                    .await;
            }
            tracing::error!("[webhook] no bus receiver, returning 503 for retry");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"ok": false})),
            );
        }
    }
    if !delivery.is_empty() {
        if let Err(e) = sqlx::query("DELETE FROM deliveries WHERE received_at < ?1")
            .bind(now - 86_400)
            .execute(&st.db)
            .await
        {
            tracing::warn!("[webhook] delivery prune failed: {e}");
        }
    }
    tracing::info!(
        "[webhook] {} {} -> {} channel(s)",
        ev.repo_full_name,
        ev.kind,
        dispatched
    );
    (
        StatusCode::OK,
        Json(serde_json::json!({"ok": true, "dispatched": dispatched})),
    )
}
