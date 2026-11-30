//! The gateway against a fake provider: never a real account or service.

use olo_sync::Mutex;
use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use olo_token_pool::{
    gateway::{self, Shared},
    model::{Account, Credential, Provider, now},
    store::Saved,
    upstream::Upstreams,
};
use serde_json::{Value, json};

/// What the fake provider saw: (token, path, had the client's key).
type Seen = Arc<Mutex<Vec<(String, String, bool)>>>;

async fn serve(app: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    addr
}

fn token(h: &HeaderMap) -> String {
    h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").trim_start_matches("Bearer ").to_owned()
}

/// A fake Claude: "full" is out of quota, "stale" is refused until
/// refreshed (to "fresh"), anything else answers in a stream.
fn fake(seen: Seen) -> Router {
    let s2 = seen.clone();
    Router::new()
        .route(
            "/v1/messages",
            post(move |h: HeaderMap| {
                let seen = seen.clone();
                async move {
                    let t = token(&h);
                    seen.lock().unwrap().push((t.clone(), "/v1/messages".into(), h.contains_key("x-api-key")));
                    assert!(h.get("anthropic-beta").unwrap().to_str().unwrap().contains("oauth-2025-04-20"));
                    match t.as_str() {
                        "full" => Response::builder()
                            .status(429)
                            .header("anthropic-ratelimit-unified-status", "rejected")
                            .header("anthropic-ratelimit-unified-representative-claim", "five_hour")
                            .header("anthropic-ratelimit-unified-reset", (now() + 3600).to_string())
                            .body(Body::from("{}"))
                            .unwrap(),
                        "stale" => StatusCode::UNAUTHORIZED.into_response(),
                        _ => Response::builder()
                            .header("content-type", "text/event-stream")
                            .header("anthropic-ratelimit-unified-5h-utilization", "0.25")
                            .body(Body::from(
                                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7}}}\n\n\
                                 data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hello\"}}\n\n\
                                 data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}\n\n",
                            ))
                            .unwrap(),
                    }
                }
            }),
        )
        .route(
            "/oauth",
            post(move |body: axum::body::Bytes| {
                let seen = s2.clone();
                async move {
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    seen.lock().unwrap().push((v["refresh_token"].as_str().unwrap().into(), "/oauth".into(), false));
                    axum::Json(json!({"access_token": "fresh", "refresh_token": "r2", "expires_in": 3600}))
                }
            }),
        )
        .route("/api/oauth/usage", get(|| async { axum::Json(json!({"five_hour": {"utilization": 10.0, "resets_at": now() + 1000}})) }))
}

fn account(id: &str, created: i64, resets: i64) -> Account {
    let mut a = Account::new(id.into(), id.into(), Provider::Claude);
    a.created = created;
    a.windows.push(olo_token_pool::model::Window { name: "five_hour".into(), label: "5-hour".into(), used: 10.0, resets_at: Some(now() + resets), models: vec![] });
    a
}

fn cred(t: &str) -> Credential {
    Credential { access: t.into(), refresh: Some(format!("r-{t}")), expires_at: Some(now() + 3600), account_id: None }
}

#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn drains_and_fails_over() {
    let seen: Seen = Default::default();
    let up_addr = serve(fake(seen.clone())).await;
    let base = format!("http://{up_addr}");
    let up = Upstreams {
        claude: base.clone(),
        codex: base.clone(),
        chatgpt: base.clone(),
        agy: base.clone(),
        agy_prod: base.clone(),
        claude_oauth: format!("{base}/oauth"),
        codex_oauth: format!("{base}/oauth"),
        agy_oauth: format!("{base}/oauth"),
        origin: None,
    };
    // "a" expires soonest but is out; "b" next but its sign-in is stale;
    // "c" last.
    let mut saved = Saved::default();
    for (id, t, resets) in [("a", "full", 100), ("b", "stale", 200), ("c", "ok", 300)] {
        saved.accounts.push(account(id, 1, resets));
        saved.credentials.insert(id.into(), cred(t));
    }
    let shared = Shared::new(saved, None, up, || {});
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let client = reqwest::Client::new();
    let r = client
        .post(format!("http://{addr}/claude/v1/messages"))
        .header("x-api-key", "client-key")
        .header("authorization", "Bearer olo-pool")
        .json(&json!({"model": "claude-opus-5-5", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    // The refreshed "b" answered, after "a" was out.
    assert_eq!(r.headers()["x-olo-pool-account"], "b");
    let body = r.text().await.unwrap();
    assert!(body.contains("hello"));
    let calls = seen.lock().unwrap().clone();
    let tokens: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(tokens, ["full", "stale", "r-stale", "fresh"]);
    assert!(calls.iter().all(|c| !c.2), "the client's own key reached the provider");

    // The usage, and only the usage, was kept; "a" waits for its reset.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let p = shared.snapshot();
    let b = p.account("b").unwrap();
    assert_eq!((b.total.requests, b.total.input_tokens, b.total.output_tokens), (1, 7, 3));
    assert_eq!(b.windows[0].used, 25.0);
    assert_eq!(p.saved.credentials["b"].refresh.as_deref(), Some("r2"));
    assert!(p.account("a").unwrap().cooldown_until.is_some());
    assert_eq!(p.in_flight.values().sum::<u32>(), 0);
    // Each try is in its account's strip, with how it ended.
    use olo_token_pool::model::Outcome;
    assert_eq!(p.account("a").unwrap().recent.iter().map(|r| r.outcome).collect::<Vec<_>>(), [Outcome::RateLimited]);
    assert_eq!(b.recent.iter().map(|r| (r.outcome, r.usage.output_tokens)).collect::<Vec<_>>(), [(Outcome::Completed, 3)]);
    assert!(p.open.is_empty());
    assert!(!serde_json::to_string(&gateway::status_json(&p)).unwrap().contains("fresh"));

    // A web page can't use it.
    let r = client.post(format!("http://{addr}/claude/v1/messages")).header("origin", "https://example.invalid").body("{}").send().await.unwrap();
    assert_eq!(r.status(), 403);

    // With every account out, the client is told when to come back.
    shared.set_enabled("b", false);
    shared.set_enabled("c", false);
    let r = client.post(format!("http://{addr}/claude/v1/messages")).json(&json!({"model": "claude-opus-5-5"})).send().await.unwrap();
    assert_eq!(r.status(), 429);
    let wait: i64 = r.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(wait > 3000 && wait <= 3600, "{wait}");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["type"], "rate_limit_error");

    // Reading quota refreshes the windows from the report.
    shared.sync(Some("c")).await;
    assert_eq!(shared.snapshot().account("c").unwrap().windows[0].used, 10.0);
}

/// One account, out of quota, with a reset credit: the request redeems it
/// (once, for the account's organization) and is then served.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn redeems_a_credit_when_all_are_out() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let reset = Arc::new(AtomicBool::new(false));
    let redeemed = Arc::new(AtomicUsize::new(0));
    let (r1, r2, n) = (reset.clone(), reset.clone(), redeemed.clone());
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move || {
                let reset = r1.clone();
                async move {
                    if reset.load(Ordering::SeqCst) {
                        Response::builder().header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":3,"output_tokens":4}}"#)).unwrap()
                    } else {
                        Response::builder()
                            .status(429)
                            .header("anthropic-ratelimit-unified-status", "rejected")
                            .header("anthropic-ratelimit-unified-representative-claim", "five_hour")
                            .header("anthropic-ratelimit-unified-reset", (now() + 3600).to_string())
                            .body(Body::from("{}"))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/api/organizations/{org}/reset_rate_limits",
            post(move |axum::extract::Path(org): axum::extract::Path<String>, body: axum::body::Bytes| {
                let (reset, n) = (r2.clone(), n.clone());
                async move {
                    assert_eq!(org, "org-1");
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!((v["grant_id"].as_str(), v["program"].as_str()), (Some("g1"), Some("cedar_ember")));
                    assert_eq!(v["request_id"].as_str().unwrap().len(), 36);
                    n.fetch_add(1, Ordering::SeqCst);
                    reset.store(true, Ordering::SeqCst);
                    axum::Json(json!({"result": "reset"}))
                }
            }),
        )
        .route("/api/oauth/usage", get(|| async { axum::Json(json!({"five_hour": {"utilization": 1.0, "resets_at": now() + 18000}})) }));
    let base = format!("http://{}", serve(fake).await);
    let up = Upstreams {
        claude: base.clone(),
        codex: base.clone(),
        chatgpt: base.clone(),
        agy: base.clone(),
        agy_prod: base.clone(),
        claude_oauth: format!("{base}/oauth"),
        codex_oauth: format!("{base}/oauth"),
        agy_oauth: format!("{base}/oauth"),
        origin: None,
    };
    let mut saved = Saved::default();
    let mut a = account("a", 1, 100);
    a.org = Some("org-1".into());
    a.credits.push(olo_token_pool::model::ResetCredit { id: "g1".into(), expires_at: Some(now() + 86400), remaining: 2, usable: true, program: Some("cedar_ember".into()), ..Default::default() });
    saved.accounts.push(a);
    saved.credentials.insert("a".into(), cred("ok"));
    let shared = Shared::new(saved, None, up, || {});
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let client = reqwest::Client::new();
    let r = client.post(format!("http://{addr}/claude/v1/messages")).json(&json!({"model": "claude-opus-5-5"})).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(redeemed.load(Ordering::SeqCst), 1);
    let p = shared.snapshot();
    let a = p.account("a").unwrap();
    // Read again from the provider afterwards (this fake reports none left).
    assert!(a.credits.iter().all(|c| c.remaining <= 1));
    assert_eq!((a.redeeming.is_none(), a.cooldown_until), (true, None));
}

/// "Never use usage credits" (the person's switch): with every account
/// out and no reset to claim, the pool stops (a 429, with the soonest
/// reset) rather than turn to an account on its usage credits; the one
/// answer paid for as an account tips over is all (Claude says so only
/// in it). Turned off, the last resort is back.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn never_using_usage_credits_stops_the_pool_instead() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // "a" answers from usage credits, "b" refuses; no reset to claim.
    let paid_for = Arc::new(AtomicUsize::new(0));
    let n = paid_for.clone();
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move |h: HeaderMap| {
                let paid_for = n.clone();
                async move {
                    let limits = |status: &str| {
                        Response::builder()
                            .header("anthropic-ratelimit-unified-status", status)
                            .header("anthropic-ratelimit-unified-overage-status", "allowed")
                            .header("anthropic-ratelimit-unified-representative-claim", "five_hour")
                            .header("anthropic-ratelimit-unified-reset", (now() + 3600).to_string())
                    };
                    if token(&h) == "a" {
                        paid_for.fetch_add(1, Ordering::SeqCst);
                        limits("rejected").header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":3,"output_tokens":4}}"#)).unwrap()
                    } else {
                        limits("rejected").status(429).body(Body::from("{}")).unwrap()
                    }
                }
            }),
        )
        .route("/api/oauth/usage", get(|| async { axum::Json(json!({"seven_day": {"utilization": 40.0, "resets_at": now() + 90000}})) }));
    let (shared, addr, _) = out_of_quota(&["a", "b"], &[], fake).await;
    shared.pool.lock().unwrap().saved.accounts.iter_mut().for_each(|a| a.windows[0].used = 10.0);
    shared.set_never_credits(true);
    assert!(shared.never_credits() && shared.snapshot().saved.never_credits, "not kept with the accounts");
    // "a" tips over: that answer is paid (Claude says so only in it), and
    // the pool knows.
    assert_eq!(ask_claude(addr).await, (200, "a".into()));
    assert_eq!(paid_for.load(Ordering::SeqCst), 1);
    // "b" refused, nothing to claim: the pool stops, never "a" on credits.
    let (status, who) = ask_claude(addr).await;
    assert_eq!((status, who.as_str()), (429, ""), "answered from usage credits though they're never used");
    assert_eq!(ask_claude(addr).await.0, 429);
    assert_eq!(paid_for.load(Ordering::SeqCst), 1, "usage credits spent");
    // Turned off again: "a" on its credits, the last resort, as before.
    shared.set_never_credits(false);
    assert_eq!(ask_claude(addr).await, (200, "a".into()));
    assert_eq!(paid_for.load(Ordering::SeqCst), 2);
}

/// Usage credits come last (Ben, 2026-11-26: "instead of switching to
/// another account or using a reset token pool is letting the clients
/// use usage credits first"). Claude goes on answering an account whose
/// allowance is out when it has usage credits: 200, its headers saying
/// the meter is "rejected" and overage "allowed". The pool took only a
/// 429 for a meter running out, so such an account stayed the one chosen
/// and every request after was paid for.
///
/// "a" is chosen first and answers so. That one answer goes back (it is
/// answered, and paid for); from the next request on "b" serves. When
/// "b" is refused, "a"'s reset credit is claimed before any credits are
/// spent. With the reset spent and both out again, and only then, the
/// request goes to "a" on its credits. And when "a" refuses too, the
/// client is told every account is out.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn usage_credits_come_after_another_account_and_a_reset() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // How each account answers now: 0 within its allowance, 1 from usage
    // credits, 2 refused. And how many answers were paid for from credits.
    let state = Arc::new([AtomicUsize::new(1), AtomicUsize::new(0)]);
    let (paid_for, resets) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (s1, s2, n1, n2) = (state.clone(), state.clone(), paid_for.clone(), resets.clone());
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move |h: HeaderMap| {
                let (state, paid_for) = (s1.clone(), n1.clone());
                async move {
                    let who = if token(&h) == "a" { 0 } else { 1 };
                    let limits = |status: &str| {
                        Response::builder()
                            .header("anthropic-ratelimit-unified-status", status)
                            .header("anthropic-ratelimit-unified-overage-status", "allowed")
                            .header("anthropic-ratelimit-unified-representative-claim", "five_hour")
                            .header("anthropic-ratelimit-unified-reset", (now() + 3600).to_string())
                    };
                    match state[who].load(Ordering::SeqCst) {
                        0 => limits("allowed").header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":3,"output_tokens":4}}"#)).unwrap(),
                        1 => {
                            paid_for.fetch_add(1, Ordering::SeqCst);
                            limits("rejected").header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":3,"output_tokens":4}}"#)).unwrap()
                        }
                        _ => limits("rejected").status(429).body(Body::from("{}")).unwrap(),
                    }
                }
            }),
        )
        .route(
            "/api/organizations/{org}/reset_rate_limits",
            post(move |axum::extract::Path(org): axum::extract::Path<String>| {
                let (state, resets) = (s2.clone(), n2.clone());
                async move {
                    assert_eq!(org, "org-a");
                    resets.fetch_add(1, Ordering::SeqCst);
                    state[0].store(0, Ordering::SeqCst);
                    axum::Json(json!({"result": "reset"}))
                }
            }),
        )
        .route("/api/oauth/usage", get(|| async { axum::Json(json!({"seven_day": {"utilization": 40.0, "resets_at": now() + 90000}})) }));
    // (Both with allowance as far as the pool knows; "a" first, the older.)
    let (shared, addr, _) = out_of_quota(&["a", "b"], &[("a", "g1")], fake).await;
    shared.pool.lock().unwrap().saved.accounts.iter_mut().for_each(|a| a.windows[0].used = 10.0);
    let paid_until = |id: &str| shared.snapshot().account(id).unwrap().paid_until("opus", now());
    // 1. "a" answers, from its usage credits: once, and the pool knows.
    assert_eq!(ask_claude(addr).await, (200, "a".into()));
    assert_eq!(paid_for.load(Ordering::SeqCst), 1);
    assert!(paid_until("a").is_some_and(|until| until > now() + 3000), "{:?}", paid_until("a"));
    assert!(shared.snapshot().account("a").unwrap().windows.iter().any(|w| w.name == "five_hour" && w.used >= 100.0), "the meter that ran out is marked so");
    // 2. From here on "b", which has allowance: nothing more paid for.
    for _ in 0..3 {
        assert_eq!(ask_claude(addr).await, (200, "b".into()));
    }
    assert_eq!((paid_for.load(Ordering::SeqCst), resets.load(Ordering::SeqCst)), (1, 0));
    // 3. "b" is refused: "a"'s reset is claimed, before any credits. "a"
    // answers within its allowance again, and is no longer taken as paid.
    state[1].store(2, Ordering::SeqCst);
    assert_eq!(ask_claude(addr).await, (200, "a".into()));
    assert_eq!((paid_for.load(Ordering::SeqCst), resets.load(Ordering::SeqCst)), (1, 1));
    assert_eq!(paid_until("a"), None);
    // 4. "a" runs out again, its reset spent: its first answer from
    // credits (as in 1), then, "b" still refused and nothing to claim,
    // the last resort: "a" on its credits.
    state[0].store(1, Ordering::SeqCst);
    assert_eq!(ask_claude(addr).await, (200, "a".into()));
    assert_eq!(paid_for.load(Ordering::SeqCst), 2);
    assert!(paid_until("a").is_some());
    assert_eq!(ask_claude(addr).await, (200, "a".into()));
    assert_eq!((paid_for.load(Ordering::SeqCst), resets.load(Ordering::SeqCst)), (3, 1), "on credits only once nothing else could serve");
    // 5. "b" has allowance again: back to "b" at once, though "a" was the
    // one in use.
    state[1].store(0, Ordering::SeqCst);
    {
        let mut p = shared.pool.lock().unwrap();
        let b = p.account_mut("b").unwrap();
        b.cooldown_until = None;
        b.windows.iter_mut().for_each(|w| w.used = 10.0);
    }
    assert_eq!(ask_claude(addr).await, (200, "b".into()));
    assert_eq!(paid_for.load(Ordering::SeqCst), 3);
    // 5b. On a host's pool that keeps "a" (`kept_on: None`): "b" refused
    // again and "a" has a reset credit "g2". Because this host IS "a"'s
    // keeper, it claims "g2" itself instead of spending usage credits or
    // waiting for a desktop that may be off.
    state[1].store(2, Ordering::SeqCst);
    shared.set_hosted();
    {
        let mut p = shared.pool.lock().unwrap();
        let a = p.account_mut("a").unwrap();
        a.redeem_tried = None;
        a.credits = vec![olo_token_pool::model::ResetCredit {
            id: "g2".into(),
            expires_at: Some(now() + 86400),
            remaining: 1,
            usable: true,
            program: Some("cedar_ember".into()),
            clears: vec!["five_hour".into()],
            ..Default::default()
        }];
    }
    // (A host's pool answers through its proxy alone, which hands the
    // request to the gateway so.)
    let through_the_proxy = || async {
        let mut h = HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        h.insert("authorization", "Bearer the-clients-own".parse().unwrap());
        let body = axum::body::Bytes::from(json!({"model": "claude-opus-5-5", "messages": []}).to_string());
        let r = gateway::serve(shared.clone(), Provider::Claude, "messages".into(), None, axum::http::Method::POST, h, axum::http::Extensions::new(), body).await;
        let (status, who) = (r.status().as_u16(), r.headers().get("x-olo-pool-account").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned());
        let said = axum::body::to_bytes(r.into_body(), 1 << 20).await.map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        (status, who, (), said)
    };
    let (status, who, _, said) = through_the_proxy().await;
    assert_eq!((status, who.as_str()), (200, "a"), "hosted keeper must claim its own reset: {said}");
    assert_eq!((paid_for.load(Ordering::SeqCst), resets.load(Ordering::SeqCst)), (3, 2));
    assert_eq!(paid_until("a"), None);
    // 5c. On a borrower pool whose account is kept elsewhere (`kept_on: Some`)
    // and whose keeper can't be reached: "a" runs out onto credits again and
    // has a reset credit waiting on its keeper. No usage credits are spent
    // ahead of it: the client is told all are out and a reset waits. With no
    // reset anywhere, the last resort as before.
    state[0].store(1, Ordering::SeqCst);
    let (status, who, ..) = through_the_proxy().await;
    assert_eq!((status, who.as_str()), (200, "a"));
    assert_eq!(paid_for.load(Ordering::SeqCst), 4);
    assert!(paid_until("a").is_some());
    {
        let mut p = shared.pool.lock().unwrap();
        let a = p.account_mut("a").unwrap();
        a.kept_on = Some("other-host".into());
        a.redeem_tried = None;
        a.credits = vec![olo_token_pool::model::ResetCredit {
            id: "g3".into(),
            expires_at: Some(now() + 86400),
            remaining: 1,
            usable: true,
            program: Some("cedar_ember".into()),
            clears: vec!["five_hour".into()],
            ..Default::default()
        }];
    }
    let (status, _, _, said) = through_the_proxy().await;
    assert!(status == 429 && said.contains("reset credit waits"), "{status}: {said}");
    assert_eq!((paid_for.load(Ordering::SeqCst), resets.load(Ordering::SeqCst)), (4, 2), "neither credits spent nor a reset claimed by an unreachable borrower");
    shared.pool.lock().unwrap().account_mut("a").unwrap().credits.clear();
    let (status, who, ..) = through_the_proxy().await;
    assert_eq!((status, who.as_str()), (200, "a"));
    assert_eq!(paid_for.load(Ordering::SeqCst), 5);
    // 6. Both refuse outright ("a"'s credits ran out too): the client is
    // told every account is out.
    state[0].store(2, Ordering::SeqCst);
    state[1].store(2, Ordering::SeqCst);
    let (status, _, _, said) = through_the_proxy().await;
    assert!(status == 429 && said.contains("out of quota") && !said.contains("reset credit waits"), "{status}: {said}");
    assert_eq!(paid_for.load(Ordering::SeqCst), 5);
    // (And the status says which account is answered from credits.)
    let status: Value = reqwest::get(format!("http://{addr}/pool/status")).await.unwrap().json().await.unwrap();
    let a = status["accounts"].as_array().unwrap().iter().find(|a| a["id"] == "a").unwrap().clone();
    assert!(a["paid_until"].as_i64().is_some_and(|until| until > now()), "{a}");
}

