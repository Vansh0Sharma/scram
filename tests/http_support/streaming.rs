//! Exercise the same loopback proxy, DB and provider fixtures as the JSON tests.
//! Keeping the upstream sender alive gates completion independently of transport.
use super::*;
use futures_util::stream;
use std::convert::Infallible;
use tokio::sync::mpsc;

type Writer = mpsc::Sender<Bytes>;
fn upstream_body(fake: &Fake) -> Writer {
    let (tx, rx) = mpsc::channel::<Bytes>(8);
    let stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|b| (Ok::<_, Infallible>(b), rx))
    });
    fake.streams
        .lock()
        .unwrap()
        .push_back(axum::body::Body::from_stream(stream));
    tx
}
fn streaming(f: &Fixture, route: &str) -> RequestBuilder {
    let mut body: Value = serde_json::from_str(if route == CHAT { BODY } else { ANTH }).unwrap();
    body["stream"] = json!(true);
    f.request(route, &body.to_string())
        .header("x-agent-session", "sse")
        .header("x-agent-node", "worker")
}
async fn open(f: &Fixture, route: &str) -> (Writer, reqwest::Response) {
    let tx = upstream_body(if route == CHAT { &f.chat } else { &f.messages });
    let r = timeout(Duration::from_secs(3), streaming(f, route).send())
        .await
        .expect("headers before any upstream body bytes")
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-request-id"], "sse-fixture");
    assert!(!r.headers().contains_key("x-scram-usage"));
    (tx, r)
}
async fn send(tx: &Writer, b: impl Into<Bytes>) {
    tx.send(b.into()).await.unwrap();
}
async fn through(r: &mut reqwest::Response, needle: &[u8]) -> Vec<u8> {
    timeout(Duration::from_secs(3), async {
        let mut out = Vec::new();
        while !out.windows(needle.len()).any(|v| v == needle) {
            out.extend(r.chunk().await.unwrap().expect("premature downstream EOF"));
        }
        out
    })
    .await
    .expect("client must see bytes while upstream gate is closed")
}
fn inspect(f: &Fixture, id: u64) -> Value {
    Database::read_only(&f.path)
        .unwrap()
        .inspect_call("sse", id)
        .unwrap()
}
fn cli_inspect(f: &Fixture, id: u64) -> String {
    let r = Command::new(env!("CARGO_BIN_EXE_scram"))
        .arg("inspect")
        .arg("--db")
        .arg(&f.path)
        .args(["--session", "sse", "--call", &id.to_string()])
        .output()
        .unwrap();
    assert!(r.status.success());
    String::from_utf8(r.stdout).unwrap()
}
fn chat(value: Value) -> String {
    format!("data: {value}\r\n\r\n")
}
fn delta(delta: Value) -> String {
    chat(json!({"choices":[{"index":0,"delta":delta}]}))
}
fn tool(index: u32, name: &str, args: &str) -> Value {
    json!({"index":index,"function":{"name":name,"arguments":args}})
}
fn anth(kind: &str, fields: Value) -> String {
    let mut v = fields;
    v["type"] = json!(kind);
    format!("event: {kind}\ndata: {v}\n\n")
}
const DONE: &str = "data: [DONE]\r\n\r\n";

