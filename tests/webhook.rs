//! End-to-end webhook handler tests: auth, routing, dedupe.

use hmac::{Hmac, Mac};
use nyokot::bus::{new_bus, BusMsg};
use nyokot::command_exec::{handle_text, RepoSource, Role, Target};
use nyokot::db::{self, Db};
use nyokot::error::Result;
use nyokot::webhook::{router, WebhookState};
use sha2::Sha256;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

struct Fake;
impl RepoSource for Fake {
    fn list_repos(&self) -> impl std::future::Future<Output = Result<Vec<(i64, String)>>> + Send {
        std::future::ready(Ok(vec![(1, "Neko-Void-Linux/kasha".into())]))
    }
}

fn sign(secret: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

static CTR: AtomicU64 = AtomicU64::new(0);
async fn test_db() -> (Db, std::path::PathBuf) {
    let p = std::env::temp_dir().join(format!(
        "nyokot-webhook-test-{}-{}.db",
        std::process::id(),
        CTR.fetch_add(1, Ordering::Relaxed)
    ));
    let db = db::connect(&format!("sqlite:{}?mode=rwc", p.display()))
        .await
        .unwrap();
    (db, p)
}

struct Server {
    url: String,
    rx: tokio::sync::broadcast::Receiver<BusMsg>,
}

async fn start_with(db: Db, bus: nyokot::bus::Bus) -> String {
    let state = WebhookState {
        secret: "secret".into(),
        db,
        bus,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router(state)).await.unwrap();
    });
    format!("http://{addr}/webhook")
}

async fn start(db: Db) -> Server {
    let bus = new_bus();
    let rx = bus.subscribe();
    let url = start_with(db, bus).await;
    Server { url, rx }
}

fn pr_payload(repo: bool) -> String {
    if repo {
        serde_json::json!({
            "action": "opened",
            "repository": {"id": 1, "full_name": "Neko-Void-Linux/kasha"},
            "sender": {"login": "dev"},
            "pull_request": {
                "number": 3, "title": "Fix", "body": "body",
                "html_url": "https://x/3", "merged": false,
                "head": {"ref": "feat"}, "base": {"ref": "main"}
            }
        })
        .to_string()
    } else {
        serde_json::json!({
            "action": "opened",
            "sender": {"login": "dev"},
            "pull_request": {
                "number": 3, "title": "Fix", "body": "body",
                "html_url": "https://x/3", "merged": false
            }
        })
        .to_string()
    }
}

async fn post(
    client: &reqwest::Client,
    url: &str,
    sig: &str,
    event: &str,
    delivery: &str,
    body: &str,
) -> reqwest::Response {
    client
        .post(url)
        .header("x-hub-signature-256", sig)
        .header("x-github-event", event)
        .header("x-github-delivery", delivery)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn rejects_bad_signature_and_routes_signed_event_without_duplicates() {
    let (db, path) = test_db().await;
    {
        let target = Target {
            platform: "discord",
            guild_id: "g",
            channel_id: "A",
        };
        let r = handle_text(
            &db,
            &Fake,
            &["/".to_string()],
            &target,
            Role::Admin,
            "/connect -r kasha -n pr",
        )
        .await
        .unwrap();
        assert!(r.contains("Linked"), "{r}");
    }
    let srv = start(db.clone()).await;
    let client = reqwest::Client::new();
    let body = pr_payload(true);

    // Bad signature: 401 and no side effects.
    let res = post(&client, &srv.url, "sha256=00", "pull_request", "d1", &body).await;
    assert_eq!(res.status(), 401);
    assert_eq!(db::resolve_channels(&db, "pr", 1).await.unwrap().len(), 1);

    // Good signature: one dispatch to the linked channel.
    let sig = sign(b"secret", body.as_bytes());
    let res = post(&client, &srv.url, &sig, "pull_request", "d1", &body).await;
    assert_eq!(res.status(), 200);
    let json: serde_json::Value = res.json().await.unwrap();
    assert_eq!(json["dispatched"], 1, "{json}");
    let msg = tokio::time::timeout(Duration::from_millis(200), async {
        let mut rx = srv.rx;
        rx.recv().await
    })
    .await
    .unwrap()
    .unwrap();
    match msg {
        BusMsg::Egress { target, envelope } => {
            assert_eq!(target, "discord");
            assert!(envelope.body.title.unwrap().contains("[Open]"));
        }
    }

    // Same delivery id: acknowledged as duplicate, no second dispatch.
    let res = post(&client, &srv.url, &sig, "pull_request", "d1", &body).await;
    assert_eq!(res.status(), 200);
    let json: serde_json::Value = res.json().await.unwrap();
    assert_eq!(json["duplicate"], true, "{json}");
    std::fs::remove_file(path).ok();
}

#[tokio::test]
async fn ignores_event_without_repository() {
    let (db, path) = test_db().await;
    let srv = start(db).await;
    let client = reqwest::Client::new();
    let body = pr_payload(false);
    let sig = sign(b"secret", body.as_bytes());
    let res = post(&client, &srv.url, &sig, "pull_request", "d2", &body).await;
    assert_eq!(res.status(), 200);
    let json: serde_json::Value = res.json().await.unwrap();
    assert_eq!(json["ignored"], true, "{json}");
    std::fs::remove_file(path).ok();
}

#[tokio::test]
async fn returns_503_without_receivers_and_allows_retry() {
    let (db, path) = test_db().await;
    {
        let target = Target {
            platform: "discord",
            guild_id: "g",
            channel_id: "A",
        };
        handle_text(
            &db,
            &Fake,
            &["/".to_string()],
            &target,
            Role::Admin,
            "/connect -r kasha -n pr",
        )
        .await
        .unwrap();
    }
    let bus = new_bus();
    let url = start_with(db.clone(), bus.clone()).await;
    let client = reqwest::Client::new();
    let body = pr_payload(true);
    let sig = sign(b"secret", body.as_bytes());

    // No subscriber yet: 503 and the delivery is not claimed.
    let res = post(&client, &url, &sig, "pull_request", "d3", &body).await;
    assert_eq!(res.status(), 503);

    // Subscribe and retry the same delivery id: it dispatches once.
    let mut rx = bus.subscribe();
    let res = post(&client, &url, &sig, "pull_request", "d3", &body).await;
    assert_eq!(res.status(), 200);
    let json: serde_json::Value = res.json().await.unwrap();
    assert_eq!(json["dispatched"], 1, "{json}");
    let msg = tokio::time::timeout(Duration::from_millis(200), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(msg, BusMsg::Egress { .. }));
    std::fs::remove_file(path).ok();
}