/// Quota by model (Ben, 2026-11-08: "make sure too that token pooler
/// switches accounts when the model in use is the one that the limit hits
/// like it needs to be quota-model aware"). "a"'s report says its Fable
/// week is used up: a Fable request skips it (never tried) and an Opus one
/// still uses it; "c" is refused for Fable when it's tried (its Fable
/// meter, says the claim): the request goes on to "b", and "c" waits for
/// Fable only.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn switches_by_the_model_whose_meter_ran_out() {
    type Asked = Arc<Mutex<Vec<(String, String)>>>;
    let asked: Asked = Default::default();
    let seen = asked.clone();
    let iso = |secs: i64| chrono::DateTime::from_timestamp(now() + secs, 0).unwrap().to_rfc3339();
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move |h: HeaderMap, body: axum::body::Bytes| {
                let seen = seen.clone();
                async move {
                    let (t, model) = (token(&h), serde_json::from_slice::<Value>(&body).unwrap()["model"].as_str().unwrap_or("").to_owned());
                    seen.lock().unwrap().push((t.clone(), model.clone()));
                    if t == "c" && model.contains("fable") {
                        return Response::builder()
                            .status(429)
                            .header("anthropic-ratelimit-unified-status", "rejected")
                            .header("anthropic-ratelimit-unified-representative-claim", "seven_day_fable")
                            .header("anthropic-ratelimit-unified-reset", (now() + 7200).to_string())
                            .body(Body::from("{}"))
                            .unwrap();
                    }
                    Response::builder().header("content-type", "text/event-stream").body(Body::from("data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":1}}\n\n")).unwrap()
                }
            }),
        )
        .route(
            "/api/oauth/usage",
            get(move |h: HeaderMap| async move {
                // Each account's own: "a" first to reset, then "c", then "b";
                // "a"'s Fable week used up.
                let (session, fable) = match token(&h).as_str() {
                    "a" => (100, 100.0),
                    "c" => (200, 20.0),
                    _ => (300, 10.0),
                };
                axum::Json(json!({
                    "five_hour": {"utilization": 10.0, "resets_at": now() + session},
                    "limits": [{"kind": "weekly_scoped", "group": "weekly", "percent": fable, "resets_at": iso(3 * 86400), "scope": {"model": {"display_name": "Fable"}}}],
                }))
            }),
        );
    let base = format!("http://{}", serve(fake).await);
    let up = Upstreams {
        claude: base.clone(),
        codex: base.clone(),
        chatgpt: base.clone(),
        agy: base.clone(),
        agy_prod: base.clone(),
        claude_oauth: format!("{base}/oauth"),
        codex_oauth: format!("{base}/oauth"),
        agy_oauth: format!("{base}/oauth"),
        origin: None,
    };
    let mut saved = Saved::default();
    for (id, created) in [("a", 1), ("b", 2), ("c", 3)] {
        saved.accounts.push(account(id, created, 1000));
        saved.credentials.insert(id.into(), Credential { access: id.into(), refresh: None, expires_at: Some(now() + 3600), account_id: None });
    }
    let shared = Shared::new(saved, None, up, || {});
    for id in ["a", "b", "c"] {
        shared.sync(Some(id)).await;
    }
    let fable = shared.snapshot().account("a").unwrap().windows.iter().find(|w| w.label == "Weekly Fable").cloned().unwrap();
    assert_eq!((fable.used, fable.models.as_slice()), (100.0, ["fable".to_owned()].as_slice()), "the report's Fable week, for Fable");
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let client = reqwest::Client::new();
    let ask = |model: &'static str| {
        let (client, addr) = (client.clone(), addr);
        async move {
            let r = client.post(format!("http://{addr}/claude/v1/messages")).json(&json!({"model": model, "messages": []})).send().await.unwrap();
            let who = r.headers().get("x-olo-pool-account").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
            (r.status().as_u16(), who)
        }
    };

    // Fable: not "a" (its Fable week is out), not "c" (refused for Fable):
    // "b"; "a" never asked.
    assert_eq!(ask("claude-fable-5-1").await, (200, "b".to_owned()));
    let tried: Vec<(String, String)> = asked.lock().unwrap().drain(..).collect();
    assert_eq!(tried, [("c".to_owned(), "claude-fable-5-1".to_owned()), ("b".to_owned(), "claude-fable-5-1".to_owned())]);
    // Opus: "a" still, first to reset; and "c" was held back for Fable only.
    assert_eq!(ask("claude-opus-5-5").await, (200, "a".to_owned()));
    let p = shared.snapshot();
    let c = p.account("c").unwrap();
    assert!(c.cooldown_until.is_none_or(|t| t <= now()) && c.model_cooldowns.get("fable").is_some_and(|&t| t > now()), "{:?} {:?}", c.cooldown_until, c.model_cooldowns);
    // Fable again: straight to "b", neither "a" nor "c" tried.
    asked.lock().unwrap().clear();
    assert_eq!(ask("claude-fable-5-1").await, (200, "b".to_owned()));
    assert_eq!(asked.lock().unwrap().iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["b"]);
    // And with "b" off too, Fable waits (until "c"'s Fable resets) while
    // Opus is served.
    shared.set_enabled("b", false);
    assert_eq!(ask("claude-fable-5-1").await.0, 429);
    assert_eq!(ask("claude-opus-5-5").await, (200, "a".to_owned()));
}

/// The network changes while a request waits for its answer (Ben,
/// 2026-11-09: a cable pulled, Wi-Fi left): its connection is cut, as one
/// on a network that went is (`olo_net`). The host may have it already, so
/// the pool never sends it twice (Codex's review reproduced the double):
/// it answers 502 once there's a network again, and the client asks again
/// on it, as Claude Code's and Codex's own retries do; with no network at
/// all, it waits for one before answering.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_request_goes_on_across_a_network_change() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let asked = Arc::new(AtomicUsize::new(0));
    let slow = Arc::new(AtomicBool::new(true));
    let fake = Router::new().route(
        "/v1/messages",
        post({
            let (asked, slow) = (asked.clone(), slow.clone());
            move || {
                let (asked, slow) = (asked.clone(), slow.clone());
                async move {
                    asked.fetch_add(1, SeqCst);
                    // (Thinking: long enough for the network to change.)
                    if slow.load(SeqCst) {
                        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    }
                    Response::builder().header("content-type", "text/event-stream").body(Body::from("data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hello\"}}\n\n")).unwrap()
                }
            }
        }),
    );
    let up_addr = serve(fake).await;
    let base = format!("http://{up_addr}");
    let up = Upstreams {
        claude: base.clone(),
        codex: base.clone(),
        chatgpt: base.clone(),
        agy: base.clone(),
        agy_prod: base.clone(),
        claude_oauth: format!("{base}/oauth"),
        codex_oauth: format!("{base}/oauth"),
        agy_oauth: format!("{base}/oauth"),
        origin: None,
    };
    let mut saved = Saved::default();
    saved.accounts.push(account("a", 1, 100));
    saved.credentials.insert("a".into(), cred("ok"));
    let shared = Shared::new(saved, None, up, || {});
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let ask = move || async move { reqwest::Client::new().post(format!("http://{addr}/claude/v1/messages")).json(&json!({"model": "claude-opus-5-5"})).send().await.unwrap() };
    let until = |n: usize, asked: Arc<AtomicUsize>| async move {
        let t = std::time::Instant::now();
        while asked.load(SeqCst) < n {
            assert!(t.elapsed().as_secs() < 10, "asked {} times, not {n}", asked.load(SeqCst));
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };

    // Changed under it: never sent twice; the client's own retry, on the
    // new network.
    let started = std::time::Instant::now();
    let pending = tokio::spawn(ask());
    until(1, asked.clone()).await;
    slow.store(false, SeqCst);
    let cut = olo_net::pretend_change(true, Some(up_addr.port()));
    assert!(cut >= 1, "the gateway's connection upstream was cut");
    let r = pending.await.unwrap();
    assert_eq!(r.status(), 502);
    assert_eq!(asked.load(SeqCst), 1, "the pool sent it twice");
    let r = ask().await;
    assert_eq!(r.status(), 200);
    assert!(r.text().await.unwrap().contains("hello"));
    assert_eq!(asked.load(SeqCst), 2);
    println!("answered {:?} after it was sent, the network changing under it", started.elapsed());

    // No network: it waits for one, then asks.
    slow.store(true, SeqCst);
    let pending = tokio::spawn(ask());
    until(3, asked.clone()).await;
    slow.store(false, SeqCst);
    olo_net::pretend_change(false, Some(up_addr.port()));
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!pending.is_finished(), "it waits for the network, not fails");
    assert_eq!(asked.load(SeqCst), 3);
    olo_net::pretend_change(true, None);
    let r = pending.await.unwrap();
    assert_eq!(r.status(), 502);
    assert_eq!(asked.load(SeqCst), 3, "the pool sent it twice");
    let r = ask().await;
    assert_eq!(r.status(), 200);
    assert_eq!(asked.load(SeqCst), 4);
    assert_eq!(shared.snapshot().in_flight.values().sum::<u32>(), 0);
}

/// ChatGPT refuses a compressed Codex request with a bare 400 (Ben,
/// 2026-11-09: a conversation whose history sat just past 3 × 128 KiB
/// failed every turn): the gateway sends it once more with its JSON
/// decoded, which is served. A request refused plain isn't sent again, nor
/// one refused both ways a third time.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_compressed_codex_request_refused_goes_again_plain() {
    // What reached the fake: (content-encoding, the body).
    type Got = Arc<Mutex<Vec<(Option<String>, Vec<u8>)>>>;
    let got: Got = Default::default();
    let refuse_plain = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fake = Router::new().route(
        "/responses",
        post({
            let (got, refuse_plain) = (got.clone(), refuse_plain.clone());
            move |h: HeaderMap, body: axum::body::Bytes| {
                let (got, refuse_plain) = (got.clone(), refuse_plain.clone());
                async move {
                    let coding = h.get("content-encoding").and_then(|v| v.to_str().ok()).map(str::to_owned);
                    got.lock().unwrap().push((coding.clone(), body.to_vec()));
                    if coding.is_some() || refuse_plain.load(std::sync::atomic::Ordering::SeqCst) {
                        return Response::builder().status(400).header("content-type", "application/json").body(Body::from(r#"{"detail":"Bad Request"}"#)).unwrap();
                    }
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from("data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":9,\"output_tokens\":2}}}\n\n"))
                        .unwrap()
                }
            }
        }),
    );
    let up_addr = serve(fake).await;
    let base = format!("http://{up_addr}");
    let up = Upstreams {
        claude: base.clone(),
        codex: base.clone(),
        chatgpt: base.clone(),
        agy: base.clone(),
        agy_prod: base.clone(),
        claude_oauth: format!("{base}/oauth"),
        codex_oauth: format!("{base}/oauth"),
        agy_oauth: format!("{base}/oauth"),
        origin: None,
    };
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "a".into(), Provider::Codex);
    a.created = 1;
    saved.accounts.push(a);
    saved.credentials.insert("a".into(), cred("ok"));
    let shared = Shared::new(saved, None, up, || {});
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    // Just past 3 × 128 KiB, as Codex sends it: zstd.
    let json = serde_json::to_vec(&json!({"model": "gpt-6-astra", "input": [{"type": "message", "role": "user", "content": "x".repeat(3 * 131_072 + 2_701)}]})).unwrap();
    let packed = zstd::encode_all(&json[..], 3).unwrap();
    let client = reqwest::Client::new();
    let send = |body: Vec<u8>, coding: Option<&'static str>| {
        let mut req = client.post(format!("http://{addr}/codex/v1/responses")).header("content-type", "application/json").body(body);
        if let Some(c) = coding {
            req = req.header("content-encoding", c);
        }
        req.send()
    };
    let r = send(packed.clone(), Some("zstd")).await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.text().await.unwrap().contains("response.completed"));
    {
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 2, "sent once compressed, once plain");
        assert_eq!((got[0].0.as_deref(), got[0].1 == packed), (Some("zstd"), true));
        assert_eq!((got[1].0.as_deref(), got[1].1 == json), (None, true), "the same JSON, decoded");
    }
    // Counted once, as served.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let p = shared.snapshot();
    let a = p.account("a").unwrap();
    assert_eq!((a.total.requests, a.total.input_tokens, a.total.output_tokens), (1, 9, 2));

    // Refused plain too: the client gets the 400, after two tries.
    got.lock().unwrap().clear();
    refuse_plain.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = send(packed.clone(), Some("zstd")).await.unwrap();
    assert_eq!(r.status(), 400);
    assert_eq!(r.text().await.unwrap(), r#"{"detail":"Bad Request"}"#);
    assert_eq!(got.lock().unwrap().len(), 2);
    // Sent plain and refused: once.
    got.lock().unwrap().clear();
    let r = send(json.clone(), None).await.unwrap();
    assert_eq!(r.status(), 400);
    assert_eq!(got.lock().unwrap().len(), 1);
}

/// A fake Claude for the claims below: `/v1/messages` serves an account
/// once it's been reset (else a 429 naming its 5-hour meter), and names
/// the host it was sent to; its usage read says so too, its grants
/// `grants` (those not used); each claim is written down (organization,
/// grant, request id), answered by `answer` after `delay`.
struct Claims {
    reset: Mutex<Vec<String>>,
    made: Mutex<Vec<(String, String, String)>>,
    hosts: Mutex<Vec<String>>,
}

type Answer = Arc<dyn Fn(&str, &str, usize) -> (u16, Value) + Send + Sync>;

fn claims_fake(state: Arc<Claims>, grants: Vec<(&'static str, &'static str)>, delay: std::time::Duration, answer: Answer) -> Router {
    let (s1, s2, s3) = (state.clone(), state.clone(), state.clone());
    Router::new()
        .route(
            "/v1/messages",
            post(move |h: HeaderMap| {
                let s = s1.clone();
                async move {
                    s.hosts.lock().unwrap().push(h.get("host").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned());
                    if s.reset.lock().unwrap().contains(&token(&h)) {
                        Response::builder().header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":3,"output_tokens":4}}"#)).unwrap()
                    } else {
                        Response::builder()
                            .status(429)
                            .header("anthropic-ratelimit-unified-status", "rejected")
                            .header("anthropic-ratelimit-unified-representative-claim", "five_hour")
                            .header("anthropic-ratelimit-unified-reset", (now() + 3600).to_string())
                            .body(Body::from("{}"))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/api/organizations/{org}/reset_rate_limits",
            post(move |axum::extract::Path(org): axum::extract::Path<String>, body: axum::body::Bytes| {
                let (s, answer) = (s2.clone(), answer.clone());
                async move {
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    let (grant, request) = (v["grant_id"].as_str().unwrap().to_owned(), v["request_id"].as_str().unwrap().to_owned());
                    let n = {
                        let mut made = s.made.lock().unwrap();
                        made.push((org.clone(), grant.clone(), request));
                        made.iter().filter(|m| m.0 == org).count()
                    };
                    tokio::time::sleep(delay).await;
                    let (status, v) = answer(&org, &grant, n);
                    if v["result"] == "reset" {
                        // (Its account's token: the organization's name, "org-" taken off.)
                        s.reset.lock().unwrap().push(org.trim_start_matches("org-").to_owned());
                    }
                    (StatusCode::from_u16(status).unwrap(), axum::Json(v))
                }
            }),
        )
        .route(
            "/api/oauth/usage",
            get(move |h: HeaderMap| {
                let s = s3.clone();
                let grants = grants.clone();
                async move {
                    let t = token(&h);
                    let reset = s.reset.lock().unwrap().contains(&t);
                    let used: Vec<String> = s.made.lock().unwrap().iter().filter(|m| m.0 == format!("org-{t}") && reset).map(|m| m.1.clone()).collect();
                    let grants: Vec<Value> = grants
                        .iter()
                        .filter(|(who, id)| *who == t && !used.contains(&id.to_string()))
                        .map(|(_, id)| json!({"id": id, "resets_left": 1, "usable_now": true, "use_requires_limit": false, "clears": ["five_hour"], "ends_at": now() + 86400 + id.len() as i64}))
                        .collect();
                    axum::Json(json!({
                        "five_hour": {"utilization": if reset { 1.0 } else { 100.0 }, "resets_at": now() + 18000},
                        "cedar_ember": {"eligible": true, "grants": grants},
                    }))
                }
            }),
        )
}

/// Accounts out of their 5-hour quota, each with the grants named for it
/// in `grants`; a gateway for them in front of `fake`.
async fn out_of_quota(ids: &[&str], grants: &[(&'static str, &'static str)], fake: Router) -> (Arc<Shared>, SocketAddr, String) {
    let base = format!("http://{}", serve(fake).await);
    let up = Upstreams {
        claude: base.clone(),
        codex: base.clone(),
        chatgpt: base.clone(),
        agy: base.clone(),
        agy_prod: base.clone(),
        claude_oauth: format!("{base}/oauth"),
        codex_oauth: format!("{base}/oauth"),
        agy_oauth: format!("{base}/oauth"),
        origin: None,
    };
    let mut saved = Saved::default();
    for (n, id) in ids.iter().enumerate() {
        let mut a = account(id, n as i64 + 1, 18000);
        a.windows[0].used = 100.0;
        a.org = Some(format!("org-{id}"));
        for (who, g) in grants.iter().filter(|(who, _)| who == id) {
            let _ = who;
            a.credits.push(olo_token_pool::model::ResetCredit {
                id: (*g).into(),
                expires_at: Some(now() + 86400 + g.len() as i64 + n as i64),
                remaining: 1,
                usable: true,
                program: Some("cedar_ember".into()),
                clears: vec!["five_hour".into()],
                needs_limit: false,
                ..Default::default()
            });
        }
        saved.accounts.push(a);
        saved.credentials.insert((*id).into(), Credential { access: (*id).into(), refresh: None, expires_at: Some(now() + 3600), account_id: None });
    }
    let shared = Shared::new(saved, None, up, || {});
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (shared, addr, base.trim_start_matches("http://").to_owned())
}

async fn ask_claude(addr: SocketAddr) -> (u16, String) {
    let r = reqwest::Client::new().post(format!("http://{addr}/claude/v1/messages")).json(&json!({"model": "claude-opus-5-5", "messages": []})).send().await.unwrap();
    let who = r.headers().get("x-olo-pool-account").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    (r.status().as_u16(), who)
}

/// Two requests turned away together, every account out: one reset claimed,
/// and both served by it (Codex's review: each claimed one, two credits
/// for what one gave back). Sent to the gateway's own address, each went
/// to the host naming the host's own name, not the gateway's.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn two_turned_away_together_claim_one_reset() {
    let state = Arc::new(Claims { reset: Default::default(), made: Default::default(), hosts: Default::default() });
    let fake = claims_fake(state.clone(), vec![("a", "ga"), ("b", "gb")], std::time::Duration::from_millis(300), Arc::new(|_, _, _| (200, json!({"result": "reset"}))));
    let (_shared, addr, host) = out_of_quota(&["a", "b"], &[("a", "ga"), ("b", "gb")], fake).await;
    let (one, two) = tokio::join!(ask_claude(addr), async {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        ask_claude(addr).await
    });
    assert_eq!((one, two), ((200, "a".to_owned()), (200, "a".to_owned())));
    let made = state.made.lock().unwrap().clone();
    assert_eq!(made.iter().map(|m| m.1.as_str()).collect::<Vec<_>>(), ["ga"], "one reset for both");
    assert!(state.hosts.lock().unwrap().iter().all(|h| *h == host), "{:?} not {host}", state.hosts.lock().unwrap());
}

/// A handover holds every provider's claims while the new copy starts:
/// one being made is waited for (not past the limit given), and one
/// asked for while they're held, once the copy has retired, isn't made
/// (Codex's third review: a claim under way across a handover could be
/// made again by the new copy).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_handover_waits_for_a_claim_and_none_starts_across_it() {
    let state = Arc::new(Claims { reset: Default::default(), made: Default::default(), hosts: Default::default() });
    let fake = claims_fake(state.clone(), vec![("a", "ga")], std::time::Duration::from_millis(600), Arc::new(|_, _, _| (200, json!({"result": "reset"}))));
    let (shared, _addr, _host) = out_of_quota(&["a"], &[("a", "ga")], fake).await;
    let claiming = shared.clone();
    let claim = tokio::spawn(async move { claiming.redeem("a").await });
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // (From a thread of its own, as the kit's upgrade thread is.)
    let s = shared.clone();
    let (soon, later) = tokio::task::spawn_blocking(move || {
        let soon = s.claims_closed(std::time::Duration::from_millis(50)).is_some();
        let later = s.claims_closed(std::time::Duration::from_secs(5));
        (soon, later)
    })
    .await
    .unwrap();
    assert!(!soon, "the gates taken while a claim was under way");
    let held = later.expect("the gates, once the claim was made");
    assert!(claim.await.unwrap().is_ok());
    // Held, the copy retires: a claim asked for now isn't made.
    shared.drain.retire();
    let asked = shared.clone();
    let after = tokio::spawn(async move { asked.redeem("a").await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    drop(held);
    assert!(after.await.unwrap().is_err(), "a claim made by a copy that handed over");
    assert_eq!(state.made.lock().unwrap().len(), 1);
}

/// A claim left unclear (the provider answered 503: it may have gone
/// through): no other account's credit is claimed meanwhile (that could pay
/// twice for one reset), and the same claim, under the same request id, is
/// made again first.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn an_unclear_claim_is_made_again_before_any_other() {
    let state = Arc::new(Claims { reset: Default::default(), made: Default::default(), hosts: Default::default() });
    let answer: Answer = Arc::new(|org, _, n| if org == "org-a" && n == 1 { (503, json!({"error": "busy"})) } else { (200, json!({"result": "reset"})) });
    let fake = claims_fake(state.clone(), vec![("a", "ga"), ("b", "gb")], std::time::Duration::ZERO, answer);
    let (shared, addr, _) = out_of_quota(&["a", "b"], &[("a", "ga"), ("b", "gb")], fake).await;
    assert_eq!(ask_claude(addr).await.0, 429);
    assert_eq!(ask_claude(addr).await.0, 429);
    {
        let made = state.made.lock().unwrap();
        assert_eq!(made.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), ["org-a"], "another account's credit claimed while one claim was unclear");
    }
    assert!(shared.snapshot().account("a").unwrap().redeeming.is_some(), "the unclear claim forgotten");
    // Asked again (by hand here): the same claim, the same id; then served.
    shared.redeem("a").await.unwrap();
    let made = state.made.lock().unwrap().clone();
    assert_eq!(made.len(), 2);
    assert_eq!((&made[0].1, &made[0].2), (&made[1].1, &made[1].2), "made again under another id");
    assert_eq!(ask_claude(addr).await, (200, "a".to_owned()));
    assert!(state.made.lock().unwrap().iter().all(|m| m.0 == "org-a"));
}

/// One account, two grants that would let the request through: the first
/// refused (nothing spent), the second is claimed (Codex's review: the
/// search ended at the first).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_grant_then_the_same_accounts_next() {
    let state = Arc::new(Claims { reset: Default::default(), made: Default::default(), hosts: Default::default() });
    let answer: Answer = Arc::new(|_, grant, _| if grant == "g1" { (200, json!({"result": "cooldown"})) } else { (200, json!({"result": "reset"})) });
    let fake = claims_fake(state.clone(), vec![("a", "g1"), ("a", "g22")], std::time::Duration::ZERO, answer);
    let (_shared, addr, _) = out_of_quota(&["a"], &[("a", "g1"), ("a", "g22")], fake).await;
    assert_eq!(ask_claude(addr).await, (200, "a".to_owned()));
    let made = state.made.lock().unwrap().clone();
    assert_eq!(made.iter().map(|m| m.1.as_str()).collect::<Vec<_>>(), ["g1", "g22"]);
}
use std::time::Duration;

fn claimed_grants(state: &Claims) -> Vec<String> {
    state.made.lock().unwrap().iter().map(|r| r.1.clone()).collect()
}

fn claims_state() -> Arc<Claims> {
    Arc::new(Claims { reset: Default::default(), made: Default::default(), hosts: Default::default() })
}

/// While a claim is unclear, no credit is claimed by any way in: by hand
/// on another account (Codex's third look: `redeem("b")` claimed B's).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn no_claim_by_hand_while_one_is_unclear() {
    let state = claims_state();
    let grants = [("a", "ga"), ("b", "gb")];
    let fake = claims_fake(state.clone(), grants.to_vec(), Duration::ZERO, Arc::new(|org, _, _| if org == "org-a" { (503, json!({})) } else { (200, json!({"result": "reset"})) }));
    let (s, addr, _) = out_of_quota(&["a", "b"], &grants, fake).await;
    assert_eq!(ask_claude(addr).await.0, 429);
    assert!(s.snapshot().account("a").unwrap().redeeming.is_some());
    assert!(s.redeem("b").await.is_err(), "claimed by hand while another was unclear");
    assert_eq!(claimed_grants(&state), ["ga"]);
}

/// An unclear claim that can't be made again now (its sign-in can't be
/// renewed) stops claims, never lets another account's through (Codex's
/// third look: B's was claimed with A's still pending).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn an_unclear_claim_that_cant_go_again_stops_claims() {
    let state = claims_state();
    let grants = [("a", "ga"), ("b", "gb")];
    let fake = claims_fake(state.clone(), grants.to_vec(), Duration::ZERO, Arc::new(|_, _, _| (200, json!({"result": "reset"}))));
    let (s, addr, _) = out_of_quota(&["a", "b"], &grants, fake).await;
    {
        let mut p = s.pool.lock().unwrap();
        let a = p.account_mut("a").unwrap();
        a.redeeming = Some(("ga".into(), "prior-id".into()));
        a.redeem_tried = Some(now() - 20);
        let c = p.saved.credentials.get_mut("a").unwrap();
        c.expires_at = Some(now() - 10);
        c.refresh = None;
    }
    assert_eq!(ask_claude(addr).await.0, 429);
    assert!(s.snapshot().account("a").unwrap().redeeming.is_some());
    assert!(claimed_grants(&state).is_empty(), "{:?}", claimed_grants(&state));
}