#[tokio::test]
async fn gated_stream_demo_and_marker_race() {
    verify_marker(Fixture::new(Mode::Measured, Duration::from_secs(10), true).await).await;
}
#[tokio::test]
async fn gated_stream_demo_and_marker_race_with_retry_warnings() {
    verify_marker(Fixture::prompt_server(&["--warn-tool-retries"]).await).await;
}
async fn verify_marker(f: Fixture) {
    // Stall the actual dashboard consumer at its initial snapshot until all
    // three streams finish. No refresh or acknowledgement can reach the writer.
    let reader = Database::read_only(&f.path).unwrap();
    let stalled = reader
        .dashboard(Default::default(), "sse".into(), false)
        .unwrap();
    assert!(stalled.sessions.is_empty());
    for id in 1..=3 {
        let (tx, mut r) = open(&f, CHAT).await;
        let wire = delta(json!({"content":"héllo"}));
        let split = wire.find('é').unwrap() + 1;
        send(&tx, wire.as_bytes()[..split].to_vec()).await;
        // No newline, complete event, or even complete UTF-8 scalar yet.
        assert_eq!(
            through(&mut r, &wire.as_bytes()[split - 2..split]).await,
            &wire.as_bytes()[..split]
        );
        send(&tx, wire.as_bytes()[split..].to_vec()).await;
        assert_eq!(
            through(&mut r, b"\r\n\r\n").await,
            &wire.as_bytes()[split..]
        );
        if id == 3 {
            println!("client received first delta: héllo; upstream completion gate still closed");
        }
        let first = delta(json!({"tool_calls":[tool(0,"look","{\"x\":" )]}));
        let second = delta(json!({"tool_calls":[tool(0,"up","1}")]}));
        let tail = format!(
            "{first}{second}{}{}",
            chat(json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})),
            chat(json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":7}}))
        );
        send(&tx, tail.clone()).await;
        send(&tx, DONE).await;
        let received = through(&mut r, b"[DONE]").await;
        assert!(received.starts_with(tail.as_bytes()));
        // Upstream is still open. The client acts on the marker, without EOF.
        if id == 3 {
            let before = f.chat.count();
            let blocked = f
                .request(CHAT, BODY)
                .header("x-agent-session", "sse")
                .header("x-agent-node", "planner")
                .send()
                .await
                .unwrap();
            assert_eq!(blocked.status(), 429);
            let body = blocked.text().await.unwrap();
            let after = f.chat.count();
            assert_eq!((before, after), (3, 3));
            println!(
                "HTTP 429 {body}\nupstream requests before={before} after={after}\n{}",
                cli_inspect(&f, id)
            );
        }
        assert_eq!(inspect(&f, id)["status"], "settled");
        drop(tx);
        let mut all = received;
        all.extend(r.bytes().await.unwrap());
        assert_eq!(all, format!("{tail}{DONE}").as_bytes());
    }
    let recovered = reader.dashboard(stalled, "sse".into(), false).unwrap();
    assert_eq!(recovered.spent, 720);
    assert_eq!(recovered.nodes["worker"].calls, 3);
    assert!(recovered.feed.last().unwrap().1.contains("BLOCKED planner"));
    println!(
        "dashboard paused across all three streams; resumed at 720 microdollars and the blocked planner admission"
    );
}
#[tokio::test]
async fn anthropic_gate_and_cumulative_cache_usage() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(8), false).await;
    let (tx, mut r) = open(&f, MSG).await;
    let first = format!(
        ": hello\r\n\r\nevent: alien\ndata: unknown bytes\n\n{}{}{}",
        anth(
            "message_start",
            json!({"message":{"usage":{"input_tokens":4,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"output_tokens":1}}})
        ),
        anth(
            "content_block_start",
            json!({"index":0,"content_block":{"type":"text","text":""}})
        ),
        anth(
            "content_block_delta",
            json!({"index":0,"delta":{"type":"text_delta","text":"first"}})
        )
    );
    send(&tx, first.clone()).await;
    let mut observed = through(&mut r, b"first").await;
    let tail = [
        anth("content_block_stop", json!({"index":0})),
        anth(
            "content_block_start",
            json!({"index":1,"content_block":{"type":"tool_use","name":"lookup","input":{}}}),
        ),
        anth(
            "content_block_delta",
            json!({"index":1,"delta":{"type":"input_json_delta","partial_json":"{\"x\":"}}),
        ),
        anth(
            "content_block_delta",
            json!({"index":1,"delta":{"type":"input_json_delta","partial_json":"1}"}}),
        ),
        anth("content_block_stop", json!({"index":1})),
        anth("message_delta", json!({"usage":{"output_tokens":4}})),
        anth("message_delta", json!({"usage":{"output_tokens":5}})),
        anth("message_stop", json!({})),
    ]
    .concat();
    send(&tx, tail.clone()).await;
    observed.extend(through(&mut r, b"message_stop").await);
    let view = inspect(&f, 1);
    assert_eq!(view["cost_microdollars"], 190);
    assert_eq!(view["input_tokens"], 9);
    assert_eq!(view["output_tokens"], 5);
    assert_eq!(view["stream"]["completed_tools"], 1);
    drop(tx);
    observed.extend(r.bytes().await.unwrap());
    assert_eq!(observed, format!("{first}{tail}").as_bytes());
}

