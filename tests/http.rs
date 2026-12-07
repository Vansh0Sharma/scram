use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use reqwest::{Client, RequestBuilder};
use scram::{
    database::Database,
    proxy::{config::Routes, router},
    state::{Mode, Settings},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::Notify, time::timeout};

const CHAT: &str = "/v1/chat/completions";
const MSG: &str = "/v1/messages";
const CHAT_REPLY: &str = r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"other","arguments":"{}"}},{"function":{"name":"lookup","arguments":"{ \"x\": 1 }"}}]}}],"usage":{"prompt_tokens":10,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":5}}}"#;
const MSG_REPLY: &str = r#"{"content":[{"type":"tool_use","name":"lookup","input":{"x":1}}],"usage":{"input_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":2,"output_tokens":2}}"#;
const TEXT: &str = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
struct Reply {
    status: StatusCode,
    body: String,
    gate: Option<Arc<Notify>>,
}
#[derive(Default)]
struct Fake {
    streams: Mutex<VecDeque<axum::body::Body>>,
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<(Uri, HeaderMap, Bytes)>>,
    received: Notify,
}
impl Fake {
    fn queue(&self, body: &str) {
        self.reply(StatusCode::OK, body, None);
    }
    fn reply(&self, status: StatusCode, body: &str, gate: Option<Arc<Notify>>) {
        self.replies.lock().unwrap().push_back(Reply {
            status,
            body: body.into(),
            gate,
        });
    }
    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}
async fn upstream(State(fake): State<Arc<Fake>>, uri: Uri, h: HeaderMap, b: Bytes) -> Response {
    fake.seen.lock().unwrap().push((uri, h, b));
    if let Some(body) = fake.streams.lock().unwrap().pop_front() {
        return (
            [
                ("content-type", "text/event-stream; charset=utf-8"),
                ("x-request-id", "sse-fixture"),
            ],
            body,
        )
            .into_response();
    }
    let reply = fake.replies.lock().unwrap().pop_front();
    fake.received.notify_one();
    let Some(reply) = reply else {
        return StatusCode::IM_A_TEAPOT.into_response();
    };
    if let Some(gate) = reply.gate {
        gate.notified().await;
    }
    (
        reply.status,
        [
            ("content-type", "application/json"),
            ("x-request-id", "fixture-id"),
            ("retry-after", "7"),
            ("location", "/unexpected"),
        ],
        reply.body,
    )
        .into_response()
}
async fn listen(app: Router) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn launch_cli(
    config: &std::path::Path,
    path: &std::path::Path,
    args: &[&str],
) -> (Process, String) {
    let mut child = Process(
        Command::new(env!("CARGO_BIN_EXE_scram"))
            .args(["serve", "--port", "0", "--routes"])
            .arg(config)
            .arg("--db")
            .arg(path)
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (
        child,
        line.trim()
            .strip_prefix("listening on ")
            .unwrap()
            .to_owned(),
    )
}
struct Fixture {
    _dir: tempfile::TempDir,
    _server: Option<Process>,
    path: PathBuf,
    url: String,
    chat: Arc<Fake>,
    messages: Arc<Fake>,
    client: Client,
}
impl Fixture {
    async fn new(mode: Mode, duration: Duration, cli: bool) -> Self {
        Self::with_limits(mode, duration, cli, Default::default()).await
    }
    async fn with_limits(
        mode: Mode,
        duration: Duration,
        cli: bool,
        limits: scram::policy::Limits,
    ) -> Self {
        Self::configured(mode, duration, cli, limits, |db| db).await
    }
    async fn configured(
        mode: Mode,
        duration: Duration,
        cli: bool,
        limits: scram::policy::Limits,
        configure: impl FnOnce(Database) -> Database,
    ) -> Self {
        Self::launch(mode, duration, cli, limits, configure, &[]).await
    }
    async fn prompt_server(args: &[&str]) -> Self {
        Self::launch(
            Mode::Measured,
            Duration::from_secs(8),
            true,
            Default::default(),
            |db| db,
            args,
        )
        .await
    }
    async fn launch(
        mode: Mode,
        duration: Duration,
        cli: bool,
        limits: scram::policy::Limits,
        configure: impl FnOnce(Database) -> Database,
        args: &[&str],
    ) -> Self {
        let chat = Arc::new(Fake::default());
        let messages = Arc::new(Fake::default());
        let a = listen(Router::new().fallback(upstream).with_state(chat.clone())).await;
        let b = listen(
            Router::new()
                .fallback(upstream)
                .with_state(messages.clone()),
        )
        .await;
        let raw = include_str!("../examples/routes.toml")
            .replace("http://127.0.0.1:9001", &a)
            .replace("http://127.0.0.1:9002", &b);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scram.db");
        let mut server = None;
        let url = if cli {
            let config = dir.path().join("routes.toml");
            let raw = if args.is_empty() {
                raw.clone()
            } else {
                format!("{raw}\n[targets.chat.models.gpt-4o-mini]\ninput=10\noutput=20\n")
            };
            std::fs::write(&config, &raw).unwrap();
            let (child, url) = launch_cli(&config, &path, args);
            server = Some(child);
            url
        } else {
            let app = router(
                Routes::parse(&raw).unwrap(),
                configure(Database::open(&path).unwrap()),
                Settings {
                    limits,
                    budget: 1_000_000,
                    mode,
                    repeats: 3.try_into().unwrap(),
                },
                duration,
            )
            .unwrap();
            listen(app).await
        };
        Self {
            _dir: dir,
            _server: server,
            path,
            url,
            chat,
            messages,
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(8))
                .build()
                .unwrap(),
        }
    }
    fn request(&self, route: &str, body: &str) -> RequestBuilder {
        self.client
            .post(format!("{}{route}", self.url))
            .header("content-type", "application/json")
            .body(body.to_owned())
    }
    fn inspect(&self, session: &str) -> String {
        let r = Command::new(env!("CARGO_BIN_EXE_scram"))
            .arg("inspect")
            .arg("--db")
            .arg(&self.path)
            .args(["--session", session])
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        String::from_utf8(r.stdout).unwrap()
    }
}
const BODY: &str = r#"{ "model":"fixture","messages":[{"role":"user","content":"mock question"}], "stream":false,"tools":[],"temperature":0.5,"future_option":[4] }"#;
const ANTH: &str = r#"{"model":"fixture","max_tokens":80,"messages":[{"role":"user","content":"mock"}],"tools":[{"name":"lookup","input_schema":{"type":"object"}}],"metadata":{"user_id":"user"}}"#;

#[tokio::test]
async fn mixed_provider_demo() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), true).await;
    for (route, body, reply) in [
        (MSG, ANTH, MSG_REPLY),
        (CHAT, BODY, CHAT_REPLY),
        (MSG, ANTH, MSG_REPLY),
    ] {
        let fake = if route == CHAT { &f.chat } else { &f.messages };
        fake.queue(reply);
        let mut req = f
            .request(route, body)
            .header("x-agent-session", "mixed")
            .header("x-agent-node", "researcher")
            .header("authorization", "Bearer fake")
            .header("x-api-key", "fixture")
            .header("anthropic-version", "fixture-v")
            .header("anthropic-beta", "fixture-beta")
            .header("connection", "openai-project")
            .header("openai-project", "nominated");
        if route == CHAT {
            req = req.header("x-scram-upstream", "chat");
        }
        let r = req.send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["x-scram-usage"], "provider-reported");
        assert_eq!(r.headers()["x-request-id"], "fixture-id");
        assert!(r.headers().contains_key("x-scram-call-id"));
        assert_eq!(r.text().await.unwrap(), reply);
        let seen = fake.seen.lock().unwrap();
        let (uri, headers, bytes) = seen.last().unwrap();
        assert_eq!(bytes.as_ref(), body.as_bytes());
        assert_eq!(headers["authorization"], "Bearer fake");
        for k in [
            "x-agent-session",
            "x-agent-node",
            "x-scram-upstream",
            "openai-project",
        ] {
            assert!(!headers.contains_key(k));
        }
        if route == CHAT {
            assert_eq!(uri.path(), CHAT);
            assert!(!headers.contains_key("x-api-key"));
        } else {
            assert_eq!(uri.path(), "/provider/v1/messages");
            assert_eq!(headers["x-api-key"], "fixture");
            assert_eq!(headers["anthropic-version"], "fixture-v");
            assert_eq!(headers["anthropic-beta"], "fixture-beta");
        }
    }
    let sql =
        rusqlite::Connection::open_with_flags(&f.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let state: String = sql
        .query_row("SELECT state FROM sessions WHERE id='mixed'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let saved: Value = serde_json::from_str(&state).unwrap();
    let history = saved["nodes"]["researcher"]["detector"].as_array().unwrap();
    let entries: Vec<_> = history
        .iter()
        .map(|entry| {
            (
                entry[0].as_u64().unwrap(),
                entry[1]["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        entries,
        [(1, "lookup"), (2, "other"), (2, "lookup"), (3, "lookup")]
    );
    let before = (f.chat.count(), f.messages.count());
    let blocked = f
        .request(CHAT, BODY)
        .header("x-agent-session", "mixed")
        .header("x-agent-node", "planner")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 429);
    let body = blocked.text().await.unwrap();
    let err: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(err["error"]["code"], "agent_circuit_breaker_tripped");
    assert_eq!(err["error"]["session"], "mixed");
    assert_eq!(err["error"]["spent_microdollars"], 420);
    assert_eq!(
        err["error"]["reason"]["ToolLoop"]["turns"],
        json!([1, 2, 3])
    );
    let after = (f.chat.count(), f.messages.count());
    assert_eq!(before, (1, 2));
    assert_eq!(before, after);
    let inspect = f.inspect("mixed");
    assert!(inspect.contains("settled=$0.000420"));
    assert!(inspect.contains("unresolved=0"));
    println!(
        "HTTP 429 {body}\nupstream counts (chat, messages) before={before:?} after={after:?}\n{inspect}"
    );
}

#[tokio::test]
async fn preflight_rejections_and_estimated_usage() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    for req in [
        f.request(CHAT, &BODY.replace("false", "123")),
        f.request(CHAT, &BODY.replace("fixture", "unknown")),
        f.request(CHAT, BODY)
            .header("x-scram-upstream", "http://example.invalid"),
        f.request(CHAT, BODY).header("x-scram-upstream", "messages"),
    ] {
        let r = req.send().await.unwrap();
        assert!(!r.status().is_success());
        assert!(!r.headers().contains_key("x-scram-call-id"));
    }
    assert_eq!(f.chat.count() + f.messages.count(), 0);
    f.chat.queue(TEXT);
    let r = f.request(CHAT, BODY).send().await.unwrap();
    assert_eq!(r.headers()["x-scram-usage"], "locally-estimated");
    assert_eq!(r.headers()["x-scram-call-id"], "1");
    let expected = BODY.len().div_ceil(4) * 10 + TEXT.len().div_ceil(4) * 20;
    assert!(
        f.inspect("default")
            .contains(&format!("settled=$0.{expected:06}"))
    );
    let strict = Fixture::new(Mode::Strict, Duration::from_secs(5), false).await;
    for (route, body) in [
        (CHAT, BODY),
        (MSG, ANTH),
        (CHAT, &BODY.replace("false", "true")),
    ] {
        assert_eq!(
            strict.request(route, body).send().await.unwrap().status(),
            501
        );
    }
    assert_eq!(strict.chat.count() + strict.messages.count(), 0);
}

#[tokio::test]
async fn upstream_errors_and_redirects_are_relayed_once() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let body = r#"{ "error":{"type":"rate_limit","message":"native fixture"} }"#;
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::TEMPORARY_REDIRECT,
    ] {
        f.chat.reply(status, body, None);
        let r = f.request(CHAT, BODY).send().await.unwrap();
        assert_eq!(r.status(), status);
        assert_eq!(r.headers()["retry-after"], "7");
        assert_eq!(r.headers()["x-scram-usage"], "unresolved");
        assert_eq!(r.text().await.unwrap(), body);
    }
    assert_eq!(f.chat.count(), 2);
    assert!(
        f.inspect("default")
            .contains("upstream error without complete billable usage")
    );
}
#[tokio::test]
async fn upstream_timeout_after_receipt_is_unresolved() {
    let f = Fixture::new(Mode::Measured, Duration::from_millis(500), false).await;
    let gate = Arc::new(Notify::new());
    f.chat.reply(StatusCode::OK, TEXT, Some(gate.clone()));
    let req = tokio::spawn(f.request(CHAT, BODY).send());
    timeout(Duration::from_secs(3), f.chat.received.notified())
        .await
        .unwrap();
    let r = req.await.unwrap().unwrap();
    assert_eq!(r.status(), 504);
    assert_eq!(r.headers()["x-scram-call-id"], "1");
    let inspect = f.inspect("default");
    assert!(inspect.contains("unresolved=1"));
    assert!(inspect.contains("upstream timeout after possible dispatch"));
    gate.notify_one();
}

