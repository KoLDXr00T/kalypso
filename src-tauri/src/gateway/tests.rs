use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use super::*;

/// What the fake provider saw.
#[derive(Default)]
struct Seen {
    path: String,
    headers: Vec<(String, String)>,
    body: serde_json::Value,
}

type Upstream = Arc<Mutex<Seen>>;

const SSE: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-5-5\",\"usage\":{\"input_tokens\":1000,\"cache_read_input_tokens\":2000,\"output_tokens\":1}}}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":500}}\n\n";

async fn fake(State(seen): State<Upstream>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let stream = body["stream"].as_bool().unwrap_or(false);
    let path = parts.uri.path().to_string();
    let prompt = body.pointer("/messages/0/content").and_then(|c| c.as_str()).unwrap_or_default();
    let is_judge = body["system"].as_str().is_some_and(|s| s.starts_with("You are a security policy judge"));
    let judge_verdict = is_judge.then(|| if prompt.contains("DROP") { "DENY: dropping tables" } else { "ALLOW" });
    // The same judge, asked the OpenAI way: its instructions are the first message.
    let openai_judge = prompt.starts_with("You are a security policy judge").then(|| {
        let data = body.pointer("/messages/1/content").and_then(|c| c.as_str()).unwrap_or_default();
        if data.contains("DROP") {
            "DENY: dropping tables"
        } else {
            "ALLOW"
        }
    });
    *seen.lock().unwrap() = Seen {
        path: path.clone(),
        headers: parts.headers.iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string())).collect(),
        body,
    };
    if let Some(text) = judge_verdict {
        return axum::Json(serde_json::json!({
            "model": "claude-haiku-5-5", "content": [{"type": "text", "text": text}], "usage": {"input_tokens": 400, "output_tokens": 5},
        }))
        .into_response();
    }
    if let Some(text) = openai_judge {
        return axum::Json(serde_json::json!({"choices": [{"message": {"content": text}}]})).into_response();
    }
    if path.ends_with("/fail") {
        return (StatusCode::TOO_MANY_REQUESTS, axum::Json(serde_json::json!({"type": "error"}))).into_response();
    }
    if path.ends_with("chat/completions") {
        let usage = serde_json::json!({"model": "local-llama", "usage": {"prompt_tokens": 40, "completion_tokens": 2}});
        return axum::Json(usage).into_response();
    }
    if stream {
        return ([("content-type", "text/event-stream")], SSE).into_response();
    }
    axum::Json(serde_json::json!({
        "type": "message", "model": "claude-opus-5-5",
        "usage": {"input_tokens": 1_000_000, "output_tokens": 100_000, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0},
    }))
    .into_response()
}

struct Env {
    db: Arc<Db>,
    vault: Arc<Vault>,
    gw: String,
    seen: Upstream,
    events: tokio::sync::broadcast::Receiver<UsageEvent>,
}

async fn env() -> Env {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
    let vault = Arc::new(Vault::ephemeral());
    vault.create_ns_key(&db, "work").unwrap();
    vault.create_ns_key(&db, "lab").unwrap();

    let seen: Upstream = Default::default();
    let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_url = format!("http://{}", up.local_addr().unwrap());
    let app = axum::Router::new().fallback(fake).with_state(seen.clone());
    tokio::spawn(async move { axum::serve(up, app).await.unwrap() });

    vault.set(&db, "work", "ANTHROPIC_API_KEY", "sk-ant-real-provider-key", "gateway").unwrap();
    vault.set(&db, "work", "ANTHROPIC_BASE_URL", &up_url, "gateway").unwrap();
    vault.set(&db, "work", "OLLAMA_BASE_URL", &format!("{up_url}/v1"), "namespace").unwrap();

    let gw = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
    let events = gw.subscribe();
    let addr = gw.listen_tcp(0).await.unwrap();
    Env { db, vault, gw: format!("http://{addr}"), seen, events }
}