#[tokio::test]
async fn interleaved_tool_only_estimate_and_multiline_data() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(8), false).await;
    let (tx, mut r) = open(&f, CHAT).await;
    let first = ": keepalive\r\n\r\ndata: {\"choices\":\r\ndata: [{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\r\n\r\n";
    let calls = chat(json!({"choices":[
        {"index":1,"delta":{"tool_calls":[tool(0,"xyz","[")]}},
        {"index":0,"delta":{"tool_calls":[tool(1,"bar","{"),tool(0,"foo","[")]}}
    ]}));
    let tail = chat(
        json!({"choices":[{"index":0,"delta":{"tool_calls":[tool(0,"","1]"),tool(1,"","}")] }},
        {"index":1,"delta":{"tool_calls":[tool(0,"","2]")]}}]}),
    );
    let wire = format!("{first}{calls}{tail}{DONE}");
    send(&tx, wire.clone()).await;
    let all = through(&mut r, b"\r\n\r\n").await;
    drop(tx);
    let mut all = all;
    all.extend(r.bytes().await.unwrap());
    assert_eq!(all, wire.as_bytes());
    let v = inspect(&f, 1);
    assert_eq!(v["stream"]["completed_tools"], 3);
    assert_eq!(v["stream"]["output_bytes_observed"], 17);
    assert_eq!(v["output_tokens"], 5);
    assert_eq!(v["usage_source"], "locally-estimated");
    assert!(v["stream"]["ttft_us"].is_number());
    let (tx, r) = open(&f, CHAT).await;
    send(&tx, format!("{first}{DONE}")).await;
    drop(tx);
    r.bytes().await.unwrap();
    let empty = inspect(&f, 2);
    assert_eq!(empty["output_tokens"], 0);
    assert!(empty["stream"]["ttft_us"].is_null());
    assert_eq!(empty["stream"]["output_tokens_per_second"], 0.0);
}
#[tokio::test]
async fn disconnected_stream_still_settles() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let (tx, mut r) = open(&f, CHAT).await;
    send(&tx, delta(json!({"content":"abc"}))).await;
    through(&mut r, b"abc").await;
    drop(r);
    send(
        &tx,
        format!(
            "{}{DONE}",
            chat(json!({"usage":{"completion_tokens":12},"choices":[]}))
        ),
    )
    .await;
    drop(tx);
    timeout(Duration::from_secs(3), async {
        loop {
            let v = inspect(&f, 1);
            if v["status"] == "settled" {
                assert_eq!(v["output_tokens"], 12);
                assert_eq!(v["usage_source"], "estimated-input/reported-output");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn interrupted_streams_keep_partial_evidence() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(4), false).await;
    let cases = [
        ("", "premature SSE EOF"),
        ("data: not-json\n\n", "invalid SSE JSON"),
        ("event: error\ndata: {}\n\n", "upstream SSE error event"),
    ];
    for (i, (suffix, reason)) in cases.iter().enumerate() {
        let (tx, r) = open(&f, CHAT).await;
        send(
            &tx,
            format!(
                "{}{}{}",
                delta(json!({"content":"seen"})),
                chat(json!({"usage":{"completion_tokens":2},"choices":[]})),
                suffix
            ),
        )
        .await;
        drop(tx);
        let _ = r.bytes().await;
        let v = inspect(&f, i as u64 + 1);
        assert_eq!(v["status"], "open");
        assert!(v["cost_microdollars"].is_null());
        assert_eq!(v["interruption_reason"], *reason);
        assert_eq!(v["stream"]["output_bytes_observed"], 4);
        assert_eq!(v["stream"]["reported_output"], 2);
    }
}
#[tokio::test]
async fn idle_and_size_limits_are_inspectable() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(2), false).await;
    let (tx, mut r) = open(&f, CHAT).await;
    send(&tx, ": ping\n\n").await;
    through(&mut r, b"ping").await;
    assert!(r.bytes().await.is_err());
    let idle = inspect(&f, 1);
    assert_eq!(idle["interruption_reason"], "upstream SSE idle timeout");
    assert!(idle["stream"]["ttft_us"].is_null());
    drop(tx);
    let (tx, r) = open(&f, CHAT).await;
    let prefix = delta(json!({"tool_calls":[tool(0,"lookup","{}")]}));
    let entire = format!("{prefix}data: {}\n\n{DONE}", "x".repeat(70 * 1024));
    send(&tx, entire.clone()).await;
    drop(tx);
    assert_eq!(r.bytes().await.unwrap().as_ref(), entire.as_bytes());
    let v = inspect(&f, 2);
    assert_eq!(v["interruption_reason"], "SSE event size limit");
    assert_eq!(v["stream"]["pending_tools"], 1);
    assert_eq!(v["stream"]["completed_tools"], 0);
}