/// A claim refused as the account wasn't out after all (`not_limited`):
/// read again, that account serves, and no other credit is claimed
/// (Codex's third look: B's was).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_frees_the_account_claims_nothing_more() {
    let state = claims_state();
    let grants = [("a", "ga"), ("b", "gb")];
    let st = state.clone();
    let fake = claims_fake(
        state.clone(),
        grants.to_vec(),
        Duration::ZERO,
        Arc::new(move |org, _, _| {
            if org == "org-a" {
                st.reset.lock().unwrap().push("a".into());
                (200, json!({"result": "not_limited"}))
            } else {
                (200, json!({"result": "reset"}))
            }
        }),
    );
    let (_s, addr, _) = out_of_quota(&["a", "b"], &grants, fake).await;
    assert_eq!(ask_claude(addr).await, (200, "a".to_owned()));
    assert_eq!(claimed_grants(&state), ["ga"]);
}

/// A 429 for a request sent before an account's reset, coming after it,
/// doesn't put the account back at its limit, so no second credit is
/// claimed (Codex's third look: B's was, though A had been reset).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_rejection_from_before_a_reset_is_stale() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let state = claims_state();
    let grants = [("a", "ga"), ("b", "gb")];
    let fallback = claims_fake(state.clone(), grants.to_vec(), Duration::ZERO, Arc::new(|_, _, _| (200, json!({"result": "reset"}))));
    let (began, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    let signals = (began.clone(), release.clone());
    let counter = Arc::new(AtomicUsize::new(0));
    let st = state.clone();
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move |h: HeaderMap| {
                let (began, release) = signals.clone();
                let st = st.clone();
                let n = counter.fetch_add(1, SeqCst);
                async move {
                    let ready = st.reset.lock().unwrap().contains(&token(&h));
                    // (The first, held until another request has had A reset.)
                    if n == 0 {
                        began.notify_one();
                        tokio::time::timeout(Duration::from_secs(4), release.notified()).await.unwrap();
                    }
                    if ready {
                        return axum::Json(json!({})).into_response();
                    }
                    Response::builder()
                        .status(429)
                        .header("anthropic-ratelimit-unified-status", "rejected")
                        .header("anthropic-ratelimit-unified-representative-claim", "five_hour")
                        .header("anthropic-ratelimit-unified-reset", (now() + 18000).to_string())
                        .body(Body::from("{}"))
                        .unwrap()
                }
            }),
        )
        .fallback_service(fallback);
    let (s, addr, _) = out_of_quota(&["a", "b"], &grants, fake).await;
    s.pool.lock().unwrap().account_mut("a").unwrap().windows[0].used = 10.0;
    let slow = tokio::spawn(ask_claude(addr));
    tokio::time::timeout(Duration::from_secs(4), began.notified()).await.unwrap();
    assert_eq!(ask_claude(addr).await, (200, "a".to_owned()));
    release.notify_one();
    assert_eq!(slow.await.unwrap(), (200, "a".to_owned()));
    assert_eq!(claimed_grants(&state), ["ga"]);
}

/// A redirect goes back to the client, as Codex would get it (it follows
/// it itself): the pool never follows it, nor sends the request again when
/// where it points can't be reached (Codex's third look: sent twice).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_goes_back_to_the_client() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let fake = Router::new().route(
        "/backend-api/codex/responses",
        post(move || {
            count.fetch_add(1, SeqCst);
            async move { Response::builder().status(307).header("Location", "http://127.0.0.1:1/elsewhere").body(Body::empty()).unwrap() }
        }),
    );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    saved.accounts.push(Account::new("a".into(), "a".into(), Provider::Codex));
    saved.credentials.insert("a".into(), cred("sample"));
    let s = Shared::new(saved, None, Upstreams::fake(&base), || {});
    let r = gateway::serve(s, Provider::Codex, "responses".into(), None, hyper::Method::POST, HeaderMap::new(), Default::default(), axum::body::Bytes::from_static(b"{}")).await;
    assert_eq!((r.status().as_u16(), calls.load(SeqCst)), (307, 1));
}

/// Answers with nothing in them end at once: an empty one's connection is
/// kept, a HEAD's (its length the representation's) completes; and usage
/// is counted only from an answer that decoded whole (one cut short of its
/// gzip trailer counts none).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn empty_answers_end_and_only_whole_ones_count() {
    use olo_token_pool::model::Outcome;
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(br#"{"usage":{"output_tokens":7}}"#).unwrap();
    let mut cut = enc.finish().unwrap();
    cut.truncate(cut.len() - 8);
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move || {
                let bytes = cut.clone();
                async move { Response::builder().header("content-encoding", "gzip").header("content-type", "application/json").body(Body::from(bytes)).unwrap() }
            })
            .head(|| async { Response::builder().header("content-length", 47).body(Body::empty()).unwrap() }),
        )
        .route("/v1/empty", post(|| async { Response::builder().header("content-length", 0).body(Body::empty()).unwrap() }));
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    saved.accounts.push(account("a", 1, 18000));
    saved.credentials.insert("a".into(), cred("sample"));
    let s = Shared::new(saved, None, Upstreams::fake(&base), || {});
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(s.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let c = reqwest::Client::builder().no_gzip().no_deflate().no_brotli().no_zstd().build().unwrap();
    let url = format!("http://{addr}/claude/v1/messages");
    let last = || {
        let p = s.snapshot();
        p.served.back().map(|v| (v.request.outcome, v.request.usage.output_tokens))
    };
    c.post(format!("http://{addr}/claude/v1/empty")).body("{}").send().await.unwrap().bytes().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s.exact().idle(), 1, "an empty answer's connection not kept");
    let r = c.head(&url).send().await.unwrap();
    assert_eq!(r.headers().get("content-length").and_then(|v| v.to_str().ok()), Some("47"));
    assert!(r.bytes().await.unwrap().is_empty());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(last(), Some((Outcome::Completed, 0)));
    let r = c.post(&url).body("{}").send().await.unwrap();
    assert!(!r.bytes().await.unwrap().is_empty());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(last().map(|(_, tokens)| tokens), Some(0), "usage counted from an answer that didn't decode whole");
}

/// After a refusal, the account that can serve now serves, whichever ranks
/// first (Codex's third look: the one ranked first had been tried, and the
/// request was answered 429 though B could serve).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn after_a_refusal_whoever_can_serve_does() {
    let state = claims_state();
    let st = state.clone();
    let grants = [("b", "gb")];
    let fake = claims_fake(
        state.clone(),
        grants.to_vec(),
        Duration::ZERO,
        Arc::new(move |_, _, _| {
            st.reset.lock().unwrap().push("b".into());
            (200, json!({"result": "not_limited"}))
        }),
    );
    let (s, addr, _) = out_of_quota(&["a", "b"], &grants, fake).await;
    {
        let mut p = s.pool.lock().unwrap();
        let a = p.account_mut("a").unwrap();
        a.windows[0].used = 10.0;
        a.windows[0].resets_at = Some(now() + 7200);
        let c = p.saved.credentials.get_mut("a").unwrap();
        c.expires_at = Some(now() - 1);
        c.refresh = Some("fixture".into());
    }
    assert_eq!(ask_claude(addr).await, (200, "b".to_owned()));
}

/// An answer for a sign-in replaced while it came: its cookies go to the
/// old sign-in's jar, never the new one's (Codex's third look: the new jar
/// got the old answer's cookie).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn an_old_sign_ins_cookies_stay_its_own() {
    let (arrived, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    let signals = (arrived.clone(), release.clone());
    let fake = Router::new().route(
        "/v1/messages",
        post(move || {
            let (arrived, release) = signals.clone();
            async move {
                arrived.notify_one();
                tokio::time::timeout(Duration::from_secs(4), release.notified()).await.unwrap();
                Response::builder().header("set-cookie", "marker=old; Path=/v1").body(Body::from("{}")).unwrap()
            }
        }),
    );
    let (s, addr, _) = out_of_quota(&["a"], &[], fake).await;
    s.pool.lock().unwrap().account_mut("a").unwrap().windows[0].used = 10.0;
    let request = tokio::spawn(ask_claude(addr));
    tokio::time::timeout(Duration::from_secs(4), arrived.notified()).await.unwrap();
    s.reauth("a", cred("replacement"));
    release.notify_one();
    let _ = request.await.unwrap();
    assert_eq!(olo_token_pool::likeness::cookie(&s.jar("a"), "api.anthropic.com", "/v1/messages"), None);
}

/// The account id named escaped (its first character as `1`) is
/// replaced whole, where it is: the person's words that name it untouched
/// (Codex's third look: the escape's last digit was taken for the id's
/// first, and the id came out starting with ':').
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn an_escaped_account_id_is_replaced_whole() {
    let id = "escaped";
    let (theirs, ours) = ("11111111-2222-3333-4444-555555555555", "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    let fake = Router::new().route("/v1/messages", post(|body: axum::body::Bytes| async move { body }));
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    saved.accounts.push(account(id, 1, 100));
    saved.credentials.insert(id.into(), cred("fixture"));
    let s = Shared::new(saved, None, Upstreams::fake(&base), || {});
    s.keep_capture(
        id,
        olo_token_pool::capture::Capture {
            provider: Provider::Claude,
            version: "0".into(),
            installed: String::new(),
            account: id.into(),
            at: now(),
            requests: vec![],
            account_uuid: Some(ours.into()),
            hellos: vec![],
        },
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(s, addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let inner = format!(r#"{{"account_uuid":"1{}"}}"#, &theirs[1..]);
    let body = json!({"metadata": {"user_id": inner}, "messages": [theirs]}).to_string();
    let v: Value = reqwest::Client::new().post(format!("http://{addr}/claude/v1/messages")).header("content-type", "application/json").body(body).send().await.unwrap().json().await.unwrap();
    let named: Value = serde_json::from_str(v["metadata"]["user_id"].as_str().unwrap()).unwrap();
    assert_eq!(named["account_uuid"], ours);
    assert_eq!(v["messages"][0], theirs);
}

/// A capture's client is started with every descriptor of the pool's
/// marked to close on exec, not closed before it: closed, the channel by
/// which a failed start is told went too, and the start looked to work
/// (Codex's third look: `spawn` was Ok and the child aborted).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[test]
fn a_failed_start_is_told_with_descriptors_marked() {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new("/usr/bin/true");
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Err(std::io::Error::from_raw_os_error(libc::EINVAL))
        });
    }
    assert_eq!(cmd.spawn().err().and_then(|e| e.raw_os_error()), Some(libc::EINVAL));
}

/// Each account's own reads go on connections of its own, a capture or
/// not (Codex's third look: two accounts' quota reads shared one).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn each_accounts_reads_on_its_own_connection() {
    use axum::extract::ConnectInfo;
    let seen = Arc::new(Mutex::new(Vec::<(String, SocketAddr)>::new()));
    let log = seen.clone();
    let fake = Router::new().route(
        "/api/oauth/usage",
        get(move |ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push((token(&headers), peer));
                axum::Json(json!({"five_hour": {"utilization": 10.0, "resets_at": now() + 7200}}))
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, fake.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap() });
    let mut saved = Saved::default();
    for id in ["a", "b"] {
        saved.accounts.push(account(id, 1, 3600));
        saved.credentials.insert(id.into(), cred(id));
    }
    let s = Shared::new(saved, None, Upstreams::fake(&format!("http://{addr}")), || {});
    s.sync(Some("a")).await;
    s.sync(Some("b")).await;
    let rows = seen.lock().unwrap().clone();
    let socket = |who: &str| rows.iter().filter(|(t, _)| t == who).map(|(_, p)| *p).collect::<std::collections::HashSet<_>>();
    assert!(socket("a").is_disjoint(&socket("b")), "two accounts' reads on one connection: {rows:?}");
}

/// End-to-end reproduction of why `olo-pool-host` missed Claude Code resets
/// (Ben, 2026-11-27):
/// 1) Hosted keeper (`set_hosted()`, `kept_on: None`) had no capture, and
///    Anthropic rejects `cedar_ember` with `eligible: false, surface` unless
///    `User-Agent` is `claude-cli/... (external, cli)`.
/// 2) Grants with `use_requires_limit: true` can be cached with
///    `usable_now: false, unavailable_reason: "needs_limit"` or absent from a
///    stale cache until exhaustion refreshes credits.
/// 3) Missing `account.org` is healed from `/api/oauth/profile` before
///    claiming `/api/organizations/{org}/reset_rate_limits`.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn hosted_keeper_discovers_claude_resets_heals_org_and_claims_on_exhaustion() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let reset = Arc::new(AtomicBool::new(false));
    let redeemed = Arc::new(AtomicUsize::new(0));
    let (r1, r2, r3, n) = (reset.clone(), reset.clone(), reset.clone(), redeemed.clone());
    let is_cli_ua = |h: &HeaderMap| h.get("user-agent").and_then(|v| v.to_str().ok()).is_some_and(|ua| ua.starts_with("claude-cli/") && ua.contains("(external, cli)"));
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move || {
                let reset = r1.clone();
                async move {
                    if reset.load(SeqCst) {
                        Response::builder().header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":5,"output_tokens":7}}"#)).unwrap()
                    } else {
                        Response::builder()
                            .status(429)
                            .header("anthropic-ratelimit-unified-status", "rejected")
                            .header("anthropic-ratelimit-unified-representative-claim", "seven_day")
                            .header("anthropic-ratelimit-unified-reset", (now() + 3 * 86400).to_string())
                            .body(Body::from("{}"))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/api/oauth/usage",
            get(move |h: HeaderMap| {
                let reset = r2.clone();
                async move {
                    let is_reset = reset.load(SeqCst);
                    let cedar = if !is_cli_ua(&h) {
                        json!({"eligible": false, "ineligible_reason": "surface", "grants": []})
                    } else if is_reset {
                        json!({"eligible": true, "at_limit": false, "grants": []})
                    } else {
                        json!({
                            "eligible": true,
                            "at_limit": false,
                            "grants": [{
                                "id": "full-reset-2611",
                                "type": "full",
                                "label": "Full Reset",
                                "resets_left": 1,
                                "paused": false,
                                "usable_now": false,
                                "use_requires_limit": true,
                                "unavailable_reason": "needs_limit",
                                "clears": ["five_hour", "seven_day"],
                                "ends_at": now() + 86400
                            }]
                        })
                    };
                    axum::Json(json!({
                        "seven_day": {"utilization": if is_reset { 0.0 } else { 100.0 }, "resets_at": now() + 3 * 86400},
                        "cedar_ember": cedar
                    }))
                }
            }),
        )
        .route(
            "/api/oauth/profile",
            get(move |h: HeaderMap| async move {
                let ua = h.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
                assert!(ua.starts_with("claude-code/"), "profile request must carry Claude Code UA, got {ua:?}");
                assert!(!h.contains_key("anthropic-beta"), "profile request must not carry anthropic-beta");
                axum::Json(json!({"organization": {"uuid": "org-healed"}, "account": {"uuid": "acct-1"}}))
            }),
        )
        .route(
            "/api/organizations/{org}/reset_rate_limits",
            post(move |axum::extract::Path(org): axum::extract::Path<String>, h: HeaderMap, body: axum::body::Bytes| {
                let (reset, n) = (r3.clone(), n.clone());
                async move {
                    assert!(is_cli_ua(&h), "reset request must carry Claude CLI UA");
                    assert_eq!(h.get_all("content-type").iter().count(), 1, "uncaptured reset POST must carry exactly one Content-Type header");
                    assert_eq!(org, "org-healed");
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!((v["grant_id"].as_str(), v["program"].as_str()), (Some("full-reset-2611"), Some("cedar_ember")));
                    n.fetch_add(1, SeqCst);
                    reset.store(true, SeqCst);
                    axum::Json(json!({"result": "reset"}))
                }
            }),
        );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "Work".into(), Provider::Claude);
    a.created = 1;
    a.org = None; // missing org -> must heal via /api/oauth/profile
    a.windows = vec![olo_token_pool::model::Window { name: "seven_day".into(), label: "Weekly".into(), used: 95.0, resets_at: Some(now() + 3 * 86400), models: vec![] }];
    saved.accounts.push(a);
    saved.credentials.insert("a".into(), cred("ok"));
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});
    shared.set_hosted();

    // Send through proxy path (as `olo-pool-host` does) with no capture and empty cached credits.
    let mut h = HeaderMap::new();
    h.insert("content-type", "application/json".parse().unwrap());
    let body = axum::body::Bytes::from(json!({"model": "claude-opus-5-5", "messages": []}).to_string());
    let r = gateway::serve(shared.clone(), Provider::Claude, "messages".into(), None, axum::http::Method::POST, h, axum::http::Extensions::new(), body).await;
    assert_eq!(r.status(), 200, "hosted keeper must discover, heal org, claim needs_limit reset, and succeed");
    assert_eq!(redeemed.load(SeqCst), 1);
    let p = shared.snapshot();
    let a = p.account("a").unwrap();
    assert_eq!(a.org.as_deref(), Some("org-healed"));
    assert!(a.redeeming.is_none());
    assert!(a.credits.is_empty());
}

/// If a Claude account is missing `org` and `/api/oauth/profile` cannot heal it,
/// `redeem_locked` must fail cleanly before setting `a.redeeming` so the error
/// does not strand a pending claim and block every other Claude account.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn missing_org_does_not_strand_redeeming_and_allows_next_account_to_claim() {
    let state = claims_state();
    let grants = [("a", "ga"), ("b", "gb")];
    let fake = claims_fake(state.clone(), grants.to_vec(), Duration::ZERO, Arc::new(|_, _, _| (200, json!({"result": "reset"})))).route("/api/oauth/profile", get(|| async { StatusCode::NOT_FOUND }));
    let (shared, addr, _) = out_of_quota(&["a", "b"], &grants, fake).await;
    shared.pool.lock().unwrap().account_mut("a").unwrap().org = None;

    assert_eq!(ask_claude(addr).await, (200, "b".to_owned()));
    assert_eq!(claimed_grants(&state), ["gb"]);
    assert!(shared.snapshot().account("a").unwrap().redeeming.is_none(), "missing org must never leave a stranded redeeming lock");
}

/// If every cached reset credit candidate fails definitively (e.g. refused),
/// `redeem_kept_locked` performs one bounded stale-credit refresh so another
/// account with a newly available credit can still rescue the request.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn refused_cached_candidate_triggers_stale_refresh_and_claims_next_account() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let b_reset = Arc::new(AtomicBool::new(false));
    let (br1, br2) = (b_reset.clone(), b_reset.clone());
    let fake = Router::new()
        .route(
            "/v1/messages",
            post(move |h: HeaderMap| {
                let br = br1.clone();
                async move {
                    if token(&h) == "b" && br.load(SeqCst) {
                        Response::builder().header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":2,"output_tokens":3}}"#)).unwrap()
                    } else {
                        Response::builder()
                            .status(429)
                            .header("anthropic-ratelimit-unified-status", "rejected")
                            .header("anthropic-ratelimit-unified-representative-claim", "seven_day")
                            .header("anthropic-ratelimit-unified-reset", (now() + 3 * 86400).to_string())
                            .body(Body::from("{}"))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/api/oauth/usage",
            get(move |h: HeaderMap| {
                let br = br2.clone();
                async move {
                    let who = token(&h);
                    let is_reset = who == "b" && br.load(SeqCst);
                    let grants = if who == "b" && !is_reset { json!([{"id": "gb-fresh", "resets_left": 1, "usable_now": true, "clears": ["seven_day"], "ends_at": now() + 86400}]) } else { json!([]) };
                    axum::Json(json!({
                        "seven_day": {"utilization": if is_reset { 0.0 } else { 100.0 }, "resets_at": now() + 3 * 86400},
                        "cedar_ember": {"eligible": true, "grants": grants}
                    }))
                }
            }),
        )
        .route(
            "/api/organizations/{org}/reset_rate_limits",
            post(move |axum::extract::Path(org): axum::extract::Path<String>| {
                let b_reset = b_reset.clone();
                async move {
                    if org == "org-a" {
                        (StatusCode::BAD_REQUEST, axum::Json(json!({"error": {"message": "grant already spent"}}))).into_response()
                    } else {
                        b_reset.store(true, SeqCst);
                        axum::Json(json!({"result": "reset"})).into_response()
                    }
                }
            }),
        );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "A".into(), Provider::Claude);
    a.created = 1;
    a.org = Some("org-a".into());
    a.windows = vec![olo_token_pool::model::Window { name: "seven_day".into(), label: "Weekly".into(), used: 100.0, resets_at: Some(now() + 3 * 86400), models: vec![] }];
    a.credits = vec![olo_token_pool::model::ResetCredit {
        id: "ga-stale".into(),
        expires_at: Some(now() + 86400),
        remaining: 1,
        usable: true,
        program: Some("cedar_ember".into()),
        clears: vec!["seven_day".into()],
        ..Default::default()
    }];
    let mut b = Account::new("b".into(), "B".into(), Provider::Claude);
    b.created = 2;
    b.org = Some("org-b".into());
    b.windows = vec![olo_token_pool::model::Window { name: "seven_day".into(), label: "Weekly".into(), used: 100.0, resets_at: Some(now() + 3 * 86400), models: vec![] }];
    // b starts with empty cached credits -> discovered only if stale refresh runs after a's refusal!
    saved.accounts.extend([a, b]);
    saved.credentials.insert("a".into(), cred("a"));
    saved.credentials.insert("b".into(), cred("b"));
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});

    let mut h = HeaderMap::new();
    h.insert("content-type", "application/json".parse().unwrap());
    let body = axum::body::Bytes::from(json!({"model": "claude-opus-5-5", "messages": []}).to_string());
    let r = gateway::serve(shared.clone(), Provider::Claude, "messages".into(), None, axum::http::Method::POST, h, axum::http::Extensions::new(), body).await;
    assert_eq!(r.status(), 200, "refusal on cached account a must refresh stale credits on b and succeed");
    assert_eq!(r.headers().get("x-olo-pool-account").and_then(|v| v.to_str().ok()), Some("B"));
}

/// A pre-send TCP connection refusal before bytes leave the pool must classify
/// as `Failure::NotSent` (`Claimed::NotNow`) and clear a newly persisted
/// `a.redeeming` instead of stranding the provider claim lock.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn presend_connect_error_does_not_strand_redeeming() {
    // Bind and immediately drop a loopback listener so the port refuses connections immediately.
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "A".into(), Provider::Claude);
    a.created = 1;
    a.org = Some("org-a".into());
    a.windows = vec![olo_token_pool::model::Window { name: "seven_day".into(), label: "Weekly".into(), used: 100.0, resets_at: Some(now() + 3 * 86400), models: vec![] }];
    a.credits = vec![olo_token_pool::model::ResetCredit {
        id: "ga".into(),
        expires_at: Some(now() + 86400),
        remaining: 1,
        usable: true,
        program: Some("cedar_ember".into()),
        clears: vec!["seven_day".into()],
        ..Default::default()
    }];
    saved.accounts.push(a);
    saved.credentials.insert("a".into(), cred("a"));
    let shared = Shared::new(saved, None, Upstreams::fake(&format!("http://127.0.0.1:{closed_port}")), || {});

    let err = shared.redeem_credit("a", None, gateway::Why::Asked).await.expect_err("connect refusal must fail");
    assert!(matches!(err, gateway::Claimed::NotNow(_)), "pre-send connect failure must be NotNow, got {err:?}");
    assert!(shared.snapshot().account("a").unwrap().redeeming.is_none(), "pre-send connect error must not strand a.redeeming");
}