#[tokio::test]
async fn disconnect_after_dispatch_still_settles() {
    use tokio::io::AsyncWriteExt;
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let gate = Arc::new(Notify::new());
    f.chat.reply(StatusCode::OK, CHAT_REPLY, Some(gate.clone()));
    let addr = f.url.strip_prefix("http://").unwrap();
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let raw = format!(
        "POST {CHAT} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{BODY}",
        BODY.len()
    );
    sock.write_all(raw.as_bytes()).await.unwrap();
    timeout(Duration::from_secs(3), f.chat.received.notified())
        .await
        .unwrap();
    drop(sock);
    assert!(f.inspect("default").contains("unresolved=1"));
    gate.notify_one();
    timeout(Duration::from_secs(3), async {
        loop {
            let s = f.inspect("default");
            if s.contains("unresolved=0") {
                assert!(s.contains("settled=$0.000140"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.chat.count(), 1);
}

#[tokio::test]
async fn body_limits_apply_on_each_side_of_admission() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let too_large = " ".repeat(1024 * 1024 + 1);
    let rejected = f.request(CHAT, &too_large).send().await.unwrap();
    assert_eq!(rejected.status(), 413);
    assert!(!rejected.headers().contains_key("x-scram-call-id"));
    assert_eq!(f.chat.count(), 0);
    f.chat.queue(&"x".repeat(4 * 1024 * 1024 + 1));
    let upstream = f.request(CHAT, BODY).send().await.unwrap();
    assert_eq!(upstream.status(), 502);
    assert_eq!(upstream.headers()["x-scram-call-id"], "1");
    assert!(
        f.inspect("default")
            .contains("upstream response exceeds size limit")
    );
}

#[tokio::test]
async fn already_dispatched_call_settles_after_budget_trip() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let gate = Arc::new(Notify::new());
    f.chat.reply(StatusCode::OK, CHAT_REPLY, Some(gate.clone()));
    let first = tokio::spawn(f.request(CHAT, BODY).send());
    timeout(Duration::from_secs(3), f.chat.received.notified())
        .await
        .unwrap();
    // At 10 microdollars per input token this second call reaches $1 exactly.
    f.chat.queue(r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":100000,"completion_tokens":0}}"#);
    assert_eq!(f.request(CHAT, BODY).send().await.unwrap().status(), 200);
    assert_eq!(f.request(MSG, ANTH).send().await.unwrap().status(), 429);
    gate.notify_one();
    assert_eq!(first.await.unwrap().unwrap().status(), 200);
    let view = f.inspect("default");
    assert!(view.contains("settled=$1.000140"));
    assert!(view.contains("unresolved=0"));
    assert_eq!(f.messages.count(), 0);
}

#[tokio::test]
async fn malformed_tool_preserves_billing_and_valid_sibling_tools() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let reply = CHAT_REPLY.replace(r#""arguments":"{}""#, r#""arguments":"broken""#);
    for _ in 0..3 {
        f.chat.queue(&reply);
        let r = f.request(CHAT, BODY).send().await.unwrap();
        assert_eq!(
            r.headers()["x-scram-tool-warning"],
            "invalid function arguments"
        );
        assert_eq!(r.headers()["x-scram-usage"], "provider-reported");
    }
    let view = f.inspect("default");
    assert!(view.contains("settled=$0.000420"));
    assert!(view.contains("matching_turns=[1, 2, 3]"));
}

#[tokio::test]
async fn missing_media_usage_remains_inspectable() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let body = json!({"model":"fixture","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"fixture"}}]}]});
    f.chat.queue(TEXT);
    let r = f.request(CHAT, &body.to_string()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-scram-usage"], "unresolved");
    assert_eq!(r.text().await.unwrap(), TEXT);
    assert!(f.inspect("default").contains("missing usage for media"));
}

#[path = "http_support/streaming.rs"]
mod streaming;

#[tokio::test]
async fn researcher_node_budget_demo() {
    let f = Fixture::with_limits(
        Mode::Measured,
        Duration::from_secs(5),
        false,
        scram::policy::Limits {
            node_dollars: Some(140),
            ..Default::default()
        },
    )
    .await;
    let req = |node| {
        f.request(CHAT, BODY)
            .header("x-agent-session", "work")
            .header("x-agent-node", node)
    };
    f.chat.queue(CHAT_REPLY);
    assert_eq!(req("researcher").send().await.unwrap().status(), 200);
    let before = f.chat.count();
    let denied = req("researcher").send().await.unwrap();
    assert_eq!(denied.status(), 429);
    assert!(!denied.headers().contains_key("retry-after"));
    let body = denied.text().await.unwrap();
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["scope"], "node");
    assert_eq!(v["error"]["observed"], 140);
    assert_eq!(v["error"]["node"], "researcher");
    assert_eq!(f.chat.count(), before);
    println!(
        "researcher HTTP 429 {body}\nupstream before={before} after={}",
        f.chat.count()
    );
    f.chat.queue(CHAT_REPLY);
    let planner = req("planner").send().await.unwrap();
    assert_eq!(planner.status(), 200);
    assert_eq!(f.chat.count(), 2);
    println!(
        "planner HTTP 200 call={} upstream={}\n{}",
        planner.headers()["x-scram-call-id"].to_str().unwrap(),
        f.chat.count(),
        f.inspect("work")
    );
}
#[tokio::test]
async fn minute_limit_http_retry_after() {
    let f = Fixture::with_limits(
        Mode::Measured,
        Duration::from_secs(5),
        false,
        scram::policy::Limits {
            minute_tokens: Some(12),
            ..Default::default()
        },
    )
    .await;
    f.chat.queue(CHAT_REPLY);
    assert_eq!(f.request(CHAT, BODY).send().await.unwrap().status(), 200);
    let denied = f.request(MSG, ANTH).send().await.unwrap();
    assert_eq!(denied.status(), 429);
    assert!(
        (1..=60).contains(
            &denied.headers()["retry-after"]
                .to_str()
                .unwrap()
                .parse::<u32>()
                .unwrap()
        )
    );
    let body: Value = denied.json().await.unwrap();
    assert_eq!(body["error"]["scope"], "rolling_minute");
    assert_eq!(body["error"]["observed"], 12); // cached prompt subset counted once
    assert_eq!(f.messages.count(), 0);
}

#[tokio::test]
async fn corrupt_local_assets_leave_budget_and_exact_loop_guards_operational() {
    let assets = tempfile::tempdir().unwrap();
    std::fs::write(assets.path().join("tokenizer.json"), vec![0; 466_247]).unwrap();
    let path = assets.path().to_owned();
    let fixture = Fixture::configured(
        Mode::Measured,
        Duration::from_secs(5),
        false,
        scram::policy::Limits {
            node_dollars: Some(500),
            ..Default::default()
        },
        move |db| {
            let (sender, _worker) = scram::semantic::start(
                db.clone(),
                Default::default(),
                move || Ok(Box::new(scram::semantic::Local::open(&path)?)),
                false,
            )
            .unwrap();
            db.with_semantics(sender)
        },
    )
    .await;
    let send = |session| {
        fixture
            .request(CHAT, BODY)
            .header("x-agent-session", session)
            .header("x-agent-node", "researcher")
            .send()
    };
    for _ in 0..3 {
        fixture.chat.queue(CHAT_REPLY);
        assert_eq!(send("loop").await.unwrap().status(), 200);
    }
    let denied = send("loop").await.unwrap();
    assert_eq!(denied.status(), 429);
    assert!(denied.text().await.unwrap().contains("ToolLoop"));
    fixture.chat.queue(r#"{"choices":[{"message":{"content":"done"}}],"usage":{"prompt_tokens":50,"completion_tokens":0}}"#);
    assert_eq!(send("budget").await.unwrap().status(), 200);
    let denied = send("budget").await.unwrap();
    assert_eq!(denied.status(), 429);
    assert!(denied.text().await.unwrap().contains("budget_limit"));
    assert_eq!(fixture.chat.count(), 4);
    assert!(
        fixture
            .inspect("loop")
            .contains("semantic=unavailable (tokenizer.json: SHA-256 mismatch")
    );
}

#[tokio::test]
async fn prompt_cap_prune_retry_and_growth() {
    let f = Fixture::prompt_server(&["--max-prompt-tokens", "1024", "--warn-context-growth"]).await;
    let reply = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#;
    let request = |messages: Value| {
        f.request(
            CHAT,
            &json!({"model":"gpt-4o-mini","messages":messages}).to_string(),
        )
        .header("x-agent-node", "researcher")
        .header("x-agent-session", "work")
    };
    let initial = json!({"role":"user","content":"Review the checkout incident."});
    let history = |n| json!([initial,{"role":"assistant","tool_calls":[{"id":"log","type":"function","function":{"name":"search","arguments":"{}"}}]},{"role":"tool","tool_call_id":"log","content":" entry".repeat(n)}]);
    let totals = || {
        let c = rusqlite::Connection::open(&f.path).unwrap();
        let settled: u64 = c
            .query_row(
                "SELECT COUNT(*) FROM calls WHERE session='work' AND status='settled'",
                [],
                |r| r.get::<_, u32>(0),
            )
            .unwrap()
            .into();
        let spend = Database::read_only(&f.path)
            .unwrap()
            .inspect("work")
            .unwrap()
            .snapshot
            .spent;
        (f.chat.count(), settled, spend)
    };
    f.chat.queue(reply);
    assert_eq!(
        request(json!([initial])).send().await.unwrap().status(),
        200
    );
    let before = totals();
    let denied = request(history(1600)).send().await.unwrap();
    assert_eq!(denied.status(), 413);
    let body: Value = denied.json().await.unwrap();
    assert_eq!(body["error"]["method"], "json-v1/o200k_base");
    let after = totals();
    assert_eq!(before, (1, 1, 140));
    assert_eq!(after, before);
    println!(
        "413 {body}\n(upstream, settled calls, microdollars) before={before:?} after={after:?}"
    );
    f.chat.queue(reply);
    let pruned = request(history(140)).send().await.unwrap();
    assert_eq!(pruned.status(), 200);
    assert_eq!(totals(), (2, 2, 280));
    println!(
        "pruned retry HTTP {} call={} totals={:?}",
        pruned.status(),
        pruned.headers()["x-scram-call-id"].to_str().unwrap(),
        totals()
    );
    f.chat.queue(TEXT); // missing provider counts
    assert_eq!(request(history(450)).send().await.unwrap().status(), 200);
    let db = Database::read_only(&f.path).unwrap();
    let provider = db.inspect_call("work", 2).unwrap();
    let fallback = db.inspect_call("work", 3).unwrap();
    assert_ne!(provider["input_tokens"], provider["preflight"]["count"]);
    assert_eq!(provider["input_tokens"], 10);
    assert_eq!(fallback["usage_source"], "locally-estimated");
    assert_eq!(fallback["input_tokens"], fallback["preflight"]["count"]);
    let report = f.inspect("work");
    let warning = report
        .lines()
        .find(|s| s.starts_with("context_growth="))
        .unwrap();
    println!("inspect {warning}");
    assert!(warning.contains(r#""previous_call":2"#));
    assert!(report.contains("prompt_refusal="));
    let feed = db
        .dashboard(Default::default(), "work".into(), false)
        .unwrap()
        .feed;
    assert!(
        feed.iter()
            .any(|(_, s)| s.contains("WARNING context growth"))
    );
    assert!(feed.iter().any(|(_, s)| s.contains("REFUSED prompt")));
    assert!(!report.contains("checkout incident"));
}

#[tokio::test]
async fn warning_only_opaque_anthropic_input_accepts_provider_billing() {
    let f = Fixture::prompt_server(&["--warn-context-growth"]).await;
    let msg = json!({"model":"fixture","max_tokens":16,"messages":[{"role":"user","content":[{"type":"document","source":{"type":"file","file_id":"private-reference"}}]}]});
    f.messages.queue(r#"{"content":[{"type":"text","text":"done"}],"usage":{"input_tokens":50,"cache_read_input_tokens":10,"output_tokens":1}}"#);
    assert_eq!(
        f.request(MSG, &msg.to_string())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let db = Database::read_only(&f.path).unwrap();
    let view = db.inspect_call("default", 1).unwrap();
    assert_eq!(view["preflight"]["count"], Value::Null);
    assert_eq!(view["preflight"]["method"], "unassessable");
    assert!(view["preflight"]["limitation"].is_string());
    assert_eq!(view["usage_source"], "provider-reported");
    assert_eq!(view["input_tokens"], 60);
    assert!(!view.to_string().contains("private-reference"));
}

#[path = "http_support/retries.rs"]
mod retries;

#[path = "http_support/pricing.rs"]
mod pricing;