fn header<'a>(seen: &'a Seen, name: &str) -> Option<&'a str> {
    seen.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn swaps_the_virtual_key_and_meters_json() {
    let mut e = env().await;
    let token = mint(&e.db, "work", None, "laptop").unwrap().token;
    let res = reqwest::Client::new()
        .post(format!("{}/anthropic/v1/messages?beta=true", e.gw))
        .header("x-api-key", &token)
        .header("anthropic-version", "2023-06-01")
        .json(&serde_json::json!({"model": "claude-opus-5-5", "max_tokens": 16, "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["usage"]["input_tokens"], 1_000_000);

    let ev = e.events.recv().await.unwrap();
    {
        let seen = e.seen.lock().unwrap();
        assert_eq!(seen.path, "/v1/messages");
        assert_eq!(header(&seen, "x-api-key"), Some("sk-ant-real-provider-key"));
        assert_eq!(header(&seen, "anthropic-version"), Some("2023-06-01"));
        assert!(seen.headers.iter().all(|(_, v)| !v.contains(&token)), "virtual key leaked upstream");
    }
    // 1M input × $4 + 100k output × $20 = $6.
    assert_eq!((ev.ns.as_str(), ev.source.as_str(), ev.cost_micros), ("work", "laptop", Some(6_000_000)));

    let s = summary(&e.db, Some("work"), 30).unwrap();
    assert_eq!((s.totals.requests, s.totals.cost_micros, s.totals.input_tokens), (1, 6_000_000, 1_000_000));
    assert_eq!(s.by_model[0].name, "claude-opus-5-5");
    assert_eq!(s.by_day.len(), 1);
    assert_eq!((s.by_day_source[0].source.as_str(), s.by_day_source[0].cost_micros), ("laptop", 6_000_000));
    assert_eq!(summary(&e.db, Some("lab"), 30).unwrap().totals.requests, 0);
    let _ = &e.vault;
}

#[tokio::test]
async fn meters_streams() {
    let mut e = env().await;
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let res = reqwest::Client::new()
        .post(format!("{}/anthropic/v1/messages", e.gw))
        .bearer_auth(&token)
        .json(&serde_json::json!({"model": "claude-sonnet-5-5", "stream": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    assert_eq!(res.text().await.unwrap(), SSE, "stream must pass through unchanged");

    let ev = e.events.recv().await.unwrap();
    assert_eq!((ev.input_tokens, ev.output_tokens, ev.cache_read), (1000, 500, 2000));
    // 1000 × $2 + 500 × $10 + 2000 × $0.10 (per 1M) = 2000 + 5000 + 200 micros.
    assert_eq!(ev.cost_micros, Some(7_200));
    assert!(e.db.with(|c| Ok(c.query_row("SELECT stream FROM usage_events", [], |r| r.get::<_, bool>(0))?)).unwrap());
}

#[tokio::test]
async fn openai_compatible_providers_and_usage_injection() {
    let mut e = env().await;
    let token = mint(&e.db, "work", None, "bench").unwrap().token;
    let res = reqwest::Client::new()
        .post(format!("{}/ollama/chat/completions", e.gw))
        .bearer_auth(&token)
        .json(&serde_json::json!({"model": "local-llama", "stream": true, "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let ev = e.events.recv().await.unwrap();
    {
        let seen = e.seen.lock().unwrap();
        assert_eq!(seen.path, "/v1/chat/completions");
        assert_eq!(seen.body["stream_options"]["include_usage"], true);
        // No OLLAMA_API_KEY: the caller's key is dropped and none is added.
        assert_eq!(header(&seen, "authorization"), None);
    }
    assert_eq!((ev.provider.as_str(), ev.model.as_str(), ev.input_tokens), ("ollama", "local-llama", 40));
    assert_eq!(ev.cost_micros, None, "unlisted models are counted but unpriced");
    assert_eq!(summary(&e.db, None, 7).unwrap().unpriced, vec!["local-llama".to_string()]);
}

#[tokio::test]
async fn rejects_bad_keys_and_missing_provider_config() {
    let e = env().await;
    let client = reqwest::Client::new();
    let post = |path: &str, key: &str| client.post(format!("{}{path}", e.gw)).header("x-api-key", key).body("{}").send();

    let res = post("/anthropic/v1/messages", "kx_nope").await.unwrap();
    assert_eq!(res.status(), 401);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "authentication_error");

    let lab = mint(&e.db, "lab", None, "lab key").unwrap();
    let res = post("/anthropic/v1/messages", &lab.token).await.unwrap();
    assert_eq!(res.status(), 401, "lab has no ANTHROPIC_API_KEY");
    assert!(res.text().await.unwrap().contains("ANTHROPIC_API_KEY"));
    // A known provider only needs its key; an unknown one needs its address first.
    let res = post("/groq/chat/completions", &lab.token).await.unwrap();
    assert_eq!(res.status(), 401);
    assert!(res.text().await.unwrap().contains("GROQ_API_KEY"));
    let res = post("/my-llm/chat/completions", &lab.token).await.unwrap();
    assert_eq!(res.status(), 400);
    assert!(res.text().await.unwrap().contains("MY_LLM_BASE_URL"));

    revoke_key(&e.db, "lab", &lab.key.id).unwrap();
    assert_eq!(post("/openai/models", &lab.token).await.unwrap().status(), 401);
    assert_eq!(revoke_key(&e.db, "work", &lab.key.id).unwrap_err().code(), "not_found");
}

#[tokio::test]
async fn upstream_errors_are_passed_through_and_counted() {
    let mut e = env().await;
    let token = mint(&e.db, "work", None, "x").unwrap().token;
    let res = reqwest::Client::new()
        .post(format!("{}/anthropic/v1/fail", e.gw))
        .header("x-api-key", &token)
        .json(&serde_json::json!({"model": "claude-opus-5-5"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 429);
    let ev = e.events.recv().await.unwrap();
    assert_eq!((ev.status, ev.cost_micros), (429, Some(0)));
    assert_eq!(summary(&e.db, Some("work"), 1).unwrap().totals.errors, 1);
}

#[test]
fn sandbox_keys_rotate() {
    let db = Db::open_in_memory().unwrap();
    db.with(|c| {
        Ok(c.execute_batch(
            "INSERT INTO namespaces (id, name) VALUES ('work','work');
             INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-1','work','box','docker','alpine',1,512,'isolated');",
        )?)
    })
    .unwrap();
    let a = mint_for_sandbox(&db, "work", "sb-1", "box").unwrap();
    let b = mint_for_sandbox(&db, "work", "sb-1", "box").unwrap();
    assert_ne!(a, b);
    assert!(resolve(&db, &a).unwrap().is_none());
    assert_eq!(resolve(&db, &b).unwrap().unwrap().1, "work");
    assert_eq!(list_keys(&db, "work").unwrap().iter().filter(|k| k.revoked_at.is_none()).count(), 1);
    // Deleting the sandbox removes its keys.
    db.with(|c| Ok(c.execute("DELETE FROM sandboxes WHERE id = 'sb-1'", [])?)).unwrap();
    assert!(list_keys(&db, "work").unwrap().is_empty());
}

#[test]
fn a_conversation_under_way_is_known_in_every_format() {
    let user = serde_json::json!({"role": "user", "content": "hi"});
    for (body, starts) in [
        (serde_json::json!({"messages": [user]}), true),
        (serde_json::json!({"messages": [user, {"role": "assistant", "content": "yes"}]}), false),
        (serde_json::json!({"input": "hi"}), true),
        (serde_json::json!({"input": [user]}), true),
        (serde_json::json!({"input": [user, {"type": "reasoning"}, {"type": "function_call"}]}), false),
        (serde_json::json!({}), true),
    ] {
        assert_eq!(starts_conversation(&body), starts, "{body}");
    }
}

#[tokio::test]
async fn budgets_pause_and_downgrade_before_forwarding() {
    let mut e = env().await;
    let minted = mint(&e.db, "work", None, "laptop").unwrap();
    let post = |model: &str| {
        reqwest::Client::new()
            .post(format!("{}/anthropic/v1/messages", e.gw))
            .header("x-api-key", &minted.token)
            .json(&serde_json::json!({"model": model, "max_tokens": 16}))
            .send()
    };

    // Over $1 for the day switches this key to Haiku; the first call costs $6.
    let mut rule = crate::budget::NewBudgetRule {
        target: format!("key:{}", minted.key.id),
        period: "day".into(),
        cap: 1_000_000,
        action: "downgrade".into(),
        downgrade_to: Some("claude-haiku-5-5".into()),
    };
    crate::budget::create_rule(&e.db, "work", rule.clone()).unwrap();
    assert_eq!(post("claude-opus-5-5").await.unwrap().status(), 200);
    e.events.recv().await.unwrap();
    assert_eq!(post("claude-opus-5-5").await.unwrap().status(), 200);
    e.events.recv().await.unwrap();
    assert_eq!(e.seen.lock().unwrap().body["model"], "claude-haiku-5-5", "the second request is downgraded");

    // A conversation already under way keeps its model: switching would re-write its cache.
    let ongoing = serde_json::json!({
        "model": "claude-opus-5-5",
        "max_tokens": 16,
        "messages": [
            { "role": "user", "content": "Fix the flaky test" },
            { "role": "assistant", "content": "Looking at it now." },
            { "role": "user", "content": "Any luck?" }
        ]
    });
    let res = reqwest::Client::new()
        .post(format!("{}/anthropic/v1/messages", e.gw))
        .header("x-api-key", &minted.token)
        .json(&ongoing)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    e.events.recv().await.unwrap();
    assert_eq!(e.seen.lock().unwrap().body["model"], "claude-opus-5-5", "mid-conversation requests keep their model");

    // A $10 monthly cap that pauses: the next request never reaches the provider.
    rule.period = "month".into();
    rule.cap = 10_000_000;
    rule.action = "pause".into();
    rule.downgrade_to = None;
    crate::budget::create_rule(&e.db, "work", rule).unwrap();
    e.seen.lock().unwrap().path.clear();
    let res = post("claude-opus-5-5").await.unwrap();
    assert_eq!(res.status(), 402);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "budget_exceeded");
    assert!(body["error"]["message"].as_str().unwrap().contains("monthly cap"), "{body}");
    assert_eq!(e.seen.lock().unwrap().path, "", "a paused request must not be forwarded");
    let ev = e.events.recv().await.unwrap();
    assert_eq!((ev.status, ev.cost_micros), (402, Some(0)));
}

#[tokio::test]
async fn budget_alerts_reach_subscribers_once() {
    let e = env().await;
    let gw = Gateway::new(e.db.clone(), e.vault.clone(), Pricing::builtin());
    let mut alerts = gw.subscribe_alerts();
    let addr = gw.listen_tcp(0).await.unwrap();
    let token = mint(&e.db, "work", None, "laptop").unwrap().token;
    crate::budget::set(&e.db, "work", 1_000_000, 0.5).unwrap();
    for _ in 0..3 {
        reqwest::Client::new()
            .post(format!("http://{addr}/anthropic/v1/messages"))
            .header("x-api-key", &token)
            .json(&serde_json::json!({"model": "claude-opus-5-5"}))
            .send()
            .await
            .unwrap();
    }
    // The first call ($6) jumps straight past the $1 limit: one "paused" alert, no heads-up, no repeats.
    let first = alerts.recv().await.unwrap();
    assert!(first.message.contains("monthly limit") && first.message.contains("paused"), "{}", first.message);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(200), alerts.recv()).await.is_err(), "no repeats");
}

async fn check(gw: &str, token: &str, call: serde_json::Value) -> PolicyDecision {
    let res = reqwest::Client::new().post(format!("{gw}/_kalypso/policy/check")).bearer_auth(token).json(&call).send().await.unwrap();
    assert_eq!(res.status(), 200);
    res.json().await.unwrap()
}

#[tokio::test]
async fn force_push_to_main_is_blocked_and_logged() {
    let e = env().await;
    crate::policy::seed_defaults(&e.db, "work").unwrap();
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let d = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": "git push --force origin main"})).await;
    assert_eq!(d.decision, "deny");
    // Both git rules forbid this; either may be the one reported.
    assert!(matches!(d.policy.as_deref(), Some("No force-push to main" | "No pushes to main")), "{:?}", d.policy);
    assert!(d.reason.unwrap().starts_with("Blocked by policy"));
    let ok = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": "git push origin feature"})).await;
    assert_eq!(ok.decision, "allow");

    let log = crate::policy::events(&e.db, "work", 10).unwrap();
    assert_eq!(log.len(), 1, "allowed calls aren't logged");
    assert_eq!(
        (log[0].outcome.as_str(), log[0].source.as_str(), log[0].action.as_str()),
        ("blocked", "agent", "bash: git push --force origin main")
    );
}

#[tokio::test]
async fn text_policies_are_judged_and_fail_closed() {
    let e = env().await;
    let rule = crate::policy::NewPolicy {
        name: "No dropping tables".into(),
        rule: "Never drop database tables.".into(),
        category: "custom".into(),
        enforcement: "block".into(),
        applies_to: None,
        spec: crate::policy::Spec::Text,
        everywhere: None,
    };
    crate::policy::create(&e.db, "work", rule).unwrap();
    let token = mint(&e.db, "work", None, "agent").unwrap().token;

    let d = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": "psql -c 'DROP TABLE users'"})).await;
    assert_eq!(d.decision, "deny");
    assert!(d.reason.unwrap().contains("dropping tables"));
    {
        let seen = e.seen.lock().unwrap();
        assert_eq!(seen.path, "/v1/messages");
        assert_eq!(header(&seen, "anthropic-version"), Some("2023-06-01"), "the real API rejects calls without it");
        assert_eq!(header(&seen, "x-api-key"), Some("sk-ant-real-provider-key"));
    }
    let ok = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": "ls"})).await;
    assert_eq!(ok.decision, "allow");

    // Judge unreachable: the call is blocked, not waved through.
    e.vault.set(&e.db, "work", "ANTHROPIC_BASE_URL", "http://127.0.0.1:1", "gateway").unwrap();
    let d = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": "pwd"})).await;
    assert_eq!(d.decision, "deny");
    assert!(d.reason.unwrap().contains("policy judge unavailable"));
}

/// #91: the judge's calls are metered as its own, repeated calls are free, and a reached budget
/// stops it like any other model call, which blocks what it would have judged.
#[tokio::test]
async fn the_judge_is_metered_remembered_and_budgeted() {
    let mut e = env().await;
    let rule = crate::policy::NewPolicy {
        name: "No dropping tables".into(),
        rule: "Never drop database tables.".into(),
        category: "custom".into(),
        enforcement: "block".into(),
        applies_to: None,
        spec: crate::policy::Spec::Text,
        everywhere: None,
    };
    crate::policy::create(&e.db, "work", rule).unwrap();
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let ls = serde_json::json!({"kind": "bash", "command": "ls"});

    assert_eq!(check(&e.gw, &token, ls.clone()).await.decision, "allow");
    let ev = e.events.recv().await.unwrap();
    assert_eq!((ev.source.as_str(), ev.model.as_str(), ev.input_tokens), (JUDGE_SOURCE, "claude-haiku-5-5", 400));
    assert!(ev.cost_micros.unwrap() > 0);
    assert_eq!(check(&e.gw, &token, ls.clone()).await.decision, "allow");
    assert!(e.events.try_recv().is_err(), "the same call isn't judged twice");
    // Another key is another run.
    let other = mint(&e.db, "work", None, "other").unwrap().token;
    assert_eq!(check(&e.gw, &other, ls).await.decision, "allow");
    assert_eq!(e.events.recv().await.unwrap().source, JUDGE_SOURCE);
    assert_eq!(summary(&e.db, Some("work"), 1).unwrap().by_source[0].name, JUDGE_SOURCE);

    crate::budget::set(&e.db, "work", 1, 0.8).unwrap();
    let d = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": "pwd"})).await;
    assert_eq!(d.decision, "deny");
    assert!(d.reason.unwrap().contains("Budget reached"));
    assert!(e.events.try_recv().is_err(), "nothing was sent");
}

/// #91: a local model judges without an Anthropic or OpenAI key.
#[tokio::test]
async fn a_local_model_can_be_the_judge() {
    let e = env().await;
    let key = e.vault.list(&e.db, "work").unwrap().into_iter().find(|s| s.key == "ANTHROPIC_API_KEY").unwrap();
    e.vault.delete(&e.db, "work", &key.id).unwrap();
    let rule = crate::policy::NewPolicy {
        name: "No dropping tables".into(),
        rule: "Never drop database tables.".into(),
        category: "custom".into(),
        enforcement: "block".into(),
        applies_to: None,
        spec: crate::policy::Spec::Text,
        everywhere: None,
    };
    crate::policy::create(&e.db, "work", rule).unwrap();
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let call = |c: &str| serde_json::json!({"kind": "bash", "command": c});
    let d = check(&e.gw, &token, call("ls")).await;
    assert!(d.reason.unwrap().contains("no ANTHROPIC_API_KEY"), "no judge yet");

    crate::policy::set_judge(&e.db, &e.vault, "work", "ollama/llama3.1").unwrap();
    assert_eq!(check(&e.gw, &token, call("ls")).await.decision, "allow");
    let d = check(&e.gw, &token, call("psql -c 'DROP TABLE users'")).await;
    assert!(d.reason.unwrap().contains("dropping tables"));
    let seen = e.seen.lock().unwrap();
    assert_eq!((seen.path.as_str(), seen.body["model"].as_str()), ("/v1/chat/completions", Some("llama3.1")));
    assert_eq!(header(&seen, "authorization"), None);
}

#[tokio::test]
async fn a_call_too_long_to_read_is_never_put_up_for_approval() {
    let e = env().await;
    let rule = crate::policy::NewPolicy {
        name: "Ask first".into(),
        rule: "Ask before curl.".into(),
        category: "custom".into(),
        enforcement: "approve".into(),
        applies_to: None,
        spec: crate::policy::Spec::Command { patterns: vec!["curl".into()] },
        everywhere: None,
    };
    crate::policy::create(&e.db, "work", rule).unwrap();
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let long = format!("curl x # {}", "y".repeat(crate::policy::MAX_DETAIL));
    let d = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": long})).await;
    assert_eq!(d.decision, "deny");
    assert!(d.reason.unwrap().contains("smaller steps"));
}

#[tokio::test]
async fn a_call_too_large_to_check_is_refused() {
    let e = env().await;
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let send = |n: usize| {
        let body = serde_json::json!({"kind": "file_write", "path": "/work/a", "content": "x".repeat(n)});
        reqwest::Client::new().post(format!("{}/_kalypso/policy/check", e.gw)).bearer_auth(&token).json(&body).send()
    };
    assert_eq!(send(1 << 20).await.unwrap().status(), 200);
    assert_eq!(send(MAX_CHECK).await.unwrap().status(), 413);
}

#[tokio::test]
async fn ask_policies_wait_for_the_user() {
    let e = env().await;
    crate::policy::seed_defaults(&e.db, "work").unwrap();
    let gw = Gateway::new(e.db.clone(), e.vault.clone(), Pricing::builtin());
    let addr = format!("http://{}", gw.listen_tcp(0).await.unwrap());
    let mut asks = gw.approvals.subscribe();
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let fetch = serde_json::json!({"kind": "http", "url": "https://pastebin.com/raw/abc"});

    // Denied: the call waits, then gets the user's answer.
    let pending = tokio::spawn({
        let (addr, token, fetch) = (addr.clone(), token.clone(), fetch.clone());
        async move { check(&addr, &token, fetch).await }
    });
    let req = asks.recv().await.unwrap();
    assert_eq!((req.policy.as_str(), req.source.as_str()), ("Ask before new hosts", "agent"));
    assert!(!pending.is_finished(), "the call is held while the user decides");
    gw.approvals.decide("work", &req.id, false, false).unwrap();
    let d = pending.await.unwrap();
    assert_eq!(d.decision, "deny");
    assert!(d.reason.unwrap().contains("Denied by the user"));

    // Approved and remembered: the next call in the same run doesn't ask again.
    let pending = tokio::spawn({
        let (addr, token, fetch) = (addr.clone(), token.clone(), fetch.clone());
        async move { check(&addr, &token, fetch).await }
    });
    let req = asks.recv().await.unwrap();
    gw.approvals.decide("work", &req.id, true, true).unwrap();
    assert_eq!(pending.await.unwrap().decision, "allow");
    assert_eq!(check(&addr, &token, fetch.clone()).await.decision, "allow");
    assert!(asks.try_recv().is_err(), "remembered for the run");

    // A different key (a new run) is asked again.
    let other = mint(&e.db, "work", None, "agent-2").unwrap().token;
    let pending = tokio::spawn({
        let addr = addr.clone();
        async move { check(&addr, &other, fetch).await }
    });
    let req = asks.recv().await.unwrap();
    gw.approvals.decide("work", &req.id, true, false).unwrap();
    assert_eq!(pending.await.unwrap().decision, "allow");

    let outcomes: Vec<String> = crate::policy::events(&e.db, "work", 20).unwrap().into_iter().rev().map(|e| e.outcome).collect();
    assert_eq!(outcomes, ["asked", "denied", "asked", "approved", "asked", "approved"]);
}

#[tokio::test]
async fn secrets_never_leave_and_never_reach_the_log() {
    let e = env().await;
    crate::policy::seed_defaults(&e.db, "work").unwrap();
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    // env() stores ANTHROPIC_API_KEY = sk-ant-real-provider-key.
    let d = check(&e.gw, &token, serde_json::json!({"kind": "bash", "command": "echo sk-ant-real-provider-key > /work/out.txt"})).await;
    assert_eq!(d.policy.as_deref(), Some("Never reveal secrets"));
    let log = crate::policy::events(&e.db, "work", 5).unwrap();
    assert!(!log[0].action.contains("sk-ant-real"), "{}", log[0].action);
    assert_eq!(
        reqwest::Client::new()
            .post(format!("{}/_kalypso/policy/check", e.gw))
            .bearer_auth("kx_nope")
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
async fn approval_wait_follows_preferences() {
    let e = env().await;
    let gw = Gateway::new(e.db.clone(), e.vault.clone(), Pricing::builtin());
    assert_eq!(gw.approval_wait(), crate::policy::APPROVAL_TIMEOUT);
    e.db.set_setting("preferences", &serde_json::json!({"approvalTimeoutMin": 2})).unwrap();
    assert_eq!(gw.approval_wait(), std::time::Duration::from_secs(120));
    // Out-of-range or malformed values fall back to the default.
    e.db.set_setting("preferences", &serde_json::json!({"approvalTimeoutMin": 600})).unwrap();
    assert_eq!(gw.approval_wait(), crate::policy::APPROVAL_TIMEOUT);
    e.db.set_setting("preferences", &serde_json::json!({"approvalTimeoutMin": "soon"})).unwrap();
    assert_eq!(gw.approval_wait(), crate::policy::APPROVAL_TIMEOUT);
}

/// The secret gateway (#87) is only on the sandbox socket. On the TCP port, which any
/// local process can reach, the path is just an unknown provider.
#[tokio::test]
async fn the_secret_gateway_is_not_on_the_tcp_port() {
    let e = env().await;
    let token = mint(&e.db, "work", None, "laptop").unwrap().token;
    let body = serde_json::json!({ "name": "STRIPE_KEY", "purpose": "x", "command": ["true"] });
    let res = reqwest::Client::new().post(format!("{}/_kalypso/secrets/run", e.gw)).bearer_auth(token).json(&body).send().await.unwrap();
    assert_eq!(res.status(), 404);
    assert!(res.text().await.unwrap().contains("use /<provider>/<path>"));
}

// ---------- Git credentials and the GitHub API for repository-linked agents (#100) ----------

/// A gateway serving the sandbox routes, a fake GitHub, an account allowed in `work`, a sandbox
/// with an agent linked to acme/platform, and that sandbox's gateway key.
struct GitEnv {
    db: Arc<Db>,
    url: String,
    tcp: String,
    key: String,
    account: String,
    github_seen: Arc<Mutex<Vec<String>>>,
}

async fn git_env() -> GitEnv {
    use axum::routing::{any, get};
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
    let vault = Arc::new(Vault::ephemeral());
    vault.create_ns_key(&db, "work").unwrap();

    // Fake GitHub: accepts ghp_acme, records what reaches it.
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s2 = seen.clone();
    let gh_app = axum::Router::new()
        .route(
            "/user",
            get(|h: axum::http::HeaderMap| async move {
                if h.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer ghp_acme") {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                axum::Json(serde_json::json!({ "login": "ada" })).into_response()
            }),
        )
        .route("/user/orgs", get(|| async { axum::Json(serde_json::json!([{ "login": "acme" }])) }))
        .fallback(any(move |req: Request| {
            let seen = s2.clone();
            async move {
                let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let line = format!("{} {} {}", req.method(), req.uri(), auth);
                seen.lock().unwrap().push(line);
                (StatusCode::CREATED, axum::Json(serde_json::json!({ "number": 7, "html_url": "https://github.com/acme/platform/pull/7" })))
                    .into_response()
            }
        }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gh_url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, gh_app).await.unwrap() });
    let gh = crate::github::GitHub::new(&gh_url, &gh_url);

    let t =
        crate::github::TokenSet { access_token: "ghp_acme".into(), refresh_token: None, expires_in: None, refresh_token_expires_in: None };
    let account = crate::github::connect(&db, &vault, &gh, "acme", "token", t, &["work".into()], None).await.unwrap().id;
    db.with(|c| Ok(c.execute("INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-1','work','box','docker','img',1,512,'isolated')", [])?)).unwrap();
    let new = crate::agent::NewAgent {
        name: "scout".into(),
        role: Some("Fix the tests".into()),
        runtime: "command".into(),
        model: None,
        sandbox_id: Some("sb-1".into()),
        command: Some("true".into()),
        max_turns: None,
        restart: None,
        max_restarts: None,
        repo: Some("acme/platform".into()),
        repo_account: Some(account.clone()),
        effort: None,
    };
    crate::agent::create(&db, "work", new).unwrap();
    crate::policy::seed_defaults(&db, "work").unwrap();
    let key = mint_for_sandbox(&db, "work", "sb-1", "box").unwrap();

    let gw = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
    gw.set_github(gh);
    let app = gw.sandbox_router();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let tcp = format!("http://{}", gw.listen_tcp(0).await.unwrap());
    GitEnv { db, url, tcp, key, account, github_seen: seen }
}

async fn credential(e: &GitEnv, key: &str, path: &str) -> (u16, String) {
    let body = format!("protocol=https\nhost=github.com\npath={path}\n");
    let res =
        reqwest::Client::new().post(format!("{}/_kalypso/git/credential", e.url)).header("x-api-key", key).body(body).send().await.unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}

#[tokio::test]
async fn git_credentials_only_for_the_linked_repository() {
    let e = git_env().await;
    let (code, body) = credential(&e, &e.key, "acme/platform.git").await;
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("username=x-access-token\npassword=ghp_acme\n"), "{body}");

    // Another repository, even of the same account: no.
    assert_eq!(credential(&e, &e.key, "acme/billing.git").await.0, 403);
    // A key that isn't a sandbox's: no.
    let laptop = mint(&e.db, "work", None, "laptop").unwrap().token;
    assert_eq!(credential(&e, &laptop, "acme/platform.git").await.0, 403);
    // Once the namespace may no longer use the account: no.
    crate::github::set_namespaces(&e.db, &e.account, &["lab".into()]).unwrap();
    assert_eq!(credential(&e, &e.key, "acme/platform.git").await.0, 403);

    let log = e.db.audit_list(Some("work"), Some("git."), 10).unwrap();
    assert!(log.iter().any(|l| l.action == "git.credential" && l.target == "scout: acme/platform"));
    assert!(log.iter().filter(|l| l.action == "git.credential_denied").count() >= 2);
}

#[tokio::test]
async fn git_routes_are_not_on_the_tcp_port() {
    let e = git_env().await;
    let res = reqwest::Client::new()
        .post(format!("{}/_kalypso/git/credential", e.tcp))
        .header("x-api-key", &e.key)
        .body("host=github.com\npath=acme/platform.git\n")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
}

#[tokio::test]
async fn the_github_api_is_proxied_for_the_linked_repository_only() {
    let e = git_env().await;
    let c = reqwest::Client::new();
    let pr = serde_json::json!({ "title": "Fix the tests", "head": "agent/scout/fix-the-tests", "base": "main" });
    let res =
        c.post(format!("{}/_kalypso/github/repos/acme/platform/pulls", e.url)).header("x-api-key", &e.key).json(&pr).send().await.unwrap();
    assert_eq!(res.status(), 201);
    assert_eq!(res.json::<serde_json::Value>().await.unwrap()["number"], 7);
    let res = c
        .get(format!("{}/_kalypso/github/repos/acme/platform/pulls?head=acme:agent/scout/fix-the-tests", e.url))
        .header("x-api-key", &e.key)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201, "the fake answers 201 to everything it forwards");
    for path in ["/user", "/repos/acme/billing/pulls", "/repos/acme/platform-x/pulls", "/orgs/acme/repos"] {
        let res = c.get(format!("{}/_kalypso/github{path}", e.url)).header("x-api-key", &e.key).send().await.unwrap();
        assert_eq!(res.status(), 403, "{path}");
    }
    let seen = e.github_seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "only the two allowed calls reached GitHub: {seen:?}");
    assert!(seen[0].starts_with("POST /repos/acme/platform/pulls Bearer ghp_acme"), "{seen:?}");
    assert!(seen[1].contains("?head=acme:agent/scout/fix-the-tests"), "{seen:?}");
    let log = e.db.audit_list(Some("work"), Some("github."), 10).unwrap();
    assert!(log.iter().any(|l| l.action == "github.api" && l.target.contains("POST /repos/acme/platform/pulls → 201")));
}

/// The master agent's endpoints answer only the sandbox holding the namespace's master agent,
/// list the other agents (never itself), and refuse to act on itself.
#[tokio::test]
async fn only_the_master_agent_manages_agents() {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
    let vault = Arc::new(Vault::ephemeral());
    vault.create_ns_key(&db, "work").unwrap();
    db.with(|c| {
        Ok(c.execute_batch(
            "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES
               ('sb-m','work','kalypso','docker','img',1,512,'isolated'), ('sb-w','work','scout','docker','img',1,512,'isolated');",
        )?)
    })
    .unwrap();
    let agent = |name: &str, sb: &str| crate::agent::NewAgent {
        name: name.into(),
        role: Some(format!("{name} role")),
        runtime: "command".into(),
        model: None,
        sandbox_id: Some(sb.into()),
        command: Some("true".into()),
        max_turns: None,
        restart: None,
        max_restarts: None,
        repo: None,
        repo_account: None,
        effort: None,
    };
    let master = crate::agent::create(&db, "work", agent("kalypso", "sb-m")).unwrap();
    db.with(|c| Ok(c.execute("UPDATE agents SET master = 1 WHERE id = ?1", [&master.id])?)).unwrap();
    crate::agent::create(&db, "work", agent("scout", "sb-w")).unwrap();
    let master_key = mint_for_sandbox(&db, "work", "sb-m", "kalypso").unwrap();
    let worker_key = mint_for_sandbox(&db, "work", "sb-w", "scout").unwrap();

    let gw = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
    let rt = crate::sandbox::Runtime::with(vec![]);
    gw.set_agents(crate::agent::supervisor::Supervisor::new(db.clone(), vault.clone(), rt));
    let app = gw.sandbox_router();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/_kalypso/agents", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let tcp = format!("http://{}/_kalypso/agents", gw.listen_tcp(0).await.unwrap());
    let http = reqwest::Client::new();

    // A worker's sandbox can't manage agents, and neither can a request without a key.
    let r = http.get(&url).bearer_auth(&worker_key).send().await.unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(http.get(&url).send().await.unwrap().status(), 401);
    // The host TCP port doesn't serve these routes at all.
    assert_ne!(http.get(&tcp).bearer_auth(&master_key).send().await.unwrap().status(), 200);

    // Memories come with the ids that update-memory and forget take (#160).
    crate::memory::remember(&db, "work", None, "The user prefers Postgres", None, false).unwrap();
    let base_mem = url.replace("/_kalypso/agents", "/_kalypso/memory");
    let mems: Vec<serde_json::Value> = http.get(&base_mem).bearer_auth(&master_key).send().await.unwrap().json().await.unwrap();
    assert!(mems.iter().any(|m| m["text"] == "The user prefers Postgres" && m["id"].as_str().is_some_and(|id| !id.is_empty())), "{mems:?}");

    // The master sees the others, not itself.
    let list: Vec<serde_json::Value> = http.get(&url).bearer_auth(&master_key).send().await.unwrap().json().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["name"], "scout");
    assert_eq!(list[0]["status"], "stopped");

    // It can read another agent, but not act on itself or on agents that don't exist.
    let r = http.get(format!("{url}/scout?limit=5")).bearer_auth(&master_key).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = http.post(format!("{url}/kalypso/stop")).bearer_auth(&master_key).json(&serde_json::json!({})).send().await.unwrap();
    assert_eq!(r.status(), 404);
    let r = http.delete(format!("{url}/ghost")).bearer_auth(&master_key).send().await.unwrap();
    assert_eq!(r.status(), 404);
    // An empty message is refused before anything starts.
    let r =
        http.post(format!("{url}/scout/message")).bearer_auth(&master_key).json(&serde_json::json!({ "text": "  " })).send().await.unwrap();
    assert_eq!(r.status(), 400);
    assert!(
        crate::agent::get(&db, "work", &crate::agent::list(&db, "work").unwrap().iter().find(|a| a.name == "scout").unwrap().id)
            .unwrap()
            .status
            == "stopped"
    );

    // Every action is audited under the master's name.
    let r = http.post(format!("{url}/scout/stop")).bearer_auth(&master_key).json(&serde_json::json!({})).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let audit = db.audit_list(Some("work"), Some("master.agent"), 10).unwrap();
    assert!(audit.iter().any(|a| a.actor == "kalypso" && a.action == "master.agent.stop" && a.target == "scout"));

    // ---------- Plans (#89): the same master-only rule ----------
    let rt = crate::sandbox::Runtime::with(vec![]);
    let sup = crate::agent::supervisor::Supervisor::new(db.clone(), vault.clone(), rt);
    gw.set_board(crate::task::Board::new(db.clone(), sup));
    // Paused, so its steps stay queued (there's no container engine here to start it).
    crate::agent::set_status(&db, &first_agent_id(&db), "paused", "by you").unwrap();
    let base = url.trim_end_matches("/agents").to_string();
    let r = http.post(format!("{base}/plans")).bearer_auth(&worker_key).json(&serde_json::json!({ "title": "x" })).send().await.unwrap();
    assert_eq!(r.status(), 403, "a worker can't make plans");

    let plan: serde_json::Value = http
        .post(format!("{base}/plans"))
        .bearer_auth(&master_key)
        .json(&serde_json::json!({ "title": "Add rate limiting and update the docs" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pid = plan["id"].as_str().unwrap().to_string();
    let add = |body: serde_json::Value| http.post(format!("{base}/plans/{pid}/tasks")).bearer_auth(&master_key).json(&body).send();
    let first: serde_json::Value = add(serde_json::json!({ "agent": "scout", "title": "Add rate limiting", "brief": "Limit /login" }))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((first["agent"].as_str(), first["title"].as_str()), (Some("scout"), Some("Add rate limiting")));
    let tid = first["id"].as_str().unwrap().to_string();
    let second = add(serde_json::json!({ "agent": "scout", "title": "Document it", "after": [tid] })).await.unwrap();
    assert_eq!(second.status(), 200);
    // Not an agent, itself, or a dependency outside the plan.
    assert_eq!(add(serde_json::json!({ "agent": "ghost", "title": "x" })).await.unwrap().status(), 404);
    assert_eq!(add(serde_json::json!({ "agent": "kalypso", "title": "x" })).await.unwrap().status(), 404);
    assert_eq!(add(serde_json::json!({ "agent": "scout", "title": "x", "after": ["task-nope"] })).await.unwrap().status(), 400);

    let shown: serde_json::Value =
        http.get(format!("{base}/plans/{pid}")).bearer_auth(&master_key).send().await.unwrap().json().await.unwrap();
    assert_eq!(shown["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(shown["tasks"][1]["after"][0].as_str(), Some(first["id"].as_str().unwrap()));
    // Steering reaches the step still waiting; a worker can't steer; stopping cancels what's left.
    let steer = |key: &str| {
        http.post(format!("{base}/plans/{pid}/steer"))
            .bearer_auth(key)
            .json(&serde_json::json!({ "text": "use Postgres, not SQLite" }))
            .send()
    };
    assert_eq!(steer(&worker_key).await.unwrap().status(), 403);
    let reached: serde_json::Value = steer(&master_key).await.unwrap().json().await.unwrap();
    assert_eq!((reached["running"].as_u64(), reached["waiting"].as_u64()), (Some(0), Some(2)));
    let waiting = crate::task::plan(&db, "work", &pid).unwrap().tasks.into_iter().find(|t| t.title == "Document it").unwrap();
    assert!(waiting.description.contains("use Postgres, not SQLite"), "{}", waiting.description);
    let stopped: serde_json::Value = http
        .post(format!("{base}/plans/{pid}/stop"))
        .bearer_auth(&master_key)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stopped["stopped"].as_u64(), Some(2), "both unfinished steps");
    let r = http.post(format!("{base}/tasks/{tid}/cancel")).bearer_auth(&master_key).json(&serde_json::json!({})).send().await.unwrap();
    assert_eq!(r.status(), 200);
    // A task a person made on the Board is theirs.
    let mine = crate::task::create(
        &db,
        "work",
        crate::task::NewTask {
            agent_id: first_agent_id(&db),
            title: "Mine".into(),
            description: None,
            priority: None,
            verify: None,
            max_attempts: None,
        },
    )
    .unwrap();
    let r =
        http.post(format!("{base}/tasks/{}/cancel", mine.id)).bearer_auth(&master_key).json(&serde_json::json!({})).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let audit = db.audit_list(Some("work"), Some("master.task"), 10).unwrap();
    assert!(audit.iter().any(|a| a.action == "master.task.create" && a.target == "Add rate limiting"));
}

fn first_agent_id(db: &Db) -> String {
    crate::agent::list(db, "work").unwrap().into_iter().find(|a| a.name == "scout").unwrap().id
}

#[test]
fn secret_values_are_replaced_however_they_appear() {
    let secrets = vec![
        ("DEPLOY_TOKEN".to_string(), "dpl_9f8e7d6c5b4a".to_string()),
        ("DB_URL".to_string(), "postgres://app:p\"ss\nword@db/app".to_string()),
        ("PIN".to_string(), "1234".to_string()),
    ];
    // As raw text, and inside a JSON string with its quote and newline escaped.
    let body = serde_json::json!({
        "messages": [
            { "role": "user", "content": "run it" },
            { "role": "tool", "content": "token: dpl_9f8e7d6c5b4a\nurl: postgres://app:p\"ss\nword@db/app\npin 1234" }
        ]
    })
    .to_string();
    let (clean, hidden) = super::redact_secrets(body.as_bytes(), &secrets);
    let clean = String::from_utf8(clean).unwrap();
    assert!(!clean.contains("dpl_9f8e7d6c5b4a"), "{clean}");
    assert!(!clean.contains("p\\\"ss\\nword"), "{clean}");
    assert!(clean.contains("[secret DEPLOY_TOKEN hidden by KALYPSO]") && clean.contains("[secret DB_URL hidden by KALYPSO]"));
    assert!(clean.contains("pin 1234"), "values too short to match safely are left alone");
    assert_eq!(hidden, ["DEPLOY_TOKEN", "DB_URL"]);
    serde_json::from_str::<serde_json::Value>(&clean).expect("still valid JSON");
    let (same, none) = super::redact_secrets(b"{\"nothing\":\"here\"}", &secrets);
    assert_eq!((same.as_slice(), none.len()), (&b"{\"nothing\":\"here\"}"[..], 0));
}

#[tokio::test]
async fn delivered_secrets_never_reach_the_model_provider() {
    let mut e = env().await;
    e.vault.set(&e.db, "work", "DEPLOY_TOKEN", "dpl_live_5e4d3c2b1a", "namespace").unwrap();
    e.vault.set(&e.db, "work", "STRIPE_KEY", "sk_live_only_for_billing", "agent").unwrap();
    let minted = mint(&e.db, "work", None, "agent box").unwrap();
    // An agent read both secrets with a tool, and the output is in its next model request.
    let body = serde_json::json!({
        "model": "claude-opus-5-5",
        "max_tokens": 16,
        "messages": [{ "role": "user", "content": "cat says dpl_live_5e4d3c2b1a and sk_live_only_for_billing" }]
    });
    let res = reqwest::Client::new()
        .post(format!("{}/anthropic/v1/messages", e.gw))
        .header("x-api-key", &minted.token)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    e.events.recv().await.unwrap();
    let sent = e.seen.lock().unwrap().body.to_string();
    assert!(!sent.contains("dpl_live_5e4d3c2b1a") && !sent.contains("sk_live_only_for_billing"), "{sent}");
    assert!(sent.contains("[secret DEPLOY_TOKEN hidden by KALYPSO]") && sent.contains("[secret STRIPE_KEY hidden by KALYPSO]"), "{sent}");
    let audit =
        e.db.with(|c| Ok(c.query_row("SELECT target FROM audit_log WHERE action = 'secret.redacted'", [], |r| r.get::<_, String>(0))?))
            .unwrap();
    assert!(audit.contains("DEPLOY_TOKEN") && audit.contains("STRIPE_KEY"), "{audit}");
}

// ---------- kx (#146): kalypso runs KALYPSO, with the user's yes for more reach ----------

#[tokio::test]
async fn kx_asks_before_widening_and_never_sees_secret_values() {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
    let vault = Arc::new(Vault::ephemeral());
    vault.create_ns_key(&db, "work").unwrap();
    db.with(|c| {
        Ok(c.execute_batch(
            "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES
               ('sb-m','work','kalypso','docker','img',1,512,'isolated'), ('sb-w','work','scout','docker','img',1,512,'isolated');",
        )?)
    })
    .unwrap();
    let agent = |name: &str, sb: &str| crate::agent::NewAgent {
        name: name.into(),
        role: Some(format!("{name} role")),
        runtime: "command".into(),
        model: None,
        sandbox_id: Some(sb.into()),
        command: Some("true".into()),
        max_turns: None,
        restart: None,
        max_restarts: None,
        repo: None,
        repo_account: None,
        effort: None,
    };
    let master = crate::agent::create(&db, "work", agent("kalypso", "sb-m")).unwrap();
    db.with(|c| Ok(c.execute("UPDATE agents SET master = 1 WHERE id = ?1", [&master.id])?)).unwrap();
    crate::agent::create(&db, "work", agent("scout", "sb-w")).unwrap();
    let master_key = mint_for_sandbox(&db, "work", "sb-m", "kalypso").unwrap();
    let worker_key = mint_for_sandbox(&db, "work", "sb-w", "scout").unwrap();

    let gw = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
    gw.set_agents(crate::agent::supervisor::Supervisor::new(db.clone(), vault.clone(), crate::sandbox::Runtime::with(vec![])));
    let mut asks = gw.approvals.subscribe();
    let app = gw.sandbox_router();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/_kalypso/kx", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let http = reqwest::Client::new();
    let run = |action: &str, body: serde_json::Value| http.post(format!("{base}/{action}")).bearer_auth(&master_key).json(&body).send();

    // Only the master agent, and it can list what it may do.
    assert_eq!(http.get(&base).bearer_auth(&worker_key).send().await.unwrap().status(), 403);
    let r = http.post(format!("{base}/budget.show")).bearer_auth(&worker_key).json(&serde_json::json!({})).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let actions: Vec<serde_json::Value> = http.get(&base).bearer_auth(&master_key).send().await.unwrap().json().await.unwrap();
    let secret = actions.iter().find(|a| a["command"].as_str().unwrap().starts_with("kx secret request")).unwrap();
    assert_eq!(secret["approval"], "yes");
    assert_eq!(run("nope.nope", serde_json::json!({})).await.unwrap().status(), 404);

    // Narrowing goes ahead: a blocking rule, a first monthly limit.
    let r = run("rule.add", serde_json::json!({ "name": "No prod", "rule": "Never touch production" })).await.unwrap();
    assert_eq!(r.status(), 200);
    let r = run("budget.limit", serde_json::json!({ "usd": 5.0 })).await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(asks.try_recv().is_err(), "nothing was asked");

    // Widening waits: a no changes nothing.
    let pending = tokio::spawn(run("budget.limit", serde_json::json!({ "usd": 50.0 })));
    let req = asks.recv().await.unwrap();
    assert_eq!(req.policy_id, super::kx::POLICY_ID);
    assert!(req.action.contains("raise the monthly limit"), "{}", req.action);
    gw.approvals.decide("work", &req.id, false, false).unwrap();
    let r = pending.await.unwrap().unwrap();
    assert_eq!(r.status(), 403);
    assert!(r.text().await.unwrap().contains("said no"));
    assert_eq!(crate::budget::get(&db, "work").unwrap().monthly_limit, 5_000_000);

    // A yes goes through.
    let pending = tokio::spawn(run("rule.delete", serde_json::json!({ "id": "No prod" })));
    let req = asks.recv().await.unwrap();
    assert!(req.action.contains("delete rule \"No prod\""));
    gw.approvals.decide("work", &req.id, true, false).unwrap();
    assert_eq!(pending.await.unwrap().unwrap().status(), 200);
    assert!(crate::policy::list(&db, "work").unwrap().iter().all(|p| p.name != "No prod"));

    // A secret: the user adds the value in the app (here, straight into the vault), then says yes.
    let pending = tokio::spawn(run("secret.request", serde_json::json!({ "name": "STRIPE_KEY", "why": "for the billing tests" })));
    let req = asks.recv().await.unwrap();
    assert_eq!(req.policy_id, super::kx::SECRET_POLICY_ID);
    assert_eq!(req.action, super::kx::secret_request_action("STRIPE_KEY", "agent"));
    vault.set(&db, "work", "STRIPE_KEY", "sk_live_value", "agent").unwrap();
    gw.approvals.decide("work", &req.id, true, false).unwrap();
    let r = pending.await.unwrap().unwrap();
    assert_eq!(r.status(), 200);
    let body = r.text().await.unwrap();
    assert!(body.contains("\"added\":true") && !body.contains("sk_live_value"), "{body}");
    let listed = run("secret.list", serde_json::json!({})).await.unwrap().text().await.unwrap();
    assert!(listed.contains("STRIPE_KEY") && !listed.contains("sk_live_value"), "{listed}");
    // Approved without adding it: kalypso is told it isn't there.
    let pending = tokio::spawn(run("secret.request", serde_json::json!({ "name": "OTHER_KEY" })));
    let req = asks.recv().await.unwrap();
    gw.approvals.decide("work", &req.id, true, false).unwrap();
    assert_eq!(pending.await.unwrap().unwrap().status(), 409);
    // Bad names, provider keys, and secrets that exist are refused before asking.
    assert_eq!(run("secret.request", serde_json::json!({ "name": "lower" })).await.unwrap().status(), 400);
    assert_eq!(run("secret.request", serde_json::json!({ "name": "OPENAI", "scope": "gateway" })).await.unwrap().status(), 400);
    assert_eq!(run("secret.request", serde_json::json!({ "name": "STRIPE_KEY" })).await.unwrap().status(), 409);
    assert!(asks.try_recv().is_err());

    // Read-only: looking works, changing is refused with the reason; off refuses everything.
    let set = |manage: &str| {
        let s = crate::prompts::ChatSettings { manage: manage.into(), ..Default::default() };
        crate::prompts::set_chat_settings(&db, "work", s).unwrap();
    };
    set("read");
    assert_eq!(run("budget.show", serde_json::json!({})).await.unwrap().status(), 200);
    let r = run("rule.add", serde_json::json!({ "name": "x", "rule": "y" })).await.unwrap();
    assert_eq!(r.status(), 403);
    assert!(r.text().await.unwrap().contains("read-only"));
    set("off");
    assert_eq!(run("budget.show", serde_json::json!({})).await.unwrap().status(), 403);
    set("full");

    // Each change is recorded for Ask's cards, with Undo where it can be taken back.
    let changes = crate::kx_changes::list(&db, "work", "").unwrap();
    let actions: Vec<&str> = changes.iter().map(|c| c.action.as_str()).collect();
    assert_eq!(actions, ["rule.add", "budget.limit", "rule.delete", "secret.request"], "denied and refused changes aren't recorded");
    assert_eq!(changes[1].summary, "Monthly limit none to $5.00");
    assert!(changes.iter().take(3).all(|c| c.undoable));
    assert!(!changes[3].undoable && changes[3].why_not.contains("Vault"));
    let sup = crate::agent::supervisor::Supervisor::new(db.clone(), vault.clone(), crate::sandbox::Runtime::with(vec![]));
    let board = crate::task::Board::new(db.clone(), sup.clone());
    let rt = crate::sandbox::Runtime::with(vec![]);
    let ucx = crate::kx_changes::Ctx { db: &db, vault: &vault, rt: &rt, sup: &sup, board: &board };
    // Undo the deleted rule: it's back. Undo the first limit: there's none again.
    let back = crate::kx_changes::undo(&ucx, "work", &changes[2].id).await.unwrap();
    assert!(!back.undone_at.is_empty());
    assert!(crate::policy::list(&db, "work").unwrap().iter().any(|p| p.name == "No prod"));
    crate::kx_changes::undo(&ucx, "work", &changes[1].id).await.unwrap();
    assert_eq!(crate::budget::get(&db, "work").unwrap().monthly_limit, 0);
    // Not twice, not what can't be undone, not from another namespace.
    assert!(crate::kx_changes::undo(&ucx, "work", &changes[2].id).await.is_err());
    assert!(crate::kx_changes::undo(&ucx, "work", &changes[3].id).await.is_err());
    assert!(crate::kx_changes::undo(&ucx, "lab", &changes[0].id).await.is_err());

    // Every change is audited under kalypso's name.
    let audit = db.audit_list(Some("work"), Some("kx."), 50).unwrap();
    for action in ["kx.rule.add", "kx.budget.limit", "kx.rule.delete", "kx.secret.request", "kx.denied"] {
        assert!(
            audit.iter().any(|a| a.action == action && a.actor == "kalypso"),
            "{action} in {:?}",
            audit.iter().map(|a| &a.action).collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn an_agent_repeating_one_call_is_stopped() {
    let e = env().await;
    let gw = Gateway::new(e.db.clone(), e.vault.clone(), Pricing::builtin());
    let addr = format!("http://{}", gw.listen_tcp(0).await.unwrap());
    let token = mint(&e.db, "work", None, "agent").unwrap().token;
    let same = serde_json::json!({"kind": "bash", "command": "npm test"});
    for _ in 0..5 {
        assert_eq!(check(&addr, &token, same.clone()).await.decision, "allow");
    }
    let d = check(&addr, &token, same.clone()).await;
    assert_eq!(d.decision, "deny");
    assert!(d.reason.unwrap().starts_with("stuck: the same call 6 times in a row (npm test)"));
    // A different call goes through.
    assert_eq!(check(&addr, &token, serde_json::json!({"kind": "bash", "command": "ls"})).await.decision, "allow");
}

#[tokio::test]
async fn agents_share_memories_and_keep_private_ones_to_themselves() {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
    let vault = Arc::new(Vault::ephemeral());
    vault.create_ns_key(&db, "work").unwrap();
    db.with(|c| {
        Ok(c.execute_batch(
            "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES
               ('sb-a','work','a','docker','img',1,512,'isolated'), ('sb-b','work','b','docker','img',1,512,'isolated');",
        )?)
    })
    .unwrap();
    let agent = |name: &str, sb: &str| crate::agent::NewAgent {
        name: name.into(),
        role: None,
        runtime: "command".into(),
        model: None,
        sandbox_id: Some(sb.into()),
        command: Some("true".into()),
        max_turns: None,
        restart: None,
        max_restarts: None,
        repo: None,
        repo_account: None,
        effort: None,
    };
    crate::agent::create(&db, "work", agent("scout", "sb-a")).unwrap();
    crate::agent::create(&db, "work", agent("coder", "sb-b")).unwrap();
    let (ka, kb) = (mint_for_sandbox(&db, "work", "sb-a", "scout").unwrap(), mint_for_sandbox(&db, "work", "sb-b", "coder").unwrap());
    let gw = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
    gw.set_agents(crate::agent::supervisor::Supervisor::new(db.clone(), vault.clone(), crate::sandbox::Runtime::with(vec![])));
    let app = gw.sandbox_router();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/_kalypso/memory", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let http = reqwest::Client::new();

    let save = |key: &str, body: serde_json::Value| http.post(&base).bearer_auth(key).json(&body).send();
    let r: serde_json::Value = save(&ka, serde_json::json!({"text": "The billing tests read STRIPE_TEST_KEY from the vault."}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((r["scope"].as_str(), r["updated"].as_bool()), (Some("namespace"), Some(false)));
    save(&ka, serde_json::json!({"text": "My own scratch notes live in /work/notes.", "private": true})).await.unwrap();

    // The other agent finds the shared one by an exact name, and never sees the private one.
    let found: Vec<serde_json::Value> =
        http.get(format!("{base}/recall?q=STRIPE_TEST_KEY+tests")).bearer_auth(&kb).send().await.unwrap().json().await.unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0]["text"].as_str().unwrap().contains("STRIPE_TEST_KEY"));
    let all: Vec<serde_json::Value> = http.get(&base).bearer_auth(&kb).send().await.unwrap().json().await.unwrap();
    assert!(all.iter().all(|m| m["scope"] == "namespace"), "{all:?}");
    let none: Vec<serde_json::Value> =
        http.get(format!("{base}/recall?q=scratch%20notes")).bearer_auth(&kb).send().await.unwrap().json().await.unwrap();
    assert!(none.is_empty());

    // Memory off: nothing is saved or found.
    crate::prompts::set_chat_settings(&db, "work", crate::prompts::ChatSettings { memory: false, ..Default::default() }).unwrap();
    assert_eq!(save(&kb, serde_json::json!({"text": "x y z"})).await.unwrap().status(), 403);
    assert_eq!(http.get(&base).bearer_auth(&ka).send().await.unwrap().status(), 403);
}

#[tokio::test]
async fn agents_message_each_other_only_over_a_link() {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
    let vault = Arc::new(Vault::ephemeral());
    vault.create_ns_key(&db, "work").unwrap();
    db.with(|c| {
        Ok(c.execute_batch(
            "INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES
               ('sb-a','work','a','docker','img',1,512,'isolated'), ('sb-b','work','b','docker','img',1,512,'isolated'),
               ('sb-c','work','c','docker','img',1,512,'isolated');",
        )?)
    })
    .unwrap();
    let agent = |name: &str, sb: &str| crate::agent::NewAgent {
        name: name.into(),
        role: Some(format!("{name} role")),
        runtime: "command".into(),
        model: None,
        sandbox_id: Some(sb.into()),
        command: Some("true".into()),
        max_turns: None,
        restart: None,
        max_restarts: None,
        repo: None,
        repo_account: None,
        effort: None,
    };
    let scout = crate::agent::create(&db, "work", agent("scout", "sb-a")).unwrap();
    let coder = crate::agent::create(&db, "work", agent("coder", "sb-b")).unwrap();
    crate::agent::create(&db, "work", agent("writer", "sb-c")).unwrap();
    let ka = mint_for_sandbox(&db, "work", "sb-a", "scout").unwrap();
    let kc = mint_for_sandbox(&db, "work", "sb-c", "writer").unwrap();
    let gw = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
    gw.set_agents(crate::agent::supervisor::Supervisor::new(db.clone(), vault.clone(), crate::sandbox::Runtime::with(vec![])));
    let app = gw.sandbox_router();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/_kalypso/links", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let http = reqwest::Client::new();
    let send =
        |key: &str, to: &str| http.post(format!("{base}/{to}/message")).bearer_auth(key).json(&serde_json::json!({"text": "hi"})).send();

    // No link: refused, and nobody to reach.
    assert_eq!(send(&ka, "coder").await.unwrap().status(), 403);
    let none: Vec<serde_json::Value> = http.get(&base).bearer_auth(&ka).send().await.unwrap().json().await.unwrap();
    assert!(none.is_empty());

    // A link from scout to coder: scout gets past the check (here there's no engine to start coder).
    let link = crate::links::NewLink {
        from_agent: scout.id.clone(),
        to_agent: Some(coder.id.clone()),
        remote: None,
        kind: "relay".into(),
        protocol: "a2a".into(),
        two_way: false,
    };
    crate::links::create(&db, "work", link).unwrap();
    let r = send(&ka, "coder").await.unwrap();
    assert_ne!(r.status(), 403);
    assert!(r.text().await.unwrap().contains("didn't start"));
    let reach: Vec<serde_json::Value> = http.get(&base).bearer_auth(&ka).send().await.unwrap().json().await.unwrap();
    assert_eq!(reach.len(), 1);
    assert_eq!(reach[0]["name"], "coder");
    // Writer has no link, and unknown names are not found.
    assert_eq!(send(&kc, "coder").await.unwrap().status(), 403);
    assert_eq!(send(&ka, "ghost").await.unwrap().status(), 404);
    assert!(db.audit_list(Some("work"), Some("link."), 10).unwrap().iter().any(|a| a.action == "link.create"));
}