/// A narrow `five_hour` reset must NOT clear `a.paid` when `a.paid.meter` is
/// `"seven_day"` (nor clear `seven_day` itself).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn partial_five_hour_reset_preserves_seven_day_paid_mark() {
    let fake = Router::new().route("/api/organizations/{org}/reset_rate_limits", post(|| async { axum::Json(json!({"result": "reset"})) })).route(
        "/api/oauth/usage",
        get(|| async {
            axum::Json(json!({
                "five_hour": {"utilization": 0.0, "resets_at": now() + 5 * 3600},
                "seven_day": {"utilization": 100.0, "resets_at": now() + 3 * 86400},
                "cedar_ember": {"eligible": true, "grants": []}
            }))
        }),
    );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "A".into(), Provider::Claude);
    a.created = 1;
    a.org = Some("org-a".into());
    a.windows = vec![
        olo_token_pool::model::Window { name: "five_hour".into(), label: "5-hour".into(), used: 100.0, resets_at: Some(now() + 3 * 3600), models: vec![] },
        olo_token_pool::model::Window { name: "seven_day".into(), label: "Weekly".into(), used: 100.0, resets_at: Some(now() + 3 * 86400), models: vec![] },
    ];
    a.paid = Some(olo_token_pool::model::PaidFor { until: now() + 3 * 86400, meter: "seven_day".into(), at: 0 });
    a.credits = vec![olo_token_pool::model::ResetCredit {
        id: "g-5h".into(),
        expires_at: Some(now() + 86400),
        remaining: 1,
        usable: true,
        program: Some("cedar_ember".into()),
        clears: vec!["five_hour".into()],
        ..Default::default()
    }];
    saved.accounts.push(a);
    saved.credentials.insert("a".into(), cred("a"));
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});

    shared.redeem_credit("a", Some("g-5h"), gateway::Why::Asked).await.unwrap();
    let snap = shared.snapshot();
    let after = snap.account("a").unwrap();
    assert_eq!(after.paid.as_ref().map(|p| p.meter.as_str()), Some("seven_day"), "five_hour reset must not clear seven_day paid mark");
    assert_eq!(after.windows.iter().find(|w| w.name == "five_hour").unwrap().used, 0.0);
    assert_eq!(after.windows.iter().find(|w| w.name == "seven_day").unwrap().used, 100.0);
}

/// When Codex returns 429 with `Retry-After` only (no window headers), the
/// cooldown has no exhausted window in cache; `refresh_credits_if_stale` must
/// also fetch Codex usage so the exhausted weekly window + credit are seen and
/// claimed automatically.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn codex_cooldown_without_exhausted_window_fetches_usage_and_claims_reset() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let reset = Arc::new(AtomicBool::new(false));
    let (r1, r2, r3) = (reset.clone(), reset.clone(), reset.clone());
    let fake = Router::new()
        .route(
            "/backend-api/codex/responses",
            post(move || {
                let reset = r1.clone();
                async move {
                    if reset.load(SeqCst) {
                        Response::builder().header("content-type", "application/json").body(Body::from(r#"{"usage":{"input_tokens":4,"output_tokens":6}}"#)).unwrap()
                    } else {
                        Response::builder().status(429).header("retry-after", "3600").body(Body::from("{}")).unwrap()
                    }
                }
            }),
        )
        .route(
            "/backend-api/wham/usage",
            get(move || {
                let reset = r2.clone();
                async move {
                    let is_reset = reset.load(SeqCst);
                    axum::Json(json!({
                        "rate_limit": {
                            "secondary_window": {
                                "used_percent": if is_reset { 0.0 } else { 100.0 },
                                "limit_window_seconds": 604800,
                                "reset_at": now() + 3 * 86400
                            }
                        }
                    }))
                }
            }),
        )
        .route(
            "/backend-api/wham/rate-limit-reset-credits",
            get(move || {
                let reset = r3.clone();
                async move {
                    if reset.load(SeqCst) {
                        axum::Json(json!({"available_count": 0, "credits": []}))
                    } else {
                        axum::Json(json!({
                            "available_count": 1,
                            "credits": [{"id": "cx-1", "expires_at": now() + 86400}]
                        }))
                    }
                }
            }),
        )
        .route(
            "/backend-api/wham/rate-limit-reset-credits/consume",
            post(move || {
                let reset = reset.clone();
                async move {
                    reset.store(true, SeqCst);
                    axum::Json(json!({"code": "reset"}))
                }
            }),
        );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("cx".into(), "Codex".into(), Provider::Codex);
    a.created = 1;
    saved.accounts.push(a);
    saved.credentials.insert("cx".into(), Credential { access: "cx-tok".into(), refresh: Some("r".into()), expires_at: Some(now() + 3600), account_id: Some("acct-cx".into()) });
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});

    let mut h = HeaderMap::new();
    h.insert("content-type", "application/json".parse().unwrap());
    let body = axum::body::Bytes::from(json!({"model": "gpt-6.2-astra", "input": []}).to_string());
    let r = gateway::serve(shared, Provider::Codex, "responses".into(), None, axum::http::Method::POST, h, axum::http::Extensions::new(), body).await;
    assert_eq!(r.status(), 200, "Codex cooldown with Retry-After must fetch usage + reset credit and succeed");
}

/// Regression for Astra R2 #7: an older slow `sync` response finishing after a
/// newer `sync` discovered a grant must NOT overwrite the newer read's credits.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn older_concurrent_sync_cannot_overwrite_newer_credit_read() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use tokio::sync::Notify;

    let credit_calls = Arc::new(AtomicUsize::new(0));
    let first_started = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());
    let (cc, fs, rf) = (credit_calls.clone(), first_started.clone(), release_first.clone());

    let fake = Router::new().route(
        "/api/oauth/usage",
        get(move |axum::extract::RawQuery(q): axum::extract::RawQuery| {
            let (cc, fs, rf) = (cc.clone(), fs.clone(), rf.clone());
            async move {
                if q.as_deref().is_some_and(|s| s.contains("cedar_ember")) {
                    let n = cc.fetch_add(1, SeqCst);
                    if n == 0 {
                        fs.notify_one();
                        rf.notified().await;
                        // Older slow response returns empty grants.
                        return axum::Json(json!({"seven_day": {"utilization": 50.0, "resets_at": now() + 3 * 86400}, "cedar_ember": {"eligible": true, "grants": []}}));
                    }
                    // Newer response returns 1 fresh grant.
                    return axum::Json(json!({
                        "seven_day": {"utilization": 50.0, "resets_at": now() + 3 * 86400},
                        "cedar_ember": {"eligible": true, "grants": [{"id": "g-new", "resets_left": 1, "usable_now": true, "clears": ["seven_day"], "ends_at": now() + 86400}]}
                    }));
                }
                axum::Json(json!({"seven_day": {"utilization": 50.0, "resets_at": now() + 3 * 86400}}))
            }
        }),
    );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "A".into(), Provider::Claude);
    a.created = 1;
    a.org = Some("org-a".into());
    saved.accounts.push(a);
    saved.credentials.insert("a".into(), cred("a"));
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});

    let s1 = shared.clone();
    let slow = tokio::spawn(async move { s1.sync(Some("a")).await });
    first_started.notified().await;
    // Complete a newer sync while the older one is still waiting on its credits call.
    shared.sync(Some("a")).await;
    assert_eq!(shared.snapshot().account("a").unwrap().credits.len(), 1);
    // Release the older response: it MUST NOT wipe the newer grant!
    release_first.notify_one();
    slow.await.unwrap();
    assert_eq!(shared.snapshot().account("a").unwrap().credits.len(), 1, "older sync must never overwrite newer credits");
}