#[tokio::test]
async fn analysis_bound_preserves_finished_tool_and_rejects_partial_arguments() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let (tx, r) = open(&f, CHAT).await;
    let mut wire = chat(
        json!({"choices":[{"index":0,"delta":{"tool_calls":[tool(0,"first","{}")]},"finish_reason":"tool_calls"}]}),
    );
    wire +=
        &chat(json!({"choices":[{"index":1,"delta":{"tool_calls":[tool(0,"unfinished","{}")]}}]}));
    for _ in 0..5 {
        wire += &chat(
            json!({"choices":[{"index":1,"delta":{"tool_calls":[tool(0,"",&" ".repeat(60*1024))]}}]}),
        );
    }
    wire += DONE;
    send(&tx, wire.clone()).await;
    drop(tx);
    assert_eq!(r.bytes().await.unwrap().as_ref(), wire.as_bytes());
    let v = inspect(&f, 1);
    assert_eq!(v["status"], "open");
    assert_eq!(v["stream"]["completed_tools"], 1);
    assert_eq!(v["stream"]["pending_tools"], 1);
    assert_eq!(
        v["interruption_reason"],
        "stream tool argument analysis limit"
    );
    assert!(v["cost_microdollars"].is_null());
}
#[tokio::test]
async fn anthropic_initial_output_is_only_a_partial_observation() {
    let f = Fixture::new(Mode::Measured, Duration::from_secs(5), false).await;
    let (tx, r) = open(&f, MSG).await;
    let wire = [
        anth(
            "message_start",
            json!({"message":{"usage":{"input_tokens":8,"output_tokens":1}}}),
        ),
        anth(
            "content_block_start",
            json!({"index":0,"content_block":{"type":"text","text":"12345678"}}),
        ),
        anth("content_block_stop", json!({"index":0})),
        anth("message_stop", json!({})),
    ]
    .concat();
    send(&tx, wire).await;
    drop(tx);
    r.bytes().await.unwrap();
    let v = inspect(&f, 1);
    assert_eq!(v["stream"]["reported_output"], 1);
    assert_eq!(v["usage_source"], "reported-input/estimated-output");
    assert_eq!(v["output_tokens"], 2);
    assert!(
        v["stream"]["output_tokens_per_second"]
            .as_f64()
            .unwrap()
            .is_finite()
    );
}

