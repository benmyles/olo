//! OpenRouter through the pool against a fake API: API-key accounts,
//! key validation, the gateway route and failover on a refusal.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use olo_token_pool::{
    gateway::{self, Shared},
    model::{Provider, now},
    store::Saved,
    upstream::Upstreams,
};
use serde_json::{Value, json};

async fn serve(app: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    addr
}

fn bearer(h: &HeaderMap) -> String {
    h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("Bearer ").to_owned()
}

fn key_report(label: &str, used: f64, limit: f64) -> Value {
    json!({"data": {
        "label": label,
        "budgets": [{
            "scope": "api_key",
            "limit_usd": limit,
            "spend_usd": used,
            "remaining_usd": (limit - used).max(0.0),
            "reset_interval": "monthly",
            "resets_at": "2099-01-01T00:00:00.000Z"
        }],
        "free_model_daily_requests": {"used": 12, "limit": 50, "remaining": 38},
        "is_free_tier": false
    }})
}

#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn openrouter_key_added_served_and_failed_over() {
    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<(String, String)>>>);
    let seen = Seen::default();

    let key_route = {
        let seen = seen.clone();
        get(move |h: HeaderMap| {
            let seen = seen.clone();
            async move {
                let t = bearer(&h);
                seen.0.lock().unwrap().push((t.clone(), "/v1/key".into()));
                match t.as_str() {
                    "good-key" => axum::Json(key_report("team-key", 18.2, 50.0)).into_response(),
                    "second-key" => axum::Json(key_report("second-label", 1.0, 100.0)).into_response(),
                    _ => (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": {"code": 401, "message": "bad key"}}))).into_response(),
                }
            }
        })
    };
    let messages_route = {
        let seen = seen.clone();
        post(move |h: HeaderMap, body: axum::body::Bytes| {
            let seen = seen.clone();
            async move {
                let _ = body;
                let t = bearer(&h);
                seen.0.lock().unwrap().push((t.clone(), "/v1/messages".into()));
                match t.as_str() {
                    "first-key" => Response::builder().status(429).header("retry-after", "120").body(Body::from("{\"error\":{\"message\":\"busy\"}}")).unwrap(),
                    "good-key" | "second-key" => Response::builder()
                        .header("content-type", "application/json")
                        .body(Body::from("{\"id\":\"gen-1\",\"usage\":{\"input_tokens\":10,\"output_tokens\":4},\"choices\":[]}"))
                        .unwrap(),
                    _ => StatusCode::UNAUTHORIZED.into_response(),
                }
            }
        })
    };
    let fake = Router::new().route("/openrouter-api/v1/key", key_route).route("/openrouter-api/v1/messages", messages_route.clone()).route("/openrouter-api/v1/chat/completions", messages_route);
    let up_addr = serve(fake).await;
    let up = Upstreams::fake(&format!("http://{up_addr}"));
    let shared = Shared::new(Saved::default(), None, up, || {});

    // A bad key is refused before anything is stored.
    let err = shared.add_api_key(Provider::OpenRouter, "bad-key".into(), "Bad".into()).await.unwrap_err();
    assert!(err.contains("refused this key"), "{err}");
    assert!(shared.snapshot().saved.accounts.is_empty());

    // A valid key is checked, stored (name from the report) and listed.
    let (id, name) = shared.add_api_key(Provider::OpenRouter, "good-key".into(), String::new()).await.unwrap();
    assert_eq!(name, "team-key");
    let p = shared.snapshot();
    let account = p.account(&id).unwrap();
    assert_eq!(account.provider, Provider::OpenRouter);
    let budget = account.windows.iter().find(|w| w.name == "budget:api_key:monthly").unwrap();
    assert!((budget.used - 36.4).abs() < 0.01);
    assert_eq!(budget.detail, "$18.20 of $50.00");
    assert!(account.windows.iter().any(|w| w.name == "free_daily"));
    assert_eq!(shared.add_api_key(Provider::OpenRouter, "good-key".into(), "Again".into()).await.unwrap_err(), "That key is already in the pool.");

    // A second key for failover: the older one is tried first and refused.
    shared.add_api_key(Provider::OpenRouter, "second-key".into(), String::new()).await.unwrap();
    // Make a first account with a key the fake refuses with 429.
    {
        let mut p = shared.pool.lock().unwrap();
        let mut first = olo_token_pool::model::Account::new("first".into(), "First".into(), Provider::OpenRouter);
        first.created = now() - 10;
        first.windows.push(olo_token_pool::model::Window { detail: String::new(), name: "quota".into(), label: "Limit".into(), used: 0.0, resets_at: Some(now() + 3600), models: vec![] });
        p.saved.accounts.push(first);
        p.saved.credentials.insert("first".into(), olo_token_pool::model::Credential { access: "first-key".into(), refresh: None, expires_at: None, account_id: None });
    }

    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let client = reqwest::Client::new();
    let r = client
        .post(format!("http://{addr}/openrouter/api/v1/messages"))
        .header("authorization", "Bearer placeholder-from-client")
        .json(&json!({"model": "anthropic/claude-opus-4.5", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let answered = r.headers()["x-olo-pool-account"].to_str().unwrap().to_owned();
    assert_ne!(answered, "First", "the refused key must fail over");
    assert_eq!(r.text().await.unwrap(), "{\"id\":\"gen-1\",\"usage\":{\"input_tokens\":10,\"output_tokens\":4},\"choices\":[]}");

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let snap = shared.snapshot();
    let answered_account = snap.saved.accounts.iter().find(|a| a.name == answered).unwrap();
    assert_eq!((answered_account.total.requests, answered_account.total.input_tokens, answered_account.total.output_tokens), (1, 10, 4));
    let first = snap.account("first").unwrap();
    assert_eq!(first.recent.iter().map(|r| r.outcome).collect::<Vec<_>>(), [olo_token_pool::model::Outcome::RateLimited]);
    assert!(first.capacity_until.is_some());
    // The client's placeholder never reached OpenRouter; pool keys did.
    let calls = seen.0.lock().unwrap().clone();
    assert!(calls.iter().all(|(t, _)| t != "placeholder-from-client"), "{calls:?}");
    assert!(calls.iter().any(|(t, p)| t == "first-key" && p == "/v1/messages"));
    assert!(calls.iter().any(|(t, p)| (t == "good-key" || t == "second-key") && p == "/v1/messages"));
    // The gateway serves model endpoints only: a key-management path is not forwarded.
    let denied = client.get(format!("http://{addr}/openrouter/api/v1/keys")).send().await.unwrap();
    assert_eq!(denied.status(), 404);
    let traversal = client.get(format!("http://{addr}/openrouter/api/v1/models/%2e%2e/%2e%2e/keys")).send().await.unwrap();
    assert_eq!(traversal.status(), 404);
    // Neither key appears in status or account names surfaced to agents.
    let status = serde_json::to_string(&gateway::status_json(&snap)).unwrap();
    assert!(!status.contains("good-key") && !status.contains("second-key") && !status.contains("first-key"));
}

#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn openrouter_quota_sync_and_duplicate_detection() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let fake = Router::new().route(
        "/openrouter-api/v1/key",
        get({
            let seen = seen.clone();
            move |h: HeaderMap| {
                let seen = seen.clone();
                async move {
                    let t = bearer(&h);
                    seen.lock().unwrap().push(t.clone());
                    if t == "sync-key" { axum::Json(key_report("sync-key", 25.0, 100.0)).into_response() } else { StatusCode::UNAUTHORIZED.into_response() }
                }
            }
        }),
    );
    let up = Upstreams::fake(&format!("http://{}", serve(fake).await));
    let shared = Shared::new(Saved::default(), None, up, || {});
    let (id, name) = shared.add_api_key(Provider::OpenRouter, "sync-key".into(), "Sync".into()).await.unwrap();
    assert_eq!(name, "Sync");
    shared.sync(Some(&id)).await;
    let snap = shared.snapshot();
    let a = snap.account(&id).unwrap();
    let w = a.windows.iter().find(|w| w.name == "budget:api_key:monthly").unwrap();
    assert!((w.used - 25.0).abs() < 0.01);
    assert_eq!(w.detail, "$25.00 of $100.00");
    assert!(*seen.lock().unwrap() == vec!["sync-key".to_owned(), "sync-key".to_owned()]);
}