/// Antigravity gateway end-to-end:
/// 1) Form-urlencoded OAuth token refresh preserves existing `refresh_token` when Google omits it.
/// 2) `loadCodeAssist` discovers `cloudaicompanionProject` (`org`) and tier (`plan`).
/// 3) Request JSON `"project"` is rewritten to the chosen pooled account's project on failover.
/// 4) SSE `usageMetadata` counts `promptTokenCount` + `candidatesTokenCount + thoughtsTokenCount`.
/// 5) `consumedCredits` marks paid-credit fallback so subsequent requests switch to another account.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn antigravity_oauth_project_rewrite_sse_usage_and_paid_credits() {
    let seen_projects: Arc<Mutex<Vec<(String, String)>>> = Default::default();
    let seen_oauth: Arc<Mutex<Vec<String>>> = Default::default();
    let (sp, so) = (seen_projects.clone(), seen_oauth.clone());
    let fake = Router::new()
        .route(
            "/oauth",
            post(move |h: HeaderMap, body: axum::body::Bytes| {
                let so = so.clone();
                async move {
                    let ct = h.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
                    assert!(ct.contains("application/x-www-form-urlencoded"), "Google OAuth refresh must be form-urlencoded: {ct}");
                    let s = String::from_utf8(body.to_vec()).unwrap();
                    so.lock().unwrap().push(s.clone());
                    assert!(s.contains("grant_type=refresh_token") && s.contains("refresh_token=1%2F%2Frefresh-a"), "{s}");
                    // Google OAuth intentionally omits `refresh_token` in refresh responses.
                    axum::Json(json!({"access_token": "fresh-a", "expires_in": 3600, "token_type": "Bearer"}))
                }
            }),
        )
        .route(
            "/v1internal:loadCodeAssist",
            post(|h: HeaderMap| async move {
                match token(&h).as_str() {
                    "fresh-a" => axum::Json(json!({"cloudaicompanionProject": "proj-a", "currentTier": {"id": "g1-pro-tier", "name": "Google One AI Pro"}})),
                    _ => axum::Json(json!({"cloudaicompanionProject": {"id": "proj-b"}, "currentTier": {"name": "Workspace Dev"}})),
                }
            }),
        )
        .route(
            "/v1internal:retrieveUserQuotaSummary",
            post(|| async {
                axum::Json(json!({
                    "buckets": [{"bucketId": "g_neon:5h", "displayName": "Gemini 4 Neon 5-hour", "remainingFraction": 0.8, "resetTime": chrono::DateTime::from_timestamp(now() + 3 * 3600, 0).unwrap().to_rfc3339(), "models": ["gemini-4-neon"]}]
                }))
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            post(move |h: HeaderMap, body: axum::body::Bytes| {
                let sp = sp.clone();
                async move {
                    let t = token(&h);
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    let proj = v["project"].as_str().unwrap_or("").to_owned();
                    sp.lock().unwrap().push((t.clone(), proj));
                    let sse = if t == "fresh-a" {
                        // Account A succeeds but reports `consumedCredits` (paid credits in use).
                        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}],\"usageMetadata\":{\"promptTokenCount\":15,\"candidatesTokenCount\":4,\"thoughtsTokenCount\":6}},\"consumedCredits\":[{\"creditAmount\":\"5\"}]}\n\n"
                    } else {
                        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"from-b\"}]}}],\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":2}}}\n\n"
                    };
                    Response::builder().header("content-type", "text/event-stream").body(Body::from(sse)).unwrap()
                }
            }),
        );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("agy-a".into(), "Agy A".into(), Provider::Antigravity);
    a.created = 1;
    let mut b = Account::new("agy-b".into(), "Agy B".into(), Provider::Antigravity);
    b.created = 2;
    saved.accounts.extend([a, b]);
    // Account A starts with an expired access token so OAuth refresh is exercised.
    saved.credentials.insert("agy-a".into(), Credential { access: "stale-a".into(), refresh: Some("1//refresh-a".into()), expires_at: Some(now() - 10), account_id: None });
    saved.credentials.insert("agy-b".into(), Credential { access: "tok-b".into(), refresh: Some("1//refresh-b".into()), expires_at: Some(now() + 3600), account_id: None });
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});

    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let client = reqwest::Client::new();

    // 1. First request goes to Account A: refreshes OAuth, discovers proj-a, rewrites `"project"`, counts SSE tokens, marks A as paid!
    let r1 = client
        .post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse"))
        .json(&json!({"model": "gemini-4-neon-high", "project": "client-own-project", "request": {"contents": []}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);
    assert_eq!(r1.headers()["x-olo-pool-account"], "Agy A");
    let _ = r1.text().await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let s = shared.snapshot();
        if s.open.is_empty() && s.account("agy-a").is_some_and(|a| a.total.requests == 1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let snap = shared.snapshot();
    let acct_a = snap.account("agy-a").unwrap();
    assert_eq!(snap.saved.credentials["agy-a"].refresh.as_deref(), Some("1//refresh-a"), "existing refresh_token must be preserved when Google omits it");
    assert_eq!((snap.saved.credentials["agy-a"].account_id.as_deref(), acct_a.plan.as_deref()), (Some("proj-a"), Some("Google One AI Pro")));
    assert_eq!((acct_a.total.requests, acct_a.total.input_tokens, acct_a.total.output_tokens), (1, 15, 10));
    assert!(acct_a.paid_until("gemini-4-neon", now()).is_some(), "consumedCredits must mark account as using paid credits");

    // 2. Second request routes to Account B (avoiding A's paid credits) and rewrites `"project"` to `"proj-b"`.
    let r2 = client
        .post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse"))
        .json(&json!({"model": "gemini-4-neon-high", "project": "client-own-project", "request": {"contents": []}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
    assert_eq!(r2.headers()["x-olo-pool-account"], "Agy B");
    let _ = r2.text().await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let s = shared.snapshot();
        if s.open.is_empty() && s.account("agy-b").is_some_and(|a| a.total.requests == 1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert_eq!(seen_projects.lock().unwrap().as_slice(), &[("fresh-a".to_owned(), "proj-a".to_owned()), ("tok-b".to_owned(), "proj-b".to_owned())]);
    assert_eq!(seen_oauth.lock().unwrap().len(), 1);
    let snap = shared.snapshot();
    let acct_b = snap.account("agy-b").unwrap();
    assert_eq!((acct_b.total.requests, acct_b.total.input_tokens, acct_b.total.output_tokens), (1, 9, 5));
}

/// Antigravity 429 handling + Banked Quota Reset auto-claiming:
/// 1) Account A returns 429 `MODEL_CAPACITY_EXHAUSTED` (transient server capacity):
///    fails over to B WITHOUT marking A's quota window 100%.
/// 2) Account B returns 429 `QUOTA_EXHAUSTED` for `gemini-4-neon-high`:
///    refreshes `retrieveUserQuotaSummary`, discovers a banked reset (`USAGE_BELOW_THRESHOLD`),
///    claims via `POST /v1internal:claimBankedQuotaReset` with `requestId` + `bucketId` + `project`,
///    applies the returned `quotaSummary` immediately, and serves 200 OK!
/// 3) HTTP 412 `FAILED_PRECONDITION` on `claimBankedQuotaReset` is classified as `Refused`
///    and never strands `a.redeeming`.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn antigravity_429_capacity_vs_quota_and_banked_reset_claim() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let b_reset = Arc::new(AtomicBool::new(false));
    let claims = Arc::new(Mutex::new(Vec::<Value>::new()));
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let (br1, br2, br3, cl, sc) = (b_reset.clone(), b_reset.clone(), b_reset.clone(), claims.clone(), summary_calls.clone());

    let fake = Router::new()
        .route(
            "/v1internal:streamGenerateContent",
            post(move |h: HeaderMap| {
                let br = br1.clone();
                async move {
                    match token(&h).as_str() {
                        "tok-a" => (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "details": [
                                        {"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "MODEL_CAPACITY_EXHAUSTED"},
                                        {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "6s"}
                                    ]
                                }
                            })),
                        )
                            .into_response(),
                        "tok-b" if br.load(SeqCst) => Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(Body::from("data: {\"response\":{\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":2}}}\n\n"))
                            .unwrap(),
                        _ => (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "details": [{
                                        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                                        "reason": "QUOTA_EXHAUSTED",
                                        "metadata": {"model": "gemini-4-neon-high", "quotaResetDelay": "4h0m0s"}
                                    }]
                                }
                            })),
                        )
                            .into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1internal:retrieveUserQuotaSummary",
            post(move |h: HeaderMap| {
                let (br, sc) = (br2.clone(), sc.clone());
                async move {
                    sc.fetch_add(1, SeqCst);
                    if token(&h) == "tok-a" {
                        return axum::Json(json!({
                            "buckets": [{"bucketId": "g_neon:5h", "displayName": "Gemini 4 Neon 5-hour", "remainingFraction": 0.65, "resetTime": chrono::DateTime::from_timestamp(now() + 4 * 3600, 0).unwrap().to_rfc3339(), "models": ["gemini-4-neon"]}],
                            "bankedResets": []
                        }));
                    }
                    let is_reset = br.load(SeqCst);
                    axum::Json(json!({
                        "buckets": [{
                            "bucketId": "g_neon:5h",
                            "displayName": "Gemini 4 Neon",
                            "window": "5h",
                            "remainingFraction": if is_reset { 1.0 } else { 0.0 },
                            "resetTime": chrono::DateTime::from_timestamp(now() + 4 * 3600, 0).unwrap().to_rfc3339()
                        }],
                        "bankedResets": [{
                            "resetId": "rst-neon-1",
                            "displayLabel": "Gemini 4 Neon Banked Reset",
                            "remainingCount": if is_reset { 1 } else { 2 },
                            "claimable": false,
                            "ineligibleReason": "QUOTA_SUMMARY_BANKED_RESET_INELIGIBLE_REASON_USAGE_BELOW_THRESHOLD",
                            "expireTime": chrono::DateTime::from_timestamp(now() + 10 * 86400, 0).unwrap().to_rfc3339(),
                            "bucketIds": ["g_neon:5h"]
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1internal:claimBankedQuotaReset",
            post(move |body: axum::body::Bytes| {
                let (br, cl) = (br3.clone(), cl.clone());
                async move {
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    if v["resetId"].as_str() == Some("rst-refused") {
                        return (StatusCode::PRECONDITION_FAILED, axum::Json(json!({"error": {"status": "FAILED_PRECONDITION", "message": "threshold not met"}}))).into_response();
                    }
                    cl.lock().unwrap().push(v);
                    br.store(true, SeqCst);
                    axum::Json(json!({
                        "quotaSummary": {
                            "buckets": [{
                                "bucketId": "g_neon:5h",
                                "displayName": "Gemini 4 Neon",
                                "window": "5h",
                                "remainingFraction": 1.0,
                                "resetTime": chrono::DateTime::from_timestamp(now() + 5 * 3600, 0).unwrap().to_rfc3339()
                            }],
                            "bankedResets": [{
                                "resetId": "rst-neon-1",
                                "displayLabel": "Gemini 4 Neon Banked Reset",
                                "remainingCount": 1,
                                "claimable": false,
                                "ineligibleReason": "QUOTA_SUMMARY_BANKED_RESET_INELIGIBLE_REASON_USAGE_BELOW_THRESHOLD",
                                "expireTime": chrono::DateTime::from_timestamp(now() + 10 * 86400, 0).unwrap().to_rfc3339(),
                                "bucketIds": ["g_neon:5h"]
                            }]
                        }
                    }))
                    .into_response()
                }
            }),
        );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("agy-a".into(), "Agy A".into(), Provider::Antigravity);
    a.created = 1;
    a.windows =
        vec![olo_token_pool::model::Window { name: "g_neon:5h".into(), label: "Gemini 4 Neon 5-hour".into(), used: 35.0, resets_at: Some(now() + 4 * 3600), models: vec!["gemini-neon".into()] }];
    let mut b = Account::new("agy-b".into(), "Agy B".into(), Provider::Antigravity);
    b.created = 2;
    b.windows =
        vec![olo_token_pool::model::Window { name: "g_neon:5h".into(), label: "Gemini 4 Neon 5-hour".into(), used: 95.0, resets_at: Some(now() + 4 * 3600), models: vec!["gemini-neon".into()] }];
    saved.accounts.extend([a, b]);
    let mut ca = cred("tok-a");
    ca.account_id = Some("proj-a".into());
    let mut cb = cred("tok-b");
    cb.account_id = Some("proj-b".into());
    saved.credentials.insert("agy-a".into(), ca);
    saved.credentials.insert("agy-b".into(), cb);
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});

    let mut h = HeaderMap::new();
    h.insert("content-type", "application/json".parse().unwrap());
    let body = axum::body::Bytes::from(json!({"model": "gemini-4-neon-high", "project": "client", "request": {"contents": []}}).to_string());
    let r = gateway::serve(shared.clone(), Provider::Antigravity, "v1internal:streamGenerateContent".into(), Some("alt=sse".into()), axum::http::Method::POST, h, axum::http::Extensions::new(), body)
        .await;
    assert_eq!(r.status(), 200, "capacity failover + banked quota reset must rescue request");
    assert_eq!(r.headers()["x-olo-pool-account"], "Agy B");

    let claimed = claims.lock().unwrap().clone();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0]["project"], "proj-b");
    assert_eq!(claimed[0]["resetId"], "rst-neon-1");
    assert_eq!(claimed[0]["requestId"].as_str().unwrap().len(), 36);

    let snap = shared.snapshot();
    // Account A's 429 was transient MODEL_CAPACITY_EXHAUSTED: window stays at 35%, short capacity cooldown only.
    let acct_a = snap.account("agy-a").unwrap();
    assert_eq!(acct_a.windows[0].used, 35.0, "capacity error must not mark quota window 100%");
    assert!(acct_a.capacity_cooldowns.get("gemini-4-neon").is_some_and(|&t| t > now() && t <= now() + 60));
    // Account B's returned `quotaSummary` was applied immediately: 0% used, 1 banked reset remaining!
    let acct_b = snap.account("agy-b").unwrap();
    assert_eq!(acct_b.windows[0].used, 0.0);
    assert_eq!(acct_b.credits.len(), 1);
    assert_eq!(acct_b.credits[0].remaining, 1);

    // HTTP 412 FAILED_PRECONDITION is classified as Refused and clears redeeming cleanly.
    {
        let mut p = shared.pool.lock().unwrap();
        let b = p.account_mut("agy-b").unwrap();
        b.credits.push(olo_token_pool::model::ResetCredit {
            id: "rst-refused".into(),
            remaining: 1,
            usable: true,
            expires_at: Some(now() + 86400),
            clears: vec!["g_refused:5h".into()],
            ..Default::default()
        });
    }
    let err = shared.redeem_credit("agy-b", Some("rst-refused"), gateway::Why::Asked).await.unwrap_err();
    assert!(matches!(err, gateway::Claimed::Refused(_)), "412 must classify as Refused, got {err:?}");
    assert!(shared.snapshot().account("agy-b").unwrap().redeeming.is_none());
}

/// Regression suite covering Round 1 code-review invariants for Antigravity:
/// - Exact `bucketId` matching distinguishes 5h vs 7d buckets of the same family.
/// - 429 `QUOTA_EXHAUSTED` and `consumedCredits` touch ONLY the narrowest matching window
///   (leaving healthy shared windows intact), and real sync clears synthetic `model:*` windows.
/// - `RATE_LIMIT_EXCEEDED` is transient capacity-only; bare unrecognized 429 passes through
///   without poisoning quota; shared resets preserve active transient `capacity_cooldowns`.
/// - `/agy` gateway route strictly allows only the 4 generation POST ops (rejects auxiliary ops with 404).
/// - `ensure_agy_project` fails closed on missing project (tries next account) and re-runs after 401 refresh.
/// - Clean response on an unrelated model does NOT clear `a.paid` for a paid model.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn antigravity_round1_accounting_allowlist_and_project_invariants() {
    use olo_token_pool::model::{ResetCredit, Window};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    // 1. Exact bucketId matching (5h vs 7d Gemini Pro) + Window::reset_worth for durationless bucket.
    let t = now();
    let w5 = Window { name: "g_pro:5h".into(), label: "Gemini Pro 5-hour".into(), used: 100.0, resets_at: Some(t + 3600), models: vec!["gemini-pro".into()] };
    let w7 = Window { name: "g_pro:7d".into(), label: "Gemini Pro Weekly".into(), used: 100.0, resets_at: Some(t + 86400 * 5), models: vec!["gemini-pro".into()] };
    let w_dur_less = Window { name: "opaque_bucket".into(), label: "Gemini Pro".into(), used: 100.0, resets_at: Some(t + 3600), models: vec!["gemini-pro".into()] };
    let c5 = ResetCredit { id: "r5".into(), remaining: 1, usable: true, clears: vec!["g_pro:5h".into()], ..Default::default() };
    assert!(c5.clears(Provider::Antigravity, &w5) && !c5.clears(Provider::Antigravity, &w7), "exact bucketId must not claim a 5h reset clears a 7d bucket");
    assert_eq!(w_dur_less.reset_worth(Provider::Antigravity, t, t), 100.0, "exhausted durationless Antigravity bucket must still have positive reset_worth");

    // 2. Gateway test: allowlist, narrowest-window 429, RATE_LIMIT_EXCEEDED, 401 refresh + project discovery,
    //    and unrelated-model clean response preserving paid status.
    let load_calls = Arc::new(AtomicUsize::new(0));
    let lc = load_calls.clone();
    let gen_calls = Arc::new(AtomicUsize::new(0));
    let gc = gen_calls.clone();
    let fake = Router::new()
        .route(
            "/oauth",
            post(|| async { axum::Json(json!({"access_token": "fresh-c", "expires_in": 3600, "token_type": "Bearer"})) }),
        )
        .route(
            "/v1internal:loadCodeAssist",
            post(move |h: HeaderMap| {
                let lc = lc.clone();
                async move {
                    lc.fetch_add(1, SeqCst);
                    match token(&h).as_str() {
                        "fresh-c" => axum::Json(json!({"cloudaicompanionProject": "proj-c-fresh"})).into_response(),
                        "stale-c" => (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": {"code": 401}}))).into_response(),
                        _ => axum::Json(json!({"cloudaicompanionProject": ""})).into_response(),
                    }
                }
            }),
        )
        .route(
            "/v1internal:retrieveUserQuotaSummary",
            // (Its windows reset when the other accounts' do, `t + 7200`: read
            // a second or more after the test began, as on a loaded machine,
            // at `now() + 7200` they reset later, the others came first, and
            // A was never asked.)
            post(move || async move {
                axum::Json(json!({
                    "buckets": [
                        {"bucketId": "shared:5h", "displayName": "5-hour", "remainingFraction": 0.75, "resetTime": chrono::DateTime::from_timestamp(t + 7200, 0).unwrap().to_rfc3339()},
                        {"bucketId": "g_pro:5h", "displayName": "Gemini Pro", "remainingFraction": 0.40, "resetTime": chrono::DateTime::from_timestamp(t + 7200, 0).unwrap().to_rfc3339(), "models": ["gemini-pro"]}
                    ]
                }))
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            post(move |h: HeaderMap, body: axum::body::Bytes| {
                let gc = gc.clone();
                async move {
                    gc.fetch_add(1, SeqCst);
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    let tok = token(&h);
                    let model = v["model"].as_str().unwrap_or("");
                    if tok == "tok-a" && model == "gemini-3-pro" {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "details": [{
                                        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                                        "reason": "QUOTA_EXHAUSTED",
                                        "metadata": {"model": "gemini-3-pro", "quotaResetDelay": "2h"}
                                    }]
                                }
                            })),
                        )
                            .into_response();
                    }
                    if tok == "tok-b" && model == "gemini-3-pro" {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({
                                "error": {
                                    "code": 429,
                                    "status": "RESOURCE_EXHAUSTED",
                                    "details": [
                                        {"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "RATE_LIMIT_EXCEEDED"},
                                        {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "8s"}
                                    ]
                                }
                            })),
                        )
                            .into_response();
                    }
                    if tok == "stale-c" {
                        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": {"code": 401, "status": "UNAUTHENTICATED"}}))).into_response();
                    }
                    if tok == "fresh-c" {
                        assert_eq!(v["project"].as_str(), Some("proj-c-fresh"), "401 retry must re-discover and rewrite project");
                    }
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from("data: {\"response\":{\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2}}}\n\n"))
                        .unwrap()
                }
            }),
        );
    let base = format!("http://{}", serve(fake).await);
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "A".into(), Provider::Antigravity);
    a.created = 1;
    a.windows = vec![
        Window { name: "shared:5h".into(), label: "5-hour".into(), used: 20.0, resets_at: Some(t + 7200), models: vec![] },
        Window { name: "g_pro:5h".into(), label: "Gemini Pro".into(), used: 50.0, resets_at: Some(t + 7200), models: vec!["gemini-pro".into()] },
        Window { name: "model:gemini-pro".into(), label: "gemini-pro".into(), used: 100.0, resets_at: Some(t + 7200), models: vec!["gemini-pro".into()] },
    ];
    a.now_paid("gemini-pro", true, t + 3600, "g_pro:5h");
    let mut b = Account::new("b".into(), "B".into(), Provider::Antigravity);
    b.created = 2;
    b.windows = vec![Window { name: "shared:5h".into(), label: "5-hour".into(), used: 10.0, resets_at: Some(t + 7200), models: vec![] }];
    let mut c = Account::new("c".into(), "C".into(), Provider::Antigravity);
    c.created = 3;
    c.windows = vec![Window { name: "shared:5h".into(), label: "5-hour".into(), used: 15.0, resets_at: Some(t + 7200), models: vec![] }];
    saved.accounts.extend([a, b, c]);
    saved.credentials.insert("a".into(), Credential { access: "tok-a".into(), refresh: None, expires_at: Some(t + 3600), account_id: Some("proj-a".into()) });
    saved.credentials.insert("b".into(), Credential { access: "tok-b".into(), refresh: None, expires_at: Some(t + 3600), account_id: Some("proj-b".into()) });
    // C starts with stale token and no cached project; 401 on loadCodeAssist must refresh to fresh-c and discover `proj-c-fresh`!
    saved.credentials.insert("c".into(), Credential { access: "stale-c".into(), refresh: Some("r-c".into()), expires_at: Some(t + 3600), account_id: None });
    let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});

    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let client = reqwest::Client::new();

    // (a) `/agy` rejects auxiliary operation `claimBankedQuotaReset` with 404 (4-op allowlist).
    let r = client.post(format!("http://{addr}/agy/v1internal:claimBankedQuotaReset")).json(&json!({"project": "x", "resetId": "r"})).send().await.unwrap();
    assert_eq!(r.status(), 404, "non-generation /agy ops must be rejected");

    // (b) Clean response for unrelated model (`gemini-3-flash`) actually served by A
    //     must NOT clear A's `gemini-pro` model_paid mark!
    let r = client
        .post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse"))
        .json(&json!({"model": "gemini-3-flash", "project": "client", "request": {"contents": []}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-olo-pool-account"], "A", "A must actually serve gemini-3-flash (only gemini-pro is paid)");
    let _ = r.text().await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !shared.snapshot().open.is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(shared.snapshot().account("a").unwrap().paid_until("gemini-pro", now()).is_some(), "clean response for gemini-flash must not clear gemini-pro paid mark");

    // (c) Clear synthetic window on real sync of A, then hit gemini-3-pro:
    //     A -> 429 QUOTA_EXHAUSTED (both of A's buckets covering gemini-3-pro
    //          reset at its time: neither is marked spent on a guess, the
    //          model held alone until then; shared:5h stays at 25%!),
    //     B -> 429 RATE_LIMIT_EXCEEDED (transient capacity_cooldowns, preserves shared:5h at 10%!),
    //     C -> 401 refresh -> re-discovers proj-c-fresh -> 200 OK!
    shared.sync(Some("a")).await;
    assert!(shared.snapshot().account("a").unwrap().windows.iter().all(|w| !w.name.starts_with("model:")), "real sync must prune synthetic model:* windows");
    shared.pool.lock().unwrap().account_mut("a").unwrap().model_paid.clear();
    let r = client
        .post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse"))
        .json(&json!({"model": "gemini-3-pro", "project": "client", "request": {"contents": []}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-olo-pool-account"], "C");
    let _ = r.text().await.unwrap();

    let snap = shared.snapshot();
    let acct_a = snap.account("a").unwrap();
    assert_eq!(acct_a.windows.iter().find(|w| w.name == "shared:5h").unwrap().used, 25.0, "narrowest-window 429 must NOT poison shared window");
    // (Replaced 2026-11-29: "a model's refusal marks the narrowest bucket
    // covering it spent", by the lead's decision, "where a shared bucket
    // and the model's own reset at the refusal's time, neither is marked
    // on a guess and the model's deadline alone stands" (Astra's second
    // review, #4); g_pro:5h's banked reset is then not claimed
    // automatically, which the lead accepted.)
    assert_eq!(acct_a.windows.iter().find(|w| w.name == "g_pro:5h").unwrap().used, 60.0, "a bucket guessed spent of two that reset at the refusal's time");
    assert!(acct_a.bucket_refusals.is_empty(), "{:?}", acct_a.bucket_refusals);
    assert!(acct_a.model_cooldowns.get("gemini-3-pro").is_some_and(|&u| (u - (now() + 7200)).abs() <= 60), "gemini-3-pro not held until its time: {:?}", acct_a.model_cooldowns);
    let acct_b = snap.account("b").unwrap();
    assert_eq!(acct_b.windows.iter().find(|w| w.name == "shared:5h").unwrap().used, 10.0, "RATE_LIMIT_EXCEEDED must not mark quota 100%");
    assert!(acct_b.capacity_cooldowns.get("gemini-3-pro").is_some_and(|&u| u > now()), "RATE_LIMIT_EXCEEDED must set transient capacity_cooldowns: {acct_b:?}");
    assert_eq!(snap.saved.credentials["c"].account_id.as_deref(), Some("proj-c-fresh"));
    assert!(load_calls.load(SeqCst) >= 2 && gen_calls.load(SeqCst) >= 3);
}

/// Round 2 regression suite covering:
/// - Invalid AGY request body fails 400 immediately with ZERO resets claimed (Astra #3).
/// - Ambiguous 429 without unique reset-deadline match records a model refusal
///   and NEVER guesses a bucket to blindly claim a banked reset (Astra #4 / Neon #1).
/// - Pre-sync `consumedCredits` marks `model_paid` (not account-wide `paid`),
///   malformed 200 response never clears paid mark (Astra #5, #12), and real sync
///   settles synthetic `model:*` paid while keeping quota refusals until their time and capacity backoff (Astra #11; refusals kept since 2026-11-29).
/// - Capacity-backed-off account is excluded from automatic blocked claims (Astra #8).
/// - 200 quota summary with credits + failing `fetchAvailableModels` fallback commits
///   credits without wiping existing healthy windows (Astra #9).
/// - Concurrent `ensure_agy_project` calls coalesce into one `loadCodeAssist` call
///   and HTTP 403 does NOT trigger token refresh (Astra #16).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn antigravity_round2_quota_claims_body_validation_and_profile_coalescing() {
    use axum::body::Bytes;
    use olo_token_pool::model::{ResetCredit, Window};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let t = now();
    let claim_calls = Arc::new(AtomicUsize::new(0));
    let load_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let summary_mode = Arc::new(AtomicUsize::new(0)); // 0: healthy buckets, 1: empty buckets + credits + failing fallback
    let (cc, lc, rc, sm) = (claim_calls.clone(), load_calls.clone(), refresh_calls.clone(), summary_mode.clone());

    let fake = Router::new()
        .route(
            "/oauth",
            post(move || {
                let rc = rc.clone();
                async move {
                    rc.fetch_add(1, SeqCst);
                    axum::Json(json!({"access_token": "refreshed", "expires_in": 3600}))
                }
            }),
        )
        .route(
            "/v1internal:claimBankedQuotaReset",
            post(move || {
                let cc = cc.clone();
                async move {
                    cc.fetch_add(1, SeqCst);
                    axum::Json(json!({"quotaSummary": {"buckets": []}}))
                }
            }),
        )
        .route(
            "/v1internal:loadCodeAssist",
            post(move |h: HeaderMap| {
                let lc = lc.clone();
                async move {
                    lc.fetch_add(1, SeqCst);
                    let tok = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                    if tok == "Bearer tok-403" {
                        return (StatusCode::FORBIDDEN, axum::Json(json!({"error": {"code": 403, "message": "policy"}}))).into_response();
                    }
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    axum::Json(json!({"cloudaicompanionProject": "proj-coalesced", "paidTier": {"name": "Pro"}})).into_response()
                }
            }),
        )
        .route(
            "/v1internal:retrieveUserQuotaSummary",
            post(move || {
                let sm = sm.clone();
                async move {
                    let reset_iso = chrono::DateTime::from_timestamp(now() + 7200, 0).unwrap().to_rfc3339();
                    match sm.load(SeqCst) {
                        2 => (StatusCode::INTERNAL_SERVER_ERROR, "summary unavailable").into_response(),
                        1 => axum::Json(json!({
                            "buckets": [],
                            "bankedResets": [{
                                "resetId": "br-fresh",
                                "remainingCount": 2,
                                "claimable": true,
                                "bucketIds": ["g_pro:5h"]
                            }]
                        }))
                        .into_response(),
                        _ => axum::Json(json!({
                            "buckets": [
                                {"bucketId": "g_pro:5h", "displayName": "Gemini Pro 5-hour", "remainingFraction": 0.9, "resetTime": reset_iso, "models": ["gemini-3-pro"]},
                                {"bucketId": "g_pro:7d", "displayName": "Gemini Pro Weekly", "remainingFraction": 0.8, "resetTime": reset_iso, "models": ["gemini-3-pro"]}
                            ],
                            "bankedResets": []
                        }))
                        .into_response(),
                    }
                }
            }),
        )
        .route("/v1internal:fetchAvailableModels", post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "upstream down") }))
        .route(
            "/v1internal:streamGenerateContent",
            post(|h: HeaderMap, body: Bytes| async move {
                let tok = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                let v: Value = serde_json::from_slice(&body).unwrap_or_default();
                let model = v["model"].as_str().unwrap_or("");
                if tok == "Bearer tok-ambig" {
                    // Ambiguous 429: NO reset deadline, while account has both 5h and 7d matching buckets!
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        axum::Json(json!({
                            "error": {
                                "code": 429,
                                "status": "RESOURCE_EXHAUSTED",
                                "details": [{
                                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                                    "reason": "QUOTA_EXHAUSTED",
                                    "metadata": {"model": model}
                                }]
                            }
                        })),
                    )
                        .into_response();
                }
                if tok == "Bearer tok-refused" && model == "gemini-3-pro" {
                    // A quota refusal of Google's, its time an hour off (no
                    // bucket's reset: the model's alone).
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        axum::Json(json!({
                            "error": {
                                "code": 429,
                                "status": "RESOURCE_EXHAUSTED",
                                "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "QUOTA_EXHAUSTED", "metadata": {"model": model, "quotaResetDelay": "1h"}}]
                            }
                        })),
                    )
                        .into_response();
                }
                if tok == "Bearer tok-presync" && model == "gemini-3-pro" {
                    return Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from("data: {\"response\":{\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":2},\"consumedCredits\":[{\"amount\":1}]}}\n\n"))
                        .unwrap();
                }
                if tok == "Bearer tok-malformed" {
                    return Response::builder().header("content-type", "application/json").body(Body::from("{not-valid-json")).unwrap();
                }
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from("data: {\"response\":{\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":1}}}\n\n"))
                    .unwrap()
            }),
        );
    let base = format!("http://{}", serve(fake).await);

    // 1. Invalid JSON body returns 400 BEFORE claiming any banked reset!
    {
        let mut saved = Saved::default();
        let mut a = Account::new("a".into(), "A".into(), Provider::Antigravity);
        a.windows = vec![Window { name: "g_pro:5h".into(), label: "Gemini Pro 5-hour".into(), used: 100.0, resets_at: Some(t + 4 * 3600), models: vec!["gemini-pro".into()] }];
        a.credits = vec![ResetCredit { id: "br-1".into(), expires_at: Some(t + 86_400), remaining: 1, usable: true, clears: vec!["g_pro:5h".into()], ..Default::default() }];
        saved.accounts.push(a);
        saved.credentials.insert("a".into(), Credential { access: "tok-a".into(), refresh: None, expires_at: Some(t + 3600), account_id: Some("proj-a".into()) });
        let s = Shared::new(saved, None, Upstreams::fake(&base), || {});
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = gateway::router(s, addr.port());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let r = reqwest::Client::new().post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse")).body("not json at all").send().await.unwrap();
        assert_eq!(r.status(), 400);
        assert_eq!(claim_calls.load(SeqCst), 0, "invalid request body must NEVER spend a banked reset");
    }

    // 2. Ambiguous 429 (both 5h and 7d match, no matching reset timestamp) must NOT guess 5h or blindly claim 5h credit!
    {
        summary_mode.store(2, SeqCst);
        let mut saved = Saved::default();
        let mut a = Account::new("amb".into(), "Amb".into(), Provider::Antigravity);
        a.windows = vec![
            Window { name: "g_pro:5h".into(), label: "Gemini Pro 5-hour".into(), used: 30.0, resets_at: Some(t + 4 * 3600), models: vec!["gemini-pro".into()] },
            Window { name: "g_pro:7d".into(), label: "Gemini Pro Weekly".into(), used: 40.0, resets_at: Some(t + 5 * 86_400), models: vec!["gemini-pro".into()] },
        ];
        a.credits = vec![ResetCredit { id: "br-5h".into(), expires_at: Some(t + 86_400), remaining: 1, usable: true, clears: vec!["g_pro:5h".into()], ..Default::default() }];
        saved.accounts.push(a);
        saved.credentials.insert("amb".into(), Credential { access: "tok-ambig".into(), refresh: None, expires_at: Some(t + 3600), account_id: Some("proj-amb".into()) });
        let s = Shared::new(saved, None, Upstreams::fake(&base), || {});
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = gateway::router(s.clone(), addr.port());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let r = reqwest::Client::new()
            .post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse"))
            .json(&json!({"model": "gemini-3-pro", "project": "x", "request": {}}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 429);
        assert_eq!(claim_calls.load(SeqCst), 0, "ambiguous 429 must never guess shortest bucket to auto-claim");
        let snap = s.snapshot();
        let amb = snap.account("amb").unwrap();
        assert!(amb.windows.iter().find(|w| w.name == "g_pro:5h").unwrap().used < 100.0, "must not poison 5h bucket");
        assert!(amb.model_cooldowns.contains_key("gemini-3-pro"));
        // Also verify capacity-backed-off account is excluded from `claims_for`!
        let mut cap = amb.clone();
        cap.windows[0].used = 100.0;
        cap.windows.retain(|w| w.name == "g_pro:5h");
        assert!(!cap.claims_for("gemini-3-pro", t).is_empty());
        cap.capacity_cooldowns.insert("gemini-3-pro".into(), t + 30);
        assert!(cap.claims_for("gemini-3-pro", t).is_empty(), "capacity-backed-off account must not auto-claim");
    }

    // 3. Pre-sync consumedCredits sets model_paid (NOT account-wide paid); malformed 200 does not clear it;
    //    real sync settles synthetic model:* paid, keeping the quota cooldown until its time and capacity backoff;
    //    summary 200 with credits + failing fallback commits credits without wiping healthy windows!
    {
        // Keep quota summary unavailable while testing pre-sync `consumedCredits`
        // and malformed 200 so the background `sync_soon` triggered by pre-sync
        // cannot race and settle `model_paid` before the malformed-200 assertion.
        summary_mode.store(2, SeqCst);
        let mut saved = Saved::default();
        let a = Account::new("pre".into(), "Pre".into(), Provider::Antigravity);
        saved.accounts.push(a);
        saved.credentials.insert("pre".into(), Credential { access: "tok-presync".into(), refresh: None, expires_at: Some(t + 3600), account_id: Some("proj-pre".into()) });
        let s = Shared::new(saved, None, Upstreams::fake(&base), || {});
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = gateway::router(s.clone(), addr.port());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let r = reqwest::Client::new()
            .post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse"))
            .json(&json!({"model": "gemini-3-pro", "project": "x", "request": {}}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.text().await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        let snap = s.snapshot();
        let acct = snap.account("pre").unwrap();
        assert!(acct.paid.is_none(), "pre-sync consumedCredits must NOT set account-wide paid");
        assert!(acct.model_paid.contains_key("gemini-3-pro"), "must set model_paid for gemini-3-pro");

        // Malformed 200 body must NOT clear model_paid!
        s.pool.lock().unwrap().saved.credentials.get_mut("pre").unwrap().access = "tok-malformed".into();
        s.pool.lock().unwrap().account_mut("pre").unwrap().windows.clear();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let r = reqwest::Client::new().post(format!("http://{addr}/agy/v1internal:streamGenerateContent")).json(&json!({"model": "gemini-3-pro", "project": "x", "request": {}})).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.text().await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(s.snapshot().account("pre").unwrap().model_paid.contains_key("gemini-3-pro"), "malformed 200 must never clear paid mark");

        // Real healthy sync settles synthetic model_paid, while a quota
        // refusal stands until the time Google gave, a healthy reading or
        // not (it was settled here until 2026-11-29: the pool then went back
        // to an account Google had turned away at every read), and capacity
        // backoff stays.
        summary_mode.store(0, SeqCst);
        // (The refusal Google's own, through the gateway: Astra's third
        // review, #22, it was put in the account by hand.)
        s.pool.lock().unwrap().saved.credentials.get_mut("pre").unwrap().access = "tok-refused".into();
        let r = reqwest::Client::new().post(format!("http://{addr}/agy/v1internal:streamGenerateContent")).json(&json!({"model": "gemini-3-pro", "project": "x", "request": {}})).send().await.unwrap();
        assert_eq!(r.status(), 429);
        let _ = r.text().await.unwrap();
        let refused = s.snapshot().account("pre").unwrap().model_cooldowns.get("gemini-3-pro").copied().expect("Google's refusal not kept");
        assert!((refused - (now() + 3600)).abs() <= 60, "refused until {refused}");
        s.pool.lock().unwrap().account_mut("pre").unwrap().capacity_cooldowns.insert("gemini-3-pro".into(), t + 30);
        s.sync(Some("pre")).await;
        let snap = s.snapshot();
        let acct = snap.account("pre").unwrap();
        assert!(acct.model_paid.is_empty(), "healthy real sync must settle synthetic model:* paid");
        assert_eq!(acct.model_cooldowns.get("gemini-3-pro"), Some(&refused), "a healthy reading settled a quota refusal before its time");
        assert!(acct.capacity_cooldowns.contains_key("gemini-3-pro"), "healthy real sync must preserve capacity backoff");
        // (Its two buckets as read, and the refusal shown by a window of its
        // own while it holds: Opus's third review, #1.)
        assert_eq!(acct.windows.iter().filter(|w| !w.name.starts_with("model:")).count(), 2);
        assert!(acct.windows.iter().any(|w| w.name == "model:gemini-3-pro" && w.used >= 100.0 && w.resets_at == Some(refused)), "the refusal no longer shown: {:?}", acct.windows);

        // Now summary returns 200 with banked credits + empty buckets, and fetchAvailableModels returns 500:
        // credits MUST commit while existing 2 healthy windows stay intact!
        summary_mode.store(1, SeqCst);
        s.sync(Some("pre")).await;
        let snap = s.snapshot();
        let acct = snap.account("pre").unwrap();
        assert_eq!(acct.credits.len(), 1, "credits from 200 summary must commit despite fallback error");
        assert_eq!(acct.credits[0].id, "br-fresh");
        assert_eq!(acct.windows.iter().filter(|w| !w.name.starts_with("model:")).count(), 2, "existing healthy windows must not be wiped on fallback failure");
    }

    // 4. Concurrent profile discovery coalesces into ONE loadCodeAssist call, and HTTP 403 never forces refresh!
    {
        load_calls.store(0, SeqCst);
        refresh_calls.store(0, SeqCst);
        let mut saved = Saved::default();
        let a = Account::new("co".into(), "Co".into(), Provider::Antigravity);
        let b = Account::new("f403".into(), "F403".into(), Provider::Antigravity);
        saved.accounts.extend([a, b]);
        saved.credentials.insert("co".into(), Credential { access: "tok-co".into(), refresh: Some("r-co".into()), expires_at: Some(t + 3600), account_id: None });
        saved.credentials.insert("f403".into(), Credential { access: "tok-403".into(), refresh: Some("r-403".into()), expires_at: Some(t + 3600), account_id: None });
        let s = Shared::new(saved, None, Upstreams::fake(&base), || {});
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = gateway::router(s.clone(), addr.port());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        // Disable f403 during coalescing check so both concurrent requests hit `co`.
        s.set_enabled("f403", false);
        let c = reqwest::Client::new();
        let (r1, r2) = tokio::join!(
            c.post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse")).json(&json!({"model": "gemini-3-pro", "project": "x"})).send(),
            c.post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse")).json(&json!({"model": "gemini-3-pro", "project": "x"})).send()
        );
        assert_eq!(r1.unwrap().status(), 200);
        assert_eq!(r2.unwrap().status(), 200);
        assert_eq!(load_calls.load(SeqCst), 1, "concurrent requests for same account must coalesce loadCodeAssist");

        // Now test HTTP 403 on loadCodeAssist: must NOT trigger OAuth refresh!
        s.set_enabled("co", false);
        s.set_enabled("f403", true);
        let r3 = c.post(format!("http://{addr}/agy/v1internal:streamGenerateContent?alt=sse")).json(&json!({"model": "gemini-3-pro", "project": "x"})).send().await.unwrap();
        assert_eq!(r3.status(), 502);
        assert_eq!(refresh_calls.load(SeqCst), 0, "HTTP 403 from loadCodeAssist must NOT force token refresh");
    }
}

/// Signed in again: kept only for the account that's still there (one
/// removed while its sign-in was read, as the keyring asked for a password,
/// kept its sign-in with no account), with what the sign-in says of it and
/// where it was signed in, whichever way that changed (this computer's
/// client's, then apart from it, then back).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_again_is_kept_only_for_its_account() {
    let mut saved = Saved::default();
    saved.accounts.push(account("a", 1, 100));
    saved.credentials.insert("a".into(), cred("first"));
    let s = Shared::new(saved, None, Upstreams::fake("http://127.0.0.1:9"), || {});
    let said = |separate| gateway::SignedInAs { email: Some("a@example.com".into()), plan: Some("max".into()), org: None, separate };
    assert_eq!(s.reauth_as("a", cred("second"), said(true)).as_deref(), Some("a"));
    {
        let p = s.pool.lock().unwrap();
        let a = p.account("a").unwrap();
        assert_eq!((a.separate, a.email.as_deref(), a.plan.as_deref()), (true, Some("a@example.com"), Some("max")));
        assert_eq!(p.saved.credentials["a"].access, "second");
    }
    assert_eq!(s.reauth_as("a", cred("third"), said(false)).as_deref(), Some("a"));
    assert!(!s.pool.lock().unwrap().account("a").unwrap().separate, "back to this computer's");
    s.remove("a").unwrap();
    assert_eq!(s.reauth_as("a", cred("orphan"), said(true)), None);
    assert!(!s.reauth("a", cred("orphan")));
    assert!(!s.pool.lock().unwrap().saved.credentials.contains_key("a"), "a sign-in kept with no account");
}

/// A request's refusal that comes after the account was signed in again
/// (its retry, sent with the renewed sign-in, answered as the person
/// signed in again) signs nothing out: it was of the sign-in it was sent
/// with, not the account's now (Astra's review, 2026-11-28: the last 401
/// signed the new sign-in out). With nothing in between, the refusal
/// signs the account out, as before.
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_of_an_old_sign_in_signs_out_nothing_newer() {
    for again in [true, false] {
        let (held_tx, mut held) = tokio::sync::mpsc::unbounded_channel::<()>();
        let go = Arc::new(tokio::sync::Notify::new());
        let gate = go.clone();
        let fake = Router::new()
            .route(
                "/v1/messages",
                post(move |h: HeaderMap| {
                    let (held_tx, gate) = (held_tx.clone(), gate.clone());
                    async move {
                        // (The retry, with the renewed sign-in: answered
                        // once the test lets it go.)
                        if token(&h) == "fresh" {
                            let _ = held_tx.send(());
                            gate.notified().await;
                        }
                        StatusCode::UNAUTHORIZED.into_response()
                    }
                }),
            )
            .route("/oauth", post(|| async { axum::Json(json!({"access_token": "fresh", "refresh_token": "r2", "expires_in": 3600})) }));
        let base = format!("http://{}", serve(fake).await);
        let mut saved = Saved::default();
        saved.accounts.push(account("a", 1, 100));
        saved.credentials.insert("a".into(), cred("stale"));
        let shared = Shared::new(saved, None, Upstreams::fake(&base), || {});
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = gateway::router(shared.clone(), addr.port());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let ask = tokio::spawn(
            reqwest::Client::new().post(format!("http://{addr}/claude/v1/messages")).header("authorization", "Bearer olo-pool").json(&json!({"model": "claude-opus-5-5", "messages": []})).send(),
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), held.recv()).await.expect("the retry was sent").unwrap();
        if again {
            let said = gateway::SignedInAs { email: Some("a@example.com".into()), separate: true, ..Default::default() };
            assert_eq!(shared.reauth_as("a", cred("signed-in-again"), said).as_deref(), Some("a"));
        }
        go.notify_one();
        let r = ask.await.unwrap().unwrap();
        assert_ne!(r.status(), 200);
        let p = shared.snapshot();
        let signed_out = p.account("a").unwrap().signed_out.clone();
        if again {
            assert!(signed_out.is_none(), "the new sign-in signed out by the old one's refusal: {signed_out:?}");
            assert_eq!(p.saved.credentials["a"].access, "signed-in-again");
        } else {
            assert!(signed_out.is_some(), "a refused sign-in left signed in");
        }
    }
}