#[tokio::test]
async fn semantic_inference_stalled_at_first_delta_and_terminal_marker() {
    struct Stalled(
        Option<tokio::sync::oneshot::Sender<()>>,
        std::sync::mpsc::Receiver<()>,
    );
    impl scram::semantic::Embedder for Stalled {
        fn model(&self) -> &str {
            "stalled-test"
        }
        fn embed(&mut self, _: &str) -> Result<Option<Vec<f64>>, scram::database::Error> {
            if let Some(entered) = self.0.take() {
                let _ = entered.send(());
                self.1.recv_timeout(Duration::from_secs(8))?;
            }
            Ok(Some(vec![1., 0.]))
        }
    }
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let f = Fixture::configured(
        Mode::Measured,
        Duration::from_secs(10),
        false,
        Default::default(),
        move |db| {
            let (sender, _worker) = scram::semantic::start(
                db.clone(),
                Default::default(),
                move || Ok(Box::new(Stalled(Some(entered), gate))),
                false,
            )
            .unwrap();
            db.with_semantics(sender)
        },
    )
    .await;
    f.chat.queue(TEXT);
    assert_eq!(
        f.request(CHAT, BODY)
            .header("x-agent-session", "sse")
            .header("x-agent-node", "worker")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    timeout(Duration::from_secs(3), waiting)
        .await
        .unwrap()
        .unwrap();
    let (tx, mut response) = open(&f, CHAT).await;
    send(&tx, delta(json!({"content":"first"}))).await;
    through(&mut response, b"first").await;
    println!(
        "worker stalled; client received first delta while the upstream completion gate was closed"
    );
    send(&tx, DONE).await;
    through(&mut response, b"[DONE]").await;
    assert_eq!(inspect(&f, 2)["status"], "settled");
    println!("worker still stalled; call 2 was settled at [DONE] before upstream EOF");
    release.send(()).unwrap();
}

#[tokio::test]
async fn interrupted_stream_never_reaches_embedder() {
    struct Capture(std::sync::mpsc::Sender<String>);
    impl scram::semantic::Embedder for Capture {
        fn model(&self) -> &str {
            "capture-test"
        }
        fn embed(&mut self, text: &str) -> Result<Option<Vec<f64>>, scram::database::Error> {
            self.0.send(text.to_string())?;
            Ok(Some(vec![1., 0.]))
        }
    }
    let (sender, seen) = std::sync::mpsc::channel();
    let f = Fixture::configured(
        Mode::Measured,
        Duration::from_secs(8),
        false,
        Default::default(),
        move |db| {
            let (worker, _join) = scram::semantic::start(
                db.clone(),
                Default::default(),
                move || Ok(Box::new(Capture(sender))),
                false,
            )
            .unwrap();
            db.with_semantics(worker)
        },
    )
    .await;
    let (tx, mut response) = open(&f, CHAT).await;
    send(&tx, delta(json!({"content":"partial"}))).await;
    through(&mut response, b"partial").await;
    drop(tx);
    let _ = response.bytes().await;
    assert_eq!(inspect(&f, 1)["status"], "open");
    f.messages.queue(r#"{"content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"complete"}],"usage":{"input_tokens":1,"output_tokens":2}}"#);
    assert_eq!(
        f.request(MSG, ANTH)
            .header("x-agent-session", "sse")
            .header("x-agent-node", "worker")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let first = tokio::task::spawn_blocking(move || seen.recv_timeout(Duration::from_secs(3)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, "complete");
}

#[tokio::test]
async fn anthropic_prompt_boundary_and_opaque_tool_result() {
    let f = Fixture::prompt_server(&["--max-prompt-tokens", "100"]).await;
    let body = |payload: &str| json!({"model":"fixture","max_tokens":5,"stream":true,"system":"system instructions","tools":[{"name":"lookup","input_schema":{"type":"object"}}],"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":payload}]}]});
    let send_request = |v: Value| {
        f.request(MSG, &v.to_string())
            .header("x-agent-session", "sse")
            .header("x-agent-node", "worker")
            .send()
    };
    let mut projection = body("");
    for key in ["model", "max_tokens", "stream"] {
        projection.as_object_mut().unwrap().remove(key);
    }
    let padding = "a".repeat(400 - projection.to_string().len());
    let large = send_request(body(&(padding.clone() + "a"))).await.unwrap();
    assert_eq!(large.status(), 413);
    assert_eq!(
        large.json::<Value>().await.unwrap()["error"]["observed"],
        101
    );
    let mut opaque = body("");
    opaque["messages"][0]["content"][0]["content"] =
        json!([{"type":"image","source":{"type":"url","url":"https://example.invalid/file"}}]);
    let unknown = send_request(opaque).await.unwrap();
    assert_eq!(unknown.status(), 422);
    assert_eq!(
        unknown.json::<Value>().await.unwrap()["error"]["observed"],
        Value::Null
    );
    assert_eq!(f.messages.count(), 0);
    let tx = upstream_body(&f.messages);
    let mut response = send_request(body(&padding)).await.unwrap();
    assert_eq!(response.status(), 200);
    send(
        &tx,
        [
            anth(
                "message_start",
                json!({"message":{"usage":{"input_tokens":7}}}),
            ),
            anth("message_delta", json!({"usage":{"output_tokens":2}})),
            anth("message_stop", json!({})),
        ]
        .concat(),
    )
    .await;
    through(&mut response, b"message_stop").await;
    let call = inspect(&f, 1);
    assert_eq!(call["preflight"]["count"], 100);
    assert_eq!(call["input_tokens"], 7);
    assert_eq!(f.messages.count(), 1);
}