/// Signed in as another account between a request's tries (here, as its
/// compressed body is refused, before it goes again plain): what goes next
/// goes with the new sign-in's token, chosen again for it, never the old
/// one's token under the new one's name (Neon's and Astra's second
/// reviews, 2026-11-28, #1 and #23: A's 429 was then written on B).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_request_never_sends_an_old_sign_ins_token_as_the_new_ones() {
    // What reached the fake: (content-encoding, token).
    type Got = Arc<Mutex<Vec<(Option<String>, String)>>>;
    let got: Got = Default::default();
    let pool: Arc<std::sync::OnceLock<Arc<Shared>>> = Default::default();
    let fake = Router::new().route(
        "/responses",
        post({
            let (got, pool) = (got.clone(), pool.clone());
            move |h: HeaderMap| {
                let (got, pool) = (got.clone(), pool.clone());
                async move {
                    let coding = h.get("content-encoding").and_then(|v| v.to_str().ok()).map(str::to_owned);
                    got.lock().unwrap().push((coding.clone(), token(&h)));
                    if coding.is_some() {
                        // (Signed in as another account as the old one's
                        // compressed body is refused.)
                        if token(&h) == "ok"
                            && let Some(s) = pool.get()
                        {
                            let said = gateway::SignedInAs { email: Some("sam@example.com".into()), plan: None, org: None, separate: false };
                            s.reauth_as("a", cred("other"), said).unwrap();
                        }
                        return Response::builder().status(400).header("content-type", "application/json").body(Body::from(r#"{"detail":"Bad Request"}"#)).unwrap();
                    }
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from("data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":9,\"output_tokens\":2}}}\n\n"))
                        .unwrap()
                }
            }
        }),
    );
    let base = format!("http://{}", serve(fake).await);
    let up = Upstreams {
        claude: base.clone(),
        codex: base.clone(),
        chatgpt: base.clone(),
        agy: base.clone(),
        agy_prod: base.clone(),
        claude_oauth: format!("{base}/oauth"),
        codex_oauth: format!("{base}/oauth"),
        agy_oauth: format!("{base}/oauth"),
        origin: None,
    };
    let mut saved = Saved::default();
    let mut a = Account::new("a".into(), "a".into(), Provider::Codex);
    (a.created, a.email) = (1, Some("pat@example.com".into()));
    saved.accounts.push(a);
    saved.credentials.insert("a".into(), cred("ok"));
    let shared = Shared::new(saved, None, up, || {});
    let _ = pool.set(shared.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = gateway::router(shared.clone(), addr.port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let json = serde_json::to_vec(&json!({"model": "gpt-6-astra", "input": []})).unwrap();
    let packed = zstd::encode_all(&json[..], 3).unwrap();
    let r = reqwest::Client::new().post(format!("http://{addr}/codex/v1/responses")).header("content-type", "application/json").header("content-encoding", "zstd").body(packed).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let got = got.lock().unwrap().clone();
    assert_eq!(got[0].1, "ok");
    assert!(got.iter().skip(1).all(|(_, t)| t == "other"), "the old sign-in's token sent after it was signed in as another: {got:?}");
}

/// Signed in as another account while its reset claim renews its sign-in:
/// the claim is given up, never made with the old one's grant as the new
/// one's, nor anything of it settled on the new one (Neon's and Astra's
/// second reviews, 2026-11-28, #2 and #24: the identity was taken only as
/// the intent was kept, after the renewal and the profile read, and A's
/// grant was claimed with B's sign-in).
#[ignore = "live: the Token Pool, real processes and sockets"]
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_is_given_up_when_its_account_is_signed_in_as_another() {
    let state = claims_state();
    let grants = [("a", "ga")];
    let pool: Arc<std::sync::OnceLock<Arc<Shared>>> = Default::default();
    let p2 = pool.clone();
    let fake = claims_fake(state.clone(), grants.to_vec(), std::time::Duration::ZERO, Arc::new(|_, _, _| (200, json!({"result": "reset"})))).route(
        "/oauth",
        post(move || {
            let p2 = p2.clone();
            async move {
                // (Signed in as another account as the old one's sign-in
                // is renewed.)
                if let Some(s) = p2.get() {
                    let said = gateway::SignedInAs { email: Some("sam@example.com".into()), plan: None, org: None, separate: false };
                    s.reauth_as("a", cred("b"), said).unwrap();
                }
                axum::Json(json!({"access_token": "a2", "refresh_token": "r-a2", "expires_in": 3600}))
            }
        }),
    );
    let (shared, addr, _) = out_of_quota(&["a"], &grants, fake).await;
    let _ = pool.set(shared.clone());
    {
        let mut p = shared.pool.lock().unwrap();
        p.account_mut("a").unwrap().email = Some("pat@example.com".into());
        // (Due to be renewed as the claim gets it.)
        p.saved.credentials.insert("a".into(), Credential { access: "a".into(), refresh: Some("r-a".into()), expires_at: Some(now() + 30), account_id: None });
    }
    let _ = ask_claude(addr).await;
    assert!(claimed_grants(&state).is_empty(), "the old account's grant claimed after it was signed in as another");
    let p = shared.snapshot();
    let a = p.account("a").unwrap();
    assert_eq!((a.email.as_deref(), &a.redeeming), (Some("sam@example.com"), &None), "the old account's claim left on the new one");
}

/// Antigravity accounts behind a stand-in Google, turned away as Google
/// turns away one whose quota is spent; a reading of a spent window can
/// still show a sliver of it left, and Google's refusal, not the reading,
/// says it can't serve.
mod agy_spent {
    use super::*;
    use olo_token_pool::schedule;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    const WEEK: i64 = 7 * 86400;

    /// A generation's answer, as Google streams one.
    const ANSWERED: &str = "data: {\"response\":{\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":2}}}\n\n";

    /// When a window resets, as Google says it.
    fn at(t: i64) -> String {
        chrono::DateTime::from_timestamp(t, 0).unwrap().to_rfc3339()
    }

    /// A Go duration of the time from now until `reset`.
    fn delay(reset: i64) -> String {
        let left = (reset - now()).max(1);
        format!("{}h{}m{}s", left / 3600, left % 3600 / 60, left % 60)
    }

    /// A summary's bucket: what's `left` of it (None: left out, as Google
    /// leaves out a fraction of 0) and when it resets (None: not started).
    fn bucket(id: &str, name: &str, window: &str, left: Option<f64>, reset: Option<i64>) -> Value {
        let mut b = json!({"bucketId": id, "displayName": name, "window": window});
        if let Some(left) = left {
            b["remainingFraction"] = json!(left);
        }
        if let Some(r) = reset {
            b["resetTime"] = json!(at(r));
        }
        b
    }

    /// A quota summary of one group's two windows, as Google names them
    /// ("Gemini Models": "Weekly", "Five Hour").
    fn gemini_models(week: (Option<f64>, Option<i64>), five: (Option<f64>, Option<i64>)) -> Value {
        let week = bucket("gemini-weekly", "Weekly", "7d", week.0, week.1);
        let five = bucket("gemini-five-hour", "Five Hour", "5h", five.0, five.1);
        json!({"groups": [{"displayName": "Gemini Models", "buckets": [week, five]}]})
    }

    /// What Google answers a generation on an account whose quota is spent
    /// (Cloud Code's `RESOURCE_EXHAUSTED`: its reason, the model, when it
    /// resets, and how long to wait), which agy shows as "Individual quota
    /// reached. Please upgrade your subscription to increase your limits."
    /// and "Resets in …".
    pub(super) fn individual_quota_reached(reset: i64) -> Value {
        let left = (reset - now()).max(1);
        json!({"error": {
            "code": 429,
            "message": "Individual quota reached. Please upgrade your subscription to increase your limits.",
            "status": "RESOURCE_EXHAUSTED",
            "details": [
                {
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "QUOTA_EXHAUSTED",
                    "domain": "cloudcode-pa.googleapis.com",
                    "metadata": {"uiMessage": "true", "model": "gemini-4-neon-xhigh", "quotaResetDelay": format!("{}.25s", delay(reset).trim_end_matches('s')), "quotaResetTimeStamp": at(reset)}
                },
                {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": format!("{left}.25s")}
            ]
        }})
    }

    /// The same said in words alone, no reason, no model, no fields: "on
    /// this model".
    fn in_words(reset: i64) -> Value {
        json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": format!("You have exhausted your capacity on this model. Your quota will reset after {}.", delay(reset))}})
    }

    /// The model a generation asks for.
    fn model_of(body: &[u8]) -> String {
        serde_json::from_slice::<Value>(body).ok().and_then(|v| v["model"].as_str().map(str::to_owned)).unwrap_or_default()
    }

    /// One turn of agy's for `model`, its answer read to its end (in time,
    /// whole, a turn's answer where it is one), the request closed by then:
    /// its status, the account that answered and when to come back.
    async fn turn_for(shared: &Arc<Shared>, model: &str) -> (u16, String, Option<String>) {
        turn_with(shared, model, true).await
    }

    /// As [`turn_for`]; `alone`: no other request of the pool's open, so
    /// none is once this one's answer has ended.
    async fn turn_with(shared: &Arc<Shared>, model: &str, alone: bool) -> (u16, String, Option<String>) {
        let mut h = HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        h.insert("user-agent", "antigravity/1.5.20 linux/amd64".parse().unwrap());
        let body = axum::body::Bytes::from(json!({"model": model, "project": "client", "request": {"contents": [{"role": "user", "parts": [{"text": "go on"}]}]}}).to_string());
        // (The whole turn bounded, its answer read to the end: Astra's
        // second review, #18.)
        let (status, account, retry, read) = tokio::time::timeout(Duration::from_secs(10), async {
            let r = gateway::serve(
                shared.clone(),
                Provider::Antigravity,
                "v1internal:streamGenerateContent".into(),
                Some("alt=sse".into()),
                axum::http::Method::POST,
                h,
                axum::http::Extensions::new(),
                body,
            )
            .await;
            let status = r.status().as_u16();
            let account = r.headers().get("x-olo-pool-account").map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default();
            let retry = r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_owned());
            (status, account, retry, axum::body::to_bytes(r.into_body(), 64 << 10).await)
        })
        .await
        .expect("the turn ended in time");
        let read = read.expect("the answer came whole");
        if status == 200 {
            assert_eq!(read, ANSWERED.as_bytes(), "a turn's answer");
        }
        assert!(!alone || shared.snapshot().open.is_empty(), "the request still open after its answer ended");
        (status, account, retry)
    }

    /// One turn of agy's (Neon, as Rex starts it).
    async fn turn(shared: &Arc<Shared>) -> (u16, String, Option<String>) {
        turn_for(shared, "gemini-4-neon-xhigh").await
    }

    /// When the pool would next have an account for `family`, of `ids`.
    fn back(shared: &Arc<Shared>, ids: &[&str], family: &str) -> Option<i64> {
        let p = shared.snapshot();
        ids.iter().filter_map(|id| schedule::blocked_until(p.account(id).unwrap(), family, now())).min()
    }

    /// The pool, with an Antigravity account for each of `names`, ids
    /// `agy-1`…, tokens `tok-1`…, the oldest first.
    fn pool(base: &str, names: &[&str]) -> Arc<Shared> {
        let mut saved = Saved::default();
        for (i, name) in names.iter().enumerate() {
            let id = format!("agy-{}", i + 1);
            let mut a = Account::new(id.clone(), (*name).into(), Provider::Antigravity);
            a.created = i as i64 + 1;
            saved.accounts.push(a);
            let c = Credential { access: format!("tok-{}", i + 1), refresh: None, expires_at: Some(now() + 86400), account_id: Some(format!("proj-{}", i + 1)) };
            saved.credentials.insert(id, c);
        }
        Shared::new(saved, None, Upstreams::fake(base), || {})
    }

    /// Each account's quota read again, as the pool does after a refusal
    /// (`sync_soon`) and every five minutes.
    async fn read_again(shared: &Arc<Shared>, ids: &[&str]) {
        for id in ids {
            tokio::time::timeout(Duration::from_secs(10), shared.sync(Some(id))).await.expect("the read ended in time");
        }
    }

    fn of(token: &str) -> usize {
        token.strip_prefix("tok-").and_then(|n| n.parse::<usize>().ok()).map(|n| n - 1).unwrap_or_else(|| panic!("a token no account has: {token}"))
    }

    /// Three accounts: `agy-1` nearly spent (its week 89% used, its five
    /// hours 1%), `agy-2`, whose week runs out under a conversation, and
    /// `agy-3`, fresh (neither window started; each starts as it's first
    /// used, as Google's do). Each answers a generation until it is `out`,
    /// then turns it away (`individual_quota_reached`) until its week's
    /// reset and `offset` more: 0, its week's own; 20 minutes, no bucket of
    /// its own (a limit the summary doesn't list); once it's out its week
    /// reads `left_out` left.
    struct Three {
        out: [AtomicBool; 3],
        asked: [AtomicUsize; 3],
        /// How many times each one's quota was read.
        reads: [AtomicUsize; 3],
        left_out: Option<f64>,
        offset: i64,
        /// What's left of each one's week and five hours.
        left: Mutex<[(f64, f64); 3]>,
        /// When each one's week resets (None: not started).
        week: Mutex<[Option<i64>; 3]>,
        /// And its five hours.
        five: Mutex<[Option<i64>; 3]>,
    }

    impl Three {
        fn new(left_out: Option<f64>, offset: i64) -> Arc<Three> {
            let t = now();
            Arc::new(Three {
                out: Default::default(),
                asked: Default::default(),
                reads: Default::default(),
                left_out,
                offset,
                left: Mutex::new([(0.11, 0.99), (0.25, 0.6), (1.0, 1.0)]),
                week: Mutex::new([Some(t + 3 * 86400), Some(t + 136 * 3600 + 54 * 60 + 39), None]),
                five: Mutex::new([Some(t + 4 * 3600 + 50 * 60), Some(t + 2 * 3600), None]),
            })
        }

        fn asked(&self) -> [usize; 3] {
            [0, 1, 2].map(|i| self.asked[i].load(SeqCst))
        }

        fn spend(&self, i: usize) {
            self.out[i].store(true, SeqCst);
        }

        fn week(&self, i: usize) -> i64 {
            self.week.lock().unwrap()[i].expect("its week started")
        }

        /// Until when Google turns it away.
        fn refused_until(&self, i: usize) -> i64 {
            self.week(i) + self.offset
        }

        fn five(&self, i: usize) -> i64 {
            self.five.lock().unwrap()[i].expect("its five hours started")
        }

        /// Used elsewhere: its windows started, its five hours resetting at
        /// `five`, what's left of each `left`.
        fn used_elsewhere(&self, i: usize, five: i64, left: (f64, f64)) {
            self.week.lock().unwrap()[i].get_or_insert(now() + WEEK);
            self.five.lock().unwrap()[i] = Some(five);
            self.left.lock().unwrap()[i] = left;
        }

        fn summary(&self, i: usize) -> Value {
            self.reads[i].fetch_add(1, SeqCst);
            let (week_left, five_left) = self.left.lock().unwrap()[i];
            let week_left = if self.out[i].load(SeqCst) { self.left_out } else { Some(week_left) };
            gemini_models((week_left, self.week.lock().unwrap()[i]), (Some(five_left), self.five.lock().unwrap()[i]))
        }

        fn router(self: &Arc<Self>) -> Router {
            let (made, sum) = (self.clone(), self.clone());
            Router::new()
                .route(
                    "/v1internal:streamGenerateContent",
                    post(move |h: HeaderMap| {
                        let st = made.clone();
                        async move {
                            let i = of(&token(&h));
                            st.asked[i].fetch_add(1, SeqCst);
                            if st.out[i].load(SeqCst) {
                                return (StatusCode::TOO_MANY_REQUESTS, axum::Json(individual_quota_reached(st.refused_until(i)))).into_response();
                            }
                            // (Its windows start as it's first used.)
                            st.week.lock().unwrap()[i].get_or_insert(now() + WEEK);
                            st.five.lock().unwrap()[i].get_or_insert(now() + 5 * 3600);
                            Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                        }
                    }),
                )
                .route(
                    "/v1internal:retrieveUserQuotaSummary",
                    post(move |h: HeaderMap| {
                        let st = sum.clone();
                        async move { axum::Json(st.summary(of(&token(&h)))) }
                    }),
                )
        }
    }

    const THREE: [&str; 3] = ["agy-1", "agy-2", "agy-3"];

    /// A conversation through the pool across a spent, a nearly spent and
    /// a fresh account, the quota read again between turns as the pool
    /// reads it: begun on the one whose five hours reset soonest (`agy-2`),
    /// it moves on the moment Google turns that one away, to `agy-1`, and
    /// stays there while another's five hours reset less than five minutes
    /// sooner; it moves to `agy-3` the moment `agy-1` is turned away too,
    /// never back to one turned away until its week resets, whatever
    /// sliver its week reads; and with none left, the pool says when the
    /// first comes back, asking none of them again. (On a gateway runtime,
    /// so the read each refusal starts, `sync_soon`, runs as it does in the
    /// pool, beside the reads between turns.)
    async fn moves_on(left_out: Option<f64>, offset: i64) {
        let st = Three::new(left_out, offset);
        let base = format!("http://{}", serve(st.router()).await);
        let shared = pool(&base, &["Agy 1", "Agy 2", "Agy 3"]);
        shared.set_runtime(tokio::runtime::Handle::current());
        let case = format!("{left_out:?} left, refused {offset} s past its week");
        read_again(&shared, &THREE).await;
        // As the Accounts tab shows them, in whole percents.
        let p = shared.snapshot();
        let shown = |id: &str| p.account(id).unwrap().windows.iter().map(|w| (w.label.clone(), w.used.round() as i64)).collect::<Vec<_>>();
        let (week, five) = ("Gemini Models Weekly".to_owned(), "Gemini Models Five Hour".to_owned());
        assert_eq!(shown("agy-1"), vec![(week.clone(), 89), (five.clone(), 1)]);
        assert_eq!(shown("agy-2"), vec![(week.clone(), 75), (five.clone(), 40)]);
        assert_eq!(shown("agy-3"), vec![(week.clone(), 0), (five.clone(), 0)]);
        drop(p);

        // Begun on agy-2: its five hours reset soonest.
        assert_eq!(turn(&shared).await, (200, "Agy 2".into(), None), "{case}");
        // Its week runs out: the turn goes on with agy-1, nearly spent.
        st.spend(1);
        let (reads, synced) = (st.reads[1].load(SeqCst), shared.snapshot().account("agy-2").unwrap().synced);
        shared.pool.lock().unwrap().account_mut("agy-2").unwrap().synced = None;
        assert_eq!(turn(&shared).await, (200, "Agy 1".into(), None), "{case}: the turn turned away from agy-2 didn't move on");
        assert_eq!(st.asked(), [1, 2, 0], "{case}");
        let shown = |s: &Arc<Shared>| s.snapshot().account("agy-2").unwrap().windows.iter().any(|w| w.used >= 100.0 && w.resets_at.is_some_and(|r| (r - st.refused_until(1)).abs() <= 60));
        if offset > 0 {
            // (Its refusal no bucket's: the read it starts, `sync_soon`,
            // waited for to its end, before any read of the test's own;
            // the hold stands, shown by a window of its own: Astra's and
            // Opus's third reviews, #22 and #1.)
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while st.reads[1].load(SeqCst) == reads || shared.snapshot().account("agy-2").unwrap().synced.is_none() {
                assert!(std::time::Instant::now() < deadline, "{case}: the read the refusal starts never came");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let held = back(&shared, &["agy-2"], "gemini-4-neon");
            assert!(held.is_some_and(|b| (b - st.refused_until(1)).abs() <= 60), "{case}: agy-2 let go by the read its refusal started: held until {held:?}");
            assert!(shown(&shared), "{case}: agy-2's refusal no longer shown: {:?}", shared.snapshot().account("agy-2").unwrap().windows);
        } else {
            shared.pool.lock().unwrap().account_mut("agy-2").unwrap().synced = synced;
        }
        // Never back to agy-2 while its week is out, read again or not.
        for _ in 0..3 {
            read_again(&shared, &THREE).await;
            assert_eq!(turn(&shared).await, (200, "Agy 1".into(), None), "{case}");
        }
        assert_eq!(st.asked(), [4, 2, 0], "{case}: the conversation went back to agy-2, which Google turns away until its week resets");
        let held = back(&shared, &["agy-2"], "gemini-4-neon");
        assert!(held.is_some_and(|b| (b - st.refused_until(1)).abs() <= 60), "{case}: agy-2 held off until {held:?}, not until the time Google gave");
        assert!(shown(&shared), "{case}: agy-2 shown with room while it's held: {:?}", shared.snapshot().account("agy-2").unwrap().windows);

        // agy-3 used elsewhere, its five hours resetting two minutes before
        // agy-1's: the conversation stays with agy-1...
        st.used_elsewhere(2, st.five(0) - 120, (0.99, 0.95));
        read_again(&shared, &THREE).await;
        assert_eq!(turn(&shared).await, (200, "Agy 1".into(), None), "{case}: the account serving gave way to one less than five minutes sooner");
        // ...until it's turned away: then at once to agy-3.
        st.spend(0);
        assert_eq!(turn(&shared).await, (200, "Agy 3".into(), None), "{case}: the fresh account wasn't taken up");
        assert_eq!(st.asked(), [6, 2, 1], "{case}");
        for _ in 0..2 {
            read_again(&shared, &THREE).await;
            assert_eq!(turn(&shared).await, (200, "Agy 3".into(), None), "{case}");
        }
        assert_eq!(st.asked(), [6, 2, 3], "{case}");

        // None left: the pool's own answer, saying when the first comes
        // back (agy-1's week), and the same read again, none asked.
        st.spend(2);
        for _ in 0..2 {
            let before = now();
            let (status, _, retry) = turn(&shared).await;
            let after = now();
            assert_eq!(status, 429, "{case}");
            let first = back(&shared, &THREE, "gemini-4-neon").expect("held, each of them");
            let retry: i64 = retry.expect("a retry-after").parse().unwrap();
            // (Said between `before` and `after`: rounded, a second either way.)
            assert!(retry >= first - after - 1 && retry <= first - before + 1, "{case}: come back in {retry} s, the first back at {first}");
            assert!((first - st.refused_until(0)).abs() <= 60, "{case}: the first back at {first}, not agy-1's refusal's end");
            assert_eq!(st.asked(), [6, 2, 4], "{case}: an account asked again with none left");
            read_again(&shared, &THREE).await;
        }
    }

    /// A spent week as Google reads it with a fraction of 0 left out.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_moves_off_a_spent_account_to_the_next_and_the_fresh_one() {
        moves_on(None, 0).await;
    }

    /// The same, Google's reading of a week it turns requests away from
    /// still showing some of it left: 0.4%, exactly half a percent (both
    /// "100%" in the Accounts tab) and 1%; and each with Google's refusal
    /// running 20 minutes past the week's reset, a limit with no bucket of
    /// its own in the summary: true until the time it gave all the same.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_moves_off_an_account_turned_away_with_a_sliver_left() {
        for offset in [0, 20 * 60] {
            for left_out in [0.004, 0.005, 0.01] {
                moves_on(Some(left_out), offset).await;
            }
        }
    }

    /// One account whose week reads `left`, turned away while `out`.
    struct One {
        out: AtomicBool,
        asked: AtomicUsize,
        left: Mutex<f64>,
        week: i64,
        /// Its week's reset as read, where not `week` (a new period).
        reset: Mutex<Option<i64>>,
    }

    /// A reading alone never takes an account out of service, a sliver
    /// left or not: whether it serves there is Google's to say. Once Google
    /// turns it away, it is out until the time Google gave, whatever the
    /// readings say: a sliver, exactly half a percent, one percent left, its
    /// week read refilled with the same reset (a refill this pool didn't
    /// claim). A reading of its week's next period (its reset moved on)
    /// brings it back.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_reading_alone_never_takes_an_account_out() {
        let st = Arc::new(One { out: AtomicBool::new(false), asked: AtomicUsize::new(0), left: Mutex::new(0.004), week: now() + 136 * 3600, reset: Mutex::new(None) });
        let (made, sum) = (st.clone(), st.clone());
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move || {
                    let st = made.clone();
                    async move {
                        st.asked.fetch_add(1, SeqCst);
                        if st.out.load(SeqCst) {
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(individual_quota_reached(st.week))).into_response();
                        }
                        Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                    }
                }),
            )
            .route(
                "/v1internal:retrieveUserQuotaSummary",
                post(move || {
                    let st = sum.clone();
                    async move { axum::Json(gemini_models((Some(*st.left.lock().unwrap()), Some(st.reset.lock().unwrap().unwrap_or(st.week))), (Some(0.5), Some(now() + 3600)))) }
                }),
            );
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Solo"]);
        read_again(&shared, &["agy-1"]).await;
        // The last account standing, a sliver of its week left: tried.
        assert_eq!(turn(&shared).await, (200, "Solo".into(), None), "a reading took the account out before Google refused anything");
        st.out.store(true, SeqCst);
        assert_eq!(turn(&shared).await.0, 429);
        assert_eq!(st.asked.load(SeqCst), 2);
        for left in [0.004, 0.005, 0.01] {
            *st.left.lock().unwrap() = left;
            read_again(&shared, &["agy-1"]).await;
            assert_eq!(turn(&shared).await.0, 429, "{left} left");
            assert_eq!(st.asked.load(SeqCst), 2, "{left} left: asked again, turned away again");
        }
        // Its week read refilled, its reset the same (a reset this pool
        // didn't claim): Google's time stands. (Replaced 2026-11-29: "a
        // reading of the refused window under 90% used settles the
        // refusal", by the review's rule, "a refusal Google gave is true
        // until the time it gave"; the lead accepted that an account so
        // refilled waits for Google's time, never looping.)
        *st.left.lock().unwrap() = 0.95;
        read_again(&shared, &["agy-1"]).await;
        assert_eq!(turn(&shared).await.0, 429, "refilled by a reading alone, and the refusal settled");
        assert_eq!(st.asked.load(SeqCst), 2);
        let held = back(&shared, &["agy-1"], "gemini-4-neon");
        assert!(held.is_some_and(|b| (b - st.week).abs() <= 60), "held until {held:?}, not its week's reset");
        // Its week's next period read (its reset moved on): served again.
        *st.reset.lock().unwrap() = Some(st.week + 7 * 86400);
        st.out.store(false, SeqCst);
        read_again(&shared, &["agy-1"]).await;
        assert_eq!(turn(&shared).await, (200, "Solo".into(), None), "a new period, and still held");
        assert_eq!(st.asked.load(SeqCst), 3);
        assert!(shared.snapshot().account("agy-1").unwrap().bucket_refusals.is_empty());
    }

    /// A quota read asked for before Google turned an account away, its
    /// answer coming after, settles nothing of the refusal (the refusal in
    /// words alone, as `in_words` says it): the next turn doesn't go back
    /// to the account that read showed with room.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_read_asked_before_a_refusal_settles_nothing() {
        struct Two {
            out: AtomicBool,
            asked: [AtomicUsize; 2],
            hold: AtomicBool,
            arrived: tokio::sync::Notify,
            release: tokio::sync::Notify,
            week: i64,
        }
        let st = Arc::new(Two {
            out: AtomicBool::new(false),
            asked: Default::default(),
            hold: AtomicBool::new(false),
            arrived: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            week: now() + 136 * 3600 + 54 * 60 + 39,
        });
        let (made, sum) = (st.clone(), st.clone());
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move |h: HeaderMap| {
                    let st = made.clone();
                    async move {
                        let i = of(&token(&h));
                        st.asked[i].fetch_add(1, SeqCst);
                        if i == 0 && st.out.load(SeqCst) {
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(in_words(st.week))).into_response();
                        }
                        Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                    }
                }),
            )
            .route(
                "/v1internal:retrieveUserQuotaSummary",
                post(move |h: HeaderMap| {
                    let st = sum.clone();
                    async move {
                        let i = of(&token(&h));
                        // (What it read as it was asked: 75% of agy-1's
                        // week used, its five hours the soonest to reset.)
                        let read = if i == 0 {
                            gemini_models((Some(0.25), Some(st.week)), (Some(0.6), Some(now() + 2 * 3600)))
                        } else {
                            gemini_models((Some(0.5), Some(st.week + 86400)), (Some(0.9), Some(now() + 4 * 3600)))
                        };
                        if i == 0 && st.hold.swap(false, SeqCst) {
                            st.arrived.notify_one();
                            st.release.notified().await;
                        }
                        axum::Json(read)
                    }
                }),
            );
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Agy 1", "Agy 2"]);
        let two = ["agy-1", "agy-2"];
        read_again(&shared, &two).await;
        assert_eq!(turn(&shared).await, (200, "Agy 1".into(), None));
        // A read of agy-1 asked for, its answer held...
        st.hold.store(true, SeqCst);
        let reading = tokio::spawn({
            let shared = shared.clone();
            async move { shared.sync(Some("agy-1")).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), st.arrived.notified()).await.expect("the read reached the stand-in");
        // ...while Google turns agy-1 away: on to agy-2.
        st.out.store(true, SeqCst);
        assert_eq!(turn(&shared).await, (200, "Agy 2".into(), None));
        // The answer comes: the refusal stands, agy-1's week spent.
        st.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(10), reading).await.expect("the read ended").unwrap();
        assert_eq!(turn(&shared).await, (200, "Agy 2".into(), None), "the read from before the refusal sent the turn back to agy-1");
        assert_eq!([st.asked[0].load(SeqCst), st.asked[1].load(SeqCst)], [2, 2]);
        let held = back(&shared, &["agy-1"], "gemini-4-neon");
        assert!(held.is_some_and(|b| (b - st.week).abs() <= 60), "agy-1 held until {held:?}");
        assert!(shared.snapshot().account("agy-1").unwrap().windows.iter().any(|w| w.name == "gemini-weekly" && w.used >= 100.0), "its week no longer shown spent");
    }

    /// A refusal in words alone ("You have exhausted your capacity on
    /// this model. Your quota will reset after …") holds the model asked
    /// for, not every model of the account for days: before its quota has
    /// been read (its reads failing), and with one bucket for all its
    /// models, Flash still serves.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_refusal_in_words_holds_the_model_asked_for() {
        for one_bucket in [false, true] {
            let week = now() + 136 * 3600 + 54 * 60 + 39;
            let asked = Arc::new(AtomicUsize::new(0));
            let reads = Arc::new(AtomicUsize::new(0));
            let (counted, read) = (asked.clone(), reads.clone());
            let fake = Router::new()
                .route(
                    "/v1internal:streamGenerateContent",
                    post(move |body: axum::body::Bytes| {
                        let counted = counted.clone();
                        async move {
                            counted.fetch_add(1, SeqCst);
                            if model_of(&body).starts_with("gemini-4-neon") {
                                return (StatusCode::TOO_MANY_REQUESTS, axum::Json(in_words(week))).into_response();
                            }
                            Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                        }
                    }),
                )
                .route(
                    "/v1internal:retrieveUserQuotaSummary",
                    post(move || {
                        let read = read.clone();
                        async move {
                            read.fetch_add(1, SeqCst);
                            if !one_bucket {
                                return (StatusCode::SERVICE_UNAVAILABLE, "not now").into_response();
                            }
                            axum::Json(json!({"buckets": [bucket("all-models-weekly", "Weekly", "7d", Some(0.5), Some(week + 86400))]})).into_response()
                        }
                    }),
                );
            let base = format!("http://{}", serve(fake).await);
            let shared = pool(&base, &["Agy A"]);
            // (On a gateway runtime, so the read the refusal starts,
            // `sync_soon`, runs as it does in the pool: Astra's third
            // review, #22.)
            shared.set_runtime(tokio::runtime::Handle::current());
            if one_bucket {
                read_again(&shared, &["agy-1"]).await;
                let windows = shared.snapshot().account("agy-1").unwrap().windows.clone();
                assert!(windows.len() == 1 && windows[0].is_shared(), "{windows:?}");
            }
            let before = reads.load(SeqCst);
            shared.pool.lock().unwrap().account_mut("agy-1").unwrap().synced = None;
            assert_eq!(turn(&shared).await.0, 429, "one bucket: {one_bucket}");
            if one_bucket {
                // The read the refusal starts, waited for to its end before
                // any read of the test's own: Neon held, Flash not.
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while reads.load(SeqCst) == before || shared.snapshot().account("agy-1").unwrap().synced.is_none() {
                    assert!(std::time::Instant::now() < deadline, "the read the refusal starts never came");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let neon = back(&shared, &["agy-1"], "gemini-4-neon");
                assert!(neon.is_some_and(|b| (b - week).abs() <= 60), "Neon let go by the read its refusal started: held until {neon:?}");
                assert_eq!(back(&shared, &["agy-1"], "gemini-3-flash"), None, "Flash held by the read the Neon refusal started");
            }
            // The read the refusal starts (`sync_soon`), and more: a bucket
            // for every model with room, the refusal no bucket of its own
            // (its time not the bucket's), Neon held until its time all the
            // same, never asked again meanwhile; Flash still serves.
            for _ in 0..2 {
                read_again(&shared, &["agy-1"]).await;
                let neon = back(&shared, &["agy-1"], "gemini-4-neon");
                assert!(neon.is_some_and(|b| (b - week).abs() <= 60), "one bucket: {one_bucket}: Neon held until {neon:?}");
                assert_eq!(back(&shared, &["agy-1"], "gemini-3-flash"), None, "one bucket: {one_bucket}: Flash held too");
                assert_eq!(turn(&shared).await.0, 429, "one bucket: {one_bucket}");
            }
            assert_eq!(asked.load(SeqCst), 1, "one bucket: {one_bucket}: Neon asked of it again, its refusal settled by a reading");
            assert_eq!(turn_for(&shared, "gemini-3-flash").await, (200, "Agy A".into(), None), "one bucket: {one_bucket}");
            assert_eq!(asked.load(SeqCst), 2);
        }
    }

    /// Google's quota summary, of `buckets` (one group's), and the reset
    /// credits it has (`banked`).
    fn summary_of(buckets: Vec<Value>, banked: Vec<Value>) -> Value {
        json!({"groups": [{"displayName": "Gemini Models", "buckets": buckets}], "bankedResets": banked})
    }

    /// Google's refusal of `model`'s quota until `reset`, its reason given.
    fn quota_exhausted(model: &str, reset: i64) -> Value {
        json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "Individual quota reached.", "details": [
            {"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "QUOTA_EXHAUSTED", "metadata": {"model": model, "quotaResetTimeStamp": at(reset)}}
        ]}})
    }

    /// A refusal whose time is a bucket's reset is that bucket's: a bucket
    /// for every model refused under a Neon request has every model out with
    /// it (what a spent shared bucket means), Flash too, until its time,
    /// whatever the readings after say.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_refusal_of_a_shared_bucket_holds_every_model() {
        let week = now() + 136 * 3600 + 54 * 60 + 39;
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move |body: axum::body::Bytes| {
                    let counted = counted.clone();
                    async move {
                        counted.fetch_add(1, SeqCst);
                        // (Whatever the model: the bucket for every model is spent.)
                        assert!(!model_of(&body).is_empty());
                        (StatusCode::TOO_MANY_REQUESTS, axum::Json(in_words(week))).into_response()
                    }
                }),
            )
            .route("/v1internal:retrieveUserQuotaSummary", post(move || async move { axum::Json(json!({"buckets": [bucket("all-models-weekly", "Weekly", "7d", Some(0.004), Some(week))]})) }));
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Agy A"]);
        read_again(&shared, &["agy-1"]).await;
        assert_eq!(turn(&shared).await.0, 429);
        for _ in 0..2 {
            read_again(&shared, &["agy-1"]).await;
            for family in ["gemini-4-neon", "gemini-3-flash"] {
                let held = back(&shared, &["agy-1"], family);
                assert!(held.is_some_and(|b| (b - week).abs() <= 60), "{family} held until {held:?}");
            }
            assert_eq!(turn_for(&shared, "gemini-3-flash").await.0, 429);
        }
        assert_eq!(asked.load(SeqCst), 1, "asked again while its bucket for every model was refused");
    }

    /// Two refusals of one model under requests in flight together, of its
    /// week (until Friday) and of its five hours (until tonight), in either
    /// order: the later time holds, each bucket stays spent however it reads
    /// after, and the turns go on with another account.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_second_refusal_never_shortens_the_first() {
        for week_first in [true, false] {
            struct Held {
                arrived: AtomicUsize,
                both: tokio::sync::Notify,
                go: [tokio::sync::Notify; 2],
                asked: [AtomicUsize; 2],
            }
            let (week, five) = (now() + 4 * 86400, now() + 3 * 3600);
            let st = Arc::new(Held { arrived: AtomicUsize::new(0), both: tokio::sync::Notify::new(), go: Default::default(), asked: Default::default() });
            let (made, read) = (st.clone(), st.clone());
            let fake = Router::new()
                .route(
                    "/v1internal:streamGenerateContent",
                    post(move |h: HeaderMap| {
                        let st = made.clone();
                        async move {
                            let i = of(&token(&h));
                            st.asked[i].fetch_add(1, SeqCst);
                            if i == 1 {
                                return Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap();
                            }
                            // (agy-1: the first two held until both have come, then
                            // each answered when the test says: the first that came
                            // turned away for the bucket `week_first` says.)
                            let n = st.arrived.fetch_add(1, SeqCst);
                            if n == 1 {
                                st.both.notify_one();
                            }
                            st.go[n.min(1)].notified().await;
                            let until = if (n == 0) == week_first { week } else { five };
                            (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-4-neon-xhigh", until))).into_response()
                        }
                    }),
                )
                .route(
                    "/v1internal:retrieveUserQuotaSummary",
                    post(move |h: HeaderMap| {
                        let _st = read.clone();
                        async move {
                            // (agy-1's five hours first; both its buckets read 99% used.)
                            if of(&token(&h)) == 0 {
                                axum::Json(gemini_models((Some(0.01), Some(week)), (Some(0.01), Some(five))))
                            } else {
                                axum::Json(gemini_models((Some(0.5), Some(week + 86400)), (Some(0.5), Some(now() + 4 * 3600))))
                            }
                        }
                    }),
                );
            let base = format!("http://{}", serve(fake).await);
            let shared = pool(&base, &["Agy 1", "Agy 2"]);
            let two = ["agy-1", "agy-2"];
            read_again(&shared, &two).await;
            let turns = (tokio::spawn(turn_in(shared.clone())), tokio::spawn(turn_in(shared.clone())));
            tokio::time::timeout(std::time::Duration::from_secs(10), st.both.notified()).await.expect("both turns at agy-1");
            st.go[0].notify_one();
            // (The first turn waited for to its end, its refusal kept, before
            // the second is answered: Astra's third review, #22.)
            let other = match tokio::time::timeout(std::time::Duration::from_secs(10), futures_util::future::select(turns.0, turns.1)).await.expect("the first turn ended") {
                futures_util::future::Either::Left((done, other)) | futures_util::future::Either::Right((done, other)) => {
                    assert_eq!(done.unwrap(), (200, "Agy 2".into(), None), "week first: {week_first}");
                    other
                }
            };
            st.go[1].notify_one();
            let (status, account, _) = tokio::time::timeout(std::time::Duration::from_secs(10), other).await.expect("the turn ended").unwrap();
            assert_eq!((status, account.as_str()), (200, "Agy 2"), "week first: {week_first}");
            for _ in 0..2 {
                read_again(&shared, &two).await;
                let held = back(&shared, &["agy-1"], "gemini-4-neon");
                assert!(held.is_some_and(|b| (b - week).abs() <= 60), "week first: {week_first}: held until {held:?}, not until Friday");
                let spent: Vec<(String, bool)> = shared.snapshot().account("agy-1").unwrap().windows.iter().map(|w| (w.name.clone(), w.used >= 100.0)).collect();
                assert_eq!(spent, vec![("gemini-weekly".into(), true), ("gemini-five-hour".into(), true)], "week first: {week_first}");
                assert_eq!(turn(&shared).await, (200, "Agy 2".into(), None), "week first: {week_first}");
            }
            assert_eq!(st.asked[0].load(SeqCst), 2, "week first: {week_first}: agy-1 asked again");
        }
    }

    /// A turn of agy's on a task of its own, beside another.
    async fn turn_in(shared: Arc<Shared>) -> (u16, String, Option<String>) {
        turn_with(&shared, "gemini-4-neon-xhigh", false).await
    }

    /// A reset this pool claims for Flash, Google's reply carrying a
    /// summary read before Neon was turned away (its week with room): the
    /// reply settles Flash's bucket alone, never Neon's refusal, which holds
    /// until its time; Flash serves, Neon isn't asked again.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_claims_reply_never_shortens_a_refusal() {
        let (week, five) = (now() + 4 * 86400, now() + 3 * 3600);
        let asked: Arc<[AtomicUsize; 2]> = Arc::new(Default::default());
        let claimed = Arc::new(AtomicBool::new(false));
        let (counted, made_claim, read_claim, set_claim) = (asked.clone(), claimed.clone(), claimed.clone(), claimed.clone());
        let neon = move |used_left: f64| bucket("neon-weekly", "Gemini 4 Neon Weekly", "7d", Some(used_left), Some(week));
        let flash = move |left: f64| json!({"bucketId": "flash-five-hour", "displayName": "Gemini 3 Flash Five Hour", "window": "5h", "remainingFraction": left, "resetTime": at(five), "models": ["gemini-3-flash"]});
        let credit = json!({"resetId": "rst-flash", "displayLabel": "Flash reset", "remainingCount": 1, "claimable": true, "expireTime": at(now() + 10 * 86400), "bucketIds": ["flash-five-hour"]});
        let (neon2, flash2, credit2) = (neon, flash, credit.clone());
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move |body: axum::body::Bytes| {
                    let (counted, claimed) = (counted.clone(), made_claim.clone());
                    async move {
                        if model_of(&body).starts_with("gemini-4-neon") {
                            counted[0].fetch_add(1, SeqCst);
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-4-neon-xhigh", week))).into_response();
                        }
                        counted[1].fetch_add(1, SeqCst);
                        if !claimed.load(SeqCst) {
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-3-flash", five))).into_response();
                        }
                        Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                    }
                }),
            )
            .route(
                "/v1internal:retrieveUserQuotaSummary",
                post(move || {
                    let claimed = read_claim.clone();
                    let credit = credit2.clone();
                    async move {
                        // (Neon's week read 99% used; Flash's five hours spent until claimed.)
                        let flash_left = if claimed.load(SeqCst) { 1.0 } else { 0.0 };
                        axum::Json(summary_of(vec![neon2(0.01), flash2(flash_left)], if claimed.load(SeqCst) { vec![] } else { vec![credit] }))
                    }
                }),
            )
            .route(
                "/v1internal:claimBankedQuotaReset",
                post(move || {
                    let claimed = set_claim.clone();
                    async move {
                        claimed.store(true, SeqCst);
                        // (Its summary read before Neon was turned away: its week with room.)
                        axum::Json(json!({"quotaSummary": summary_of(vec![neon(0.7), flash(1.0)], vec![])}))
                    }
                }),
            );
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Agy A"]);
        read_again(&shared, &["agy-1"]).await;
        assert_eq!(turn(&shared).await.0, 429, "Neon turned away");
        read_again(&shared, &["agy-1"]).await;
        assert_eq!(turn_for(&shared, "gemini-3-flash").await, (200, "Agy A".into(), None), "Flash served after its reset was claimed");
        assert!(claimed.load(SeqCst), "no reset claimed");
        let held = back(&shared, &["agy-1"], "gemini-4-neon");
        assert!(held.is_some_and(|b| (b - week).abs() <= 60), "Neon held until {held:?}");
        // (And shown: its week spent after the claim's summary, never the 30%
        // used it read before the refusal; Opus's third review, #7.)
        let neon_week = shared.snapshot().account("agy-1").unwrap().windows.iter().find(|w| w.name == "neon-weekly").map(|w| w.used);
        assert!(neon_week.is_some_and(|u| u >= 100.0), "Neon's week shown with room after the claim: {neon_week:?}");
        assert_eq!(turn(&shared).await.0, 429);
        assert_eq!(asked[0].load(SeqCst), 1, "Neon asked again, its refusal settled by the claim's reply");
    }

    /// A reading of a refused bucket that leaves out its reset (a sparse
    /// summary), asked for before the refusal or after it, never unmarks
    /// it: the bucket stays spent, kept with its reset, and the account
    /// isn't asked again until the time Google gave.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_sparse_reading_never_unmarks_a_refused_bucket() {
        struct Sparse {
            out: AtomicBool,
            asked: [AtomicUsize; 2],
            hold: AtomicBool,
            arrived: tokio::sync::Notify,
            release: tokio::sync::Notify,
            week: i64,
            /// What's left of agy-1's week in a sparse reading.
            left: Mutex<f64>,
        }
        let st = Arc::new(Sparse {
            out: AtomicBool::new(false),
            asked: Default::default(),
            hold: AtomicBool::new(false),
            arrived: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            week: now() + 136 * 3600 + 54 * 60 + 39,
            left: Mutex::new(0.25),
        });
        let (made, sum) = (st.clone(), st.clone());
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move |h: HeaderMap| {
                    let st = made.clone();
                    async move {
                        let i = of(&token(&h));
                        st.asked[i].fetch_add(1, SeqCst);
                        if i == 0 && st.out.load(SeqCst) {
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-4-neon-xhigh", st.week))).into_response();
                        }
                        Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                    }
                }),
            )
            .route(
                "/v1internal:retrieveUserQuotaSummary",
                post(move |h: HeaderMap| {
                    let st = sum.clone();
                    async move {
                        let i = of(&token(&h));
                        if i == 1 {
                            return axum::Json(gemini_models((Some(0.5), Some(st.week + 86400)), (Some(0.9), Some(now() + 4 * 3600))));
                        }
                        // (agy-1 read with its week's reset left out once it's
                        // been read in full: what's left, then nothing more.)
                        let sparse = st.hold.load(SeqCst) || st.out.load(SeqCst);
                        let left = *st.left.lock().unwrap();
                        let read = gemini_models((Some(left), (!sparse).then_some(st.week)), (Some(0.6), Some(now() + 2 * 3600)));
                        if st.hold.swap(false, SeqCst) {
                            st.arrived.notify_one();
                            st.release.notified().await;
                        }
                        axum::Json(read)
                    }
                }),
            );
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Agy 1", "Agy 2"]);
        let two = ["agy-1", "agy-2"];
        read_again(&shared, &two).await;
        assert_eq!(turn(&shared).await, (200, "Agy 1".into(), None));
        // A sparse read of agy-1 asked for, its answer held...
        st.hold.store(true, SeqCst);
        let reading = tokio::spawn({
            let shared = shared.clone();
            async move { shared.sync(Some("agy-1")).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), st.arrived.notified()).await.expect("the read reached the stand-in");
        // ...while Google turns agy-1's week away: on to agy-2.
        st.out.store(true, SeqCst);
        assert_eq!(turn(&shared).await, (200, "Agy 2".into(), None));
        st.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(10), reading).await.expect("the read ended").unwrap();
        let week_of = |s: &Arc<Shared>| s.snapshot().account("agy-1").unwrap().windows.iter().find(|w| w.name == "gemini-weekly").map(|w| (w.used >= 100.0, w.resets_at));
        assert_eq!(week_of(&shared), Some((true, Some(st.week))), "its week unmarked by the sparse reading from before");
        assert_eq!(turn(&shared).await, (200, "Agy 2".into(), None));
        // A sparse read after the refusal, its week 99% used: the same.
        *st.left.lock().unwrap() = 0.01;
        read_again(&shared, &["agy-1"]).await;
        assert_eq!(week_of(&shared), Some((true, Some(st.week))), "its week unmarked by a sparse reading after");
        let held = back(&shared, &["agy-1"], "gemini-4-neon");
        assert!(held.is_some_and(|b| (b - st.week).abs() <= 60), "agy-1 held until {held:?}");
        assert_eq!(turn(&shared).await, (200, "Agy 2".into(), None));
        assert_eq!(st.asked[0].load(SeqCst), 2, "agy-1 asked again");
    }

    /// A refusal of a model alone (its time no bucket's reset) stays shown
    /// while it holds: a window of its own at every reading after, so the
    /// Accounts tab and Deskbar never show the account usable for it; and
    /// a reset this pool claims of a bucket shared by every model, which
    /// isn't the refusal's scope, leaves it standing (Opus's third review,
    /// #1: its window went at the read the refusal itself starts, and a
    /// claim of the shared bucket then dropped the refusal).
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_models_refusal_stays_shown_and_a_shared_claim_keeps_it() {
        let (week, five) = (now() + 4 * 86400, now() + 3 * 3600);
        struct St {
            spent: AtomicBool,
            claimed: AtomicBool,
            asked: [AtomicUsize; 2],
        }
        let st = Arc::new(St { spent: AtomicBool::new(false), claimed: AtomicBool::new(false), asked: Default::default() });
        let (made, read, claim) = (st.clone(), st.clone(), st.clone());
        // (One bucket for every model, its five hours.)
        let shared_bucket = move |left: Option<f64>| bucket("shared-5h", "5-hour", "5h", left, Some(five));
        let credit = json!({"resetId": "rst-shared", "displayLabel": "5-hour reset", "remainingCount": 1, "claimable": true, "expireTime": at(now() + 10 * 86400), "bucketIds": ["shared-5h"]});
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move |body: axum::body::Bytes| {
                    let st = made.clone();
                    async move {
                        if model_of(&body).starts_with("gemini-4-neon") {
                            st.asked[0].fetch_add(1, SeqCst);
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-4-neon-xhigh", week))).into_response();
                        }
                        st.asked[1].fetch_add(1, SeqCst);
                        Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                    }
                }),
            )
            .route(
                "/v1internal:retrieveUserQuotaSummary",
                post(move || {
                    let (st, credit) = (read.clone(), credit.clone());
                    async move {
                        let spent = st.spent.load(SeqCst) && !st.claimed.load(SeqCst);
                        let banked = if spent { vec![credit] } else { vec![] };
                        axum::Json(json!({"buckets": [shared_bucket(if spent { None } else { Some(0.5) })], "bankedResets": banked}))
                    }
                }),
            )
            .route(
                "/v1internal:claimBankedQuotaReset",
                post(move || {
                    let st = claim.clone();
                    async move {
                        st.claimed.store(true, SeqCst);
                        axum::Json(json!({"quotaSummary": {"buckets": [shared_bucket(Some(1.0))], "bankedResets": []}}))
                    }
                }),
            );
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Agy A"]);
        read_again(&shared, &["agy-1"]).await;
        // Neon turned away until a time no bucket resets at: Neon alone.
        assert_eq!(turn(&shared).await.0, 429);
        // Read again, as the pool does after: Neon held, and shown held.
        let shown =
            |s: &Arc<Shared>| s.snapshot().account("agy-1").unwrap().windows.iter().any(|w| w.name == "model:gemini-4-neon" && w.used >= 100.0 && w.resets_at.is_some_and(|r| (r - week).abs() <= 60));
        for _ in 0..2 {
            read_again(&shared, &["agy-1"]).await;
            let held = back(&shared, &["agy-1"], "gemini-4-neon");
            assert!(held.is_some_and(|b| (b - week).abs() <= 60), "Neon held until {held:?}");
            assert!(shown(&shared), "Neon's refusal no longer shown: {:?}", shared.snapshot().account("agy-1").unwrap().windows);
        }
        // Its bucket for every model spent, a reset of it banked: a Flash
        // turn has it claimed, and is answered.
        st.spent.store(true, SeqCst);
        read_again(&shared, &["agy-1"]).await;
        assert_eq!(turn_for(&shared, "gemini-3-flash").await, (200, "Agy A".into(), None), "Flash not answered after the shared bucket's reset");
        assert!(st.claimed.load(SeqCst), "no reset claimed");
        // Neon's refusal, not that bucket's, stands, and is shown.
        let held = back(&shared, &["agy-1"], "gemini-4-neon");
        assert!(held.is_some_and(|b| (b - week).abs() <= 60), "Neon's refusal dropped by a claim of another scope: held until {held:?}");
        assert!(shown(&shared), "Neon's refusal no longer shown after the claim");
        assert_eq!(turn(&shared).await.0, 429);
        assert_eq!(st.asked[0].load(SeqCst), 1, "Neon asked again");
    }

    /// A refusal is never discarded: Google's refusal of a Neon turn that
    /// comes after this pool claimed a reset of another bucket (Flash's)
    /// on the same account holds Neon until its time, and the turn isn't
    /// sent there again (Astra's third review, #1: the claim moved the
    /// account's reset revision, the refusal was dropped, and the turn
    /// went back to the account to be turned away again).
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_refusal_answered_across_another_buckets_claim_stands() {
        let (week, five) = (now() + 4 * 86400, now() + 3 * 3600);
        struct St {
            claimed: AtomicBool,
            asked: [AtomicUsize; 2],
            arrived: tokio::sync::Notify,
            go: tokio::sync::Notify,
        }
        let st = Arc::new(St { claimed: AtomicBool::new(false), asked: Default::default(), arrived: tokio::sync::Notify::new(), go: tokio::sync::Notify::new() });
        let (made, read, claim) = (st.clone(), st.clone(), st.clone());
        let neon = move |left: f64| bucket("neon-weekly", "Gemini 4 Neon Weekly", "7d", Some(left), Some(week));
        let flash = move |left: f64| json!({"bucketId": "flash-five-hour", "displayName": "Gemini 3 Flash Five Hour", "window": "5h", "remainingFraction": left, "resetTime": at(five), "models": ["gemini-3-flash"]});
        let credit = json!({"resetId": "rst-flash", "displayLabel": "Flash reset", "remainingCount": 1, "claimable": true, "expireTime": at(now() + 10 * 86400), "bucketIds": ["flash-five-hour"]});
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move |body: axum::body::Bytes| {
                    let st = made.clone();
                    async move {
                        if model_of(&body).starts_with("gemini-4-neon") {
                            // (The first held until the test says, Flash's
                            // reset claimed meanwhile.)
                            if st.asked[0].fetch_add(1, SeqCst) == 0 {
                                st.arrived.notify_one();
                                st.go.notified().await;
                            }
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-4-neon-xhigh", week))).into_response();
                        }
                        st.asked[1].fetch_add(1, SeqCst);
                        Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                    }
                }),
            )
            .route(
                "/v1internal:retrieveUserQuotaSummary",
                post(move || {
                    let (st, credit) = (read.clone(), credit.clone());
                    async move {
                        let claimed = st.claimed.load(SeqCst);
                        axum::Json(summary_of(vec![neon(0.01), flash(if claimed { 1.0 } else { 0.0 })], if claimed { vec![] } else { vec![credit] }))
                    }
                }),
            )
            .route(
                "/v1internal:claimBankedQuotaReset",
                post(move || {
                    let st = claim.clone();
                    async move {
                        st.claimed.store(true, SeqCst);
                        axum::Json(json!({"quotaSummary": summary_of(vec![neon(0.01), flash(1.0)], vec![])}))
                    }
                }),
            );
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Agy A"]);
        read_again(&shared, &["agy-1"]).await;
        let neon_turn = tokio::spawn(turn_in(shared.clone()));
        tokio::time::timeout(Duration::from_secs(10), st.arrived.notified()).await.expect("the Neon turn at agy-1");
        // Flash's five hours spent, their reset banked: claimed, and answered.
        assert_eq!(turn_with(&shared, "gemini-3-flash", false).await, (200, "Agy A".into(), None));
        assert!(st.claimed.load(SeqCst), "no reset claimed");
        // Google's answer to the Neon turn comes: its refusal stands.
        st.go.notify_one();
        let (status, _, _) = tokio::time::timeout(Duration::from_secs(10), neon_turn).await.expect("the Neon turn ended").unwrap();
        assert_eq!(status, 429);
        assert_eq!(st.asked[0].load(SeqCst), 1, "the refusal dropped, and the turn sent to agy-1 again");
        let held = back(&shared, &["agy-1"], "gemini-4-neon");
        assert!(held.is_some_and(|b| (b - week).abs() <= 60), "Neon held until {held:?}");
    }

    /// A reset this pool claims clears only the refusals recorded before
    /// it was asked for: one Google gave while the claim was on its way (a
    /// Flash turn sent before Flash's five hours ran out, answered while
    /// their reset was being claimed) stands until its time (Astra's third
    /// review, #2).
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_a_claim_clears_only_refusals_from_before_it() {
        let five = now() + 3 * 3600;
        struct St {
            spent: AtomicBool,
            claimed: AtomicBool,
            asked: [AtomicUsize; 2],
            turn_at: tokio::sync::Notify,
            turn_go: tokio::sync::Notify,
            claim_at: tokio::sync::Notify,
            claim_go: tokio::sync::Notify,
        }
        let st = Arc::new(St {
            spent: AtomicBool::new(false),
            claimed: AtomicBool::new(false),
            asked: Default::default(),
            turn_at: tokio::sync::Notify::new(),
            turn_go: tokio::sync::Notify::new(),
            claim_at: tokio::sync::Notify::new(),
            claim_go: tokio::sync::Notify::new(),
        });
        let (made, read, claim) = (st.clone(), st.clone(), st.clone());
        let flash = move |left: Option<f64>, reset: i64| {
            let mut b = json!({"bucketId": "flash-five-hour", "displayName": "Gemini 3 Flash Five Hour", "window": "5h", "resetTime": at(reset), "models": ["gemini-3-flash"]});
            if let Some(left) = left {
                b["remainingFraction"] = json!(left);
            }
            b
        };
        let credit = json!({"resetId": "rst-flash", "displayLabel": "Flash reset", "remainingCount": 1, "claimable": true, "expireTime": at(now() + 10 * 86400), "bucketIds": ["flash-five-hour"]});
        let fake = Router::new()
            .route(
                "/v1internal:streamGenerateContent",
                post(move |h: HeaderMap| {
                    let st = made.clone();
                    async move {
                        let i = of(&token(&h));
                        if st.asked[i].fetch_add(1, SeqCst) == 0 && i == 0 {
                            // (agy-1's first turn held: answered, turned
                            // away, once the reset is being claimed.)
                            st.turn_at.notify_one();
                            st.turn_go.notified().await;
                            return (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-3-flash", five))).into_response();
                        }
                        Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap()
                    }
                }),
            )
            .route(
                "/v1internal:retrieveUserQuotaSummary",
                post(move |h: HeaderMap| {
                    let (st, credit) = (read.clone(), credit.clone());
                    async move {
                        // (agy-2's five hours reset an hour later.)
                        if of(&token(&h)) == 1 {
                            return axum::Json(summary_of(vec![flash(Some(0.5), five + 3600)], vec![]));
                        }
                        let (spent, claimed) = (st.spent.load(SeqCst), st.claimed.load(SeqCst));
                        let left = if claimed {
                            Some(1.0)
                        } else if spent {
                            None
                        } else {
                            Some(0.5)
                        };
                        axum::Json(summary_of(vec![flash(left, five)], if spent && !claimed { vec![credit] } else { vec![] }))
                    }
                }),
            )
            .route(
                "/v1internal:claimBankedQuotaReset",
                post(move || {
                    let st = claim.clone();
                    async move {
                        st.claim_at.notify_one();
                        st.claim_go.notified().await;
                        st.claimed.store(true, SeqCst);
                        axum::Json(json!({"quotaSummary": summary_of(vec![flash(Some(1.0), five)], vec![])}))
                    }
                }),
            );
        let base = format!("http://{}", serve(fake).await);
        let shared = pool(&base, &["Agy 1", "Agy 2"]);
        let two = ["agy-1", "agy-2"];
        read_again(&shared, &two).await;
        // A Flash turn at agy-1 (its five hours the sooner to reset), its
        // answer held...
        let first = tokio::spawn({
            let shared = shared.clone();
            async move { turn_with(&shared, "gemini-3-flash", false).await }
        });
        tokio::time::timeout(Duration::from_secs(10), st.turn_at.notified()).await.expect("the turn at agy-1");
        // ...while agy-1's five hours run out (used elsewhere) and their
        // reset is claimed...
        st.spent.store(true, SeqCst);
        read_again(&shared, &["agy-1"]).await;
        let claiming = tokio::spawn({
            let shared = shared.clone();
            async move { shared.redeem("agy-1").await }
        });
        tokio::time::timeout(Duration::from_secs(10), st.claim_at.notified()).await.expect("the claim at Google");
        // ...Google turns the turn away: on to agy-2.
        st.turn_go.notify_one();
        let (status, account, _) = tokio::time::timeout(Duration::from_secs(10), first).await.expect("the turn ended").unwrap();
        assert_eq!((status, account.as_str()), (200, "Agy 2"));
        // The claim done: the refusal Google gave while it was on its way
        // stands.
        st.claim_go.notify_one();
        tokio::time::timeout(Duration::from_secs(10), claiming).await.expect("the claim ended").unwrap().expect("claimed");
        assert!(st.claimed.load(SeqCst));
        let kept = shared.snapshot().account("agy-1").unwrap().bucket_refusals.get("flash-five-hour").map(|r| r.until);
        assert!(kept.is_some_and(|u| (u - five).abs() <= 60), "the refusal given while the claim was on its way cleared: {kept:?}");
        assert_eq!(turn_for(&shared, "gemini-3-flash").await, (200, "Agy 2".into(), None), "sent to agy-1, whose refusal from after the claim was asked for stands");
        assert_eq!(st.asked[0].load(SeqCst), 1, "agy-1 asked again");
    }

    /// Two refusals of one bucket under turns in flight together, Google's
    /// times 14 minutes either side of the bucket's reset as read, in
    /// either order: both are the bucket's (matched by its reset as read,
    /// never by the first refusal's time), the later time holds, and every
    /// model of the bucket is out until then (Astra's third review, #5:
    /// the first time put in place of the bucket's reset, the second
    /// missed it by 28 minutes and held Neon alone, Flash let back 28
    /// minutes early). The first turn is waited for to its end, its
    /// refusal kept, before the second is answered.
    #[ignore = "live: the Token Pool, real processes and sockets"]
    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_two_refusals_of_one_bucket_both_take_it() {
        for early_first in [true, false] {
            struct Held {
                arrived: AtomicUsize,
                both: tokio::sync::Notify,
                go: [tokio::sync::Notify; 2],
            }
            let noon = now() + 4 * 3600;
            let (early, late) = (noon - 14 * 60, noon + 14 * 60);
            let st = Arc::new(Held { arrived: AtomicUsize::new(0), both: tokio::sync::Notify::new(), go: Default::default() });
            let made = st.clone();
            let fake = Router::new()
                .route(
                    "/v1internal:streamGenerateContent",
                    post(move |h: HeaderMap| {
                        let st = made.clone();
                        async move {
                            if of(&token(&h)) == 1 {
                                return Response::builder().header("content-type", "text/event-stream").body(Body::from(ANSWERED)).unwrap();
                            }
                            let n = st.arrived.fetch_add(1, SeqCst);
                            if n == 1 {
                                st.both.notify_one();
                            }
                            st.go[n.min(1)].notified().await;
                            let until = if (n == 0) == early_first { early } else { late };
                            (StatusCode::TOO_MANY_REQUESTS, axum::Json(quota_exhausted("gemini-4-neon-xhigh", until))).into_response()
                        }
                    }),
                )
                .route(
                    "/v1internal:retrieveUserQuotaSummary",
                    post(move |h: HeaderMap| async move {
                        // (agy-1: one week for every Gemini model, resetting
                        // at noon, 99% used.)
                        if of(&token(&h)) == 0 {
                            axum::Json(json!({"groups": [{"displayName": "Gemini Models", "buckets": [bucket("gemini-weekly", "Weekly", "7d", Some(0.01), Some(noon))]}]}))
                        } else {
                            axum::Json(gemini_models((Some(0.5), Some(noon + 86400)), (Some(0.5), Some(now() + 5 * 3600))))
                        }
                    }),
                );
            let base = format!("http://{}", serve(fake).await);
            let shared = pool(&base, &["Agy 1", "Agy 2"]);
            read_again(&shared, &["agy-1", "agy-2"]).await;
            let turns = (tokio::spawn(turn_in(shared.clone())), tokio::spawn(turn_in(shared.clone())));
            tokio::time::timeout(Duration::from_secs(10), st.both.notified()).await.expect("both turns at agy-1");
            st.go[0].notify_one();
            let other = match tokio::time::timeout(Duration::from_secs(10), futures_util::future::select(turns.0, turns.1)).await.expect("the first turn ended") {
                futures_util::future::Either::Left((done, other)) | futures_util::future::Either::Right((done, other)) => {
                    assert_eq!(done.unwrap(), (200, "Agy 2".into(), None), "early first: {early_first}");
                    other
                }
            };
            st.go[1].notify_one();
            let (status, account, _) = tokio::time::timeout(Duration::from_secs(10), other).await.expect("the second turn ended").unwrap();
            assert_eq!((status, account.as_str()), (200, "Agy 2"), "early first: {early_first}");
            for family in ["gemini-4-neon", "gemini-3-flash"] {
                let held = back(&shared, &["agy-1"], family);
                assert!(held.is_some_and(|b| (b - late).abs() <= 60), "early first: {early_first}: {family} held until {held:?}, not until the later refusal's time");
            }
        }
    }
}