#[tokio::test]
async fn openai_stream_missing_input_uses_recorded_preflight() {
    let f = Fixture::prompt_server(&["--warn-context-growth"]).await;
    let tx = upstream_body(&f.chat);
    let mut response=f.request(CHAT,&json!({"model":"gpt-4o-mini","messages":[{"role":"user","content":"hello"}],"stream":true}).to_string()).header("x-agent-session","sse").send().await.unwrap();
    assert_eq!(response.status(), 200);
    send(&tx, delta(json!({"content":"first"}))).await;
    through(&mut response, b"first").await;
    send(
        &tx,
        format!(
            "{}{DONE}",
            chat(json!({"choices":[],"usage":{"completion_tokens":2}}))
        ),
    )
    .await;
    through(&mut response, b"[DONE]").await;
    let call = inspect(&f, 1);
    assert_eq!(call["preflight"]["method"], "json-v1/o200k_base");
    assert_eq!(call["input_tokens"], call["preflight"]["count"]);
    assert_eq!(call["usage_source"], "estimated-input/reported-output");
}

#[tokio::test]
async fn retry_ids_from_both_streams_are_visible_at_terminal_marker() {
    for route in [CHAT, MSG] {
        let f = Fixture::prompt_server(&["--warn-tool-retries"]).await;
        let (tx, mut response) = open(&f, route).await;
        let mut wire = String::new();
        if route == MSG {
            wire += &anth(
                "message_start",
                json!({"message":{"role":"assistant","usage":{"input_tokens":5}}}),
            );
        }
        for (i, q) in ["blue apple", "blue apple pie", "blue apple tart"]
            .into_iter()
            .enumerate()
        {
            let id = format!("id{i}");
            let args = json!({"query":q}).to_string();
            if route == CHAT {
                let mut first = tool(i as u32, "search_docs", &args[..4]);
                first["id"] = json!(id);
                wire += &delta(json!({"tool_calls":[first]}));
                wire += &delta(json!({"tool_calls":[tool(i as u32,"",&args[4..])]}));
            } else {
                wire += &anth(
                    "content_block_start",
                    json!({"index":i,"content_block":{"type":"tool_use","id":id,"name":"search_docs","input":{}}}),
                );
                wire += &anth(
                    "content_block_delta",
                    json!({"index":i,"delta":{"type":"input_json_delta","partial_json":args}}),
                );
                wire += &anth("content_block_stop", json!({"index":i}));
            }
        }
        if route == CHAT {
            wire += DONE;
        } else {
            wire += &anth("message_delta", json!({"usage":{"output_tokens":3}}));
            wire += &anth("message_stop", json!({}));
        }
        send(&tx, wire).await;
        through(
            &mut response,
            if route == CHAT {
                b"[DONE]"
            } else {
                b"message_stop"
            },
        )
        .await;
        assert_eq!(inspect(&f, 1)["status"], "settled");
        let request = if route == CHAT {
            f.chat.queue(TEXT);
            json!({"model":"fixture","messages":(0..3).rev().map(|i|json!({"role":"tool","tool_call_id":format!("id{i}"),"content":"[]"})).collect::<Vec<_>>()})
        } else {
            f.messages.queue(r#"{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":2,"output_tokens":1}}"#);
            json!({"model":"fixture","max_tokens":8,"messages":[{"role":"user","content":(0..3).rev().map(|i|json!({"type":"tool_result","tool_use_id":format!("id{i}"),"is_error":true,"content":[{"type":"text","text":"provider-specific details"}]})).collect::<Vec<_>>()}]})
        };
        let res = f
            .request(route, &request.to_string())
            .header("x-agent-session", "sse")
            .header("x-agent-node", "worker")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let warnings = Database::read_only(&f.path)
            .unwrap()
            .retry_report("sse")
            .unwrap();
        assert_eq!(warnings.len(), 1);
        let w: Value = serde_json::from_str(&warnings[0]).unwrap();
        assert_eq!(w["calls"], json!([1, 1, 1]));
        assert_eq!(
            w["outcomes"][0],
            if route == CHAT { "empty" } else { "error" }
        );
        drop(tx);
    }
}

#[tokio::test]
async fn listener_forwards_each_frame_before_the_next_write() {
    let f = Fixture::prompt_server(&[]).await;
    for route in [CHAT, MSG] {
        let (tx, mut response) = open(&f, route).await;
        for i in 0..3 {
            let wire = format!(": heartbeat {i}\n\n");
            send(&tx, wire.clone()).await;
            assert_eq!(through(&mut response, b"\n\n").await, wire.as_bytes());
        }
        drop(response);
        drop(tx);
    }
}
