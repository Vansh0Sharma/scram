use super::*;

fn search(id: &str, args: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":"search_docs","arguments":args.to_string()}})
}
fn chat_reply(calls: Vec<Value>) -> Value {
    json!({"choices":[{"index":0,"message":{"role":"assistant","content":"ok","tool_calls":calls}}],"usage":{"prompt_tokens":10,"completion_tokens":2}})
}
async fn post_chat(
    f: &Fixture,
    s: &str,
    n: &str,
    history: &[Value],
    reply: Value,
) -> reqwest::Response {
    f.chat.queue(&reply.to_string());
    let res = f
        .request(
            CHAT,
            &json!({"model":"fixture","messages":history}).to_string(),
        )
        .header("x-agent-session", s)
        .header("x-agent-node", n)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    res
}
fn warnings(f: &Fixture, s: &str) -> Vec<Value> {
    Database::read_only(&f.path)
        .unwrap()
        .retry_report(s)
        .unwrap()
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[tokio::test]
async fn failed_searches_and_genuine_progress() {
    let mut f = Fixture::prompt_server(&["--warn-tool-retries"]).await;
    let session = "repeated-failure";
    let mut history = vec![json!({"role":"user","content":"search the documentation"})];
    for (index, query) in [
        "checkout payment timeout",
        "checkout payment timeout logs",
        "checkout payment timeout traces",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("search-{index}");
        let reply = chat_reply(vec![search(&id, json!({"query":query,"limit":10}))]);
        post_chat(&f, session, "researcher", &history, reply.clone()).await;
        history.push(reply["choices"][0]["message"].clone());
        history.push(json!({"role":"tool","tool_call_id":id,"content":if index==1{r#"{"results":[]}"#}else{r#"{"ok":false}"#}}));
    }
    assert!(warnings(&f, session).is_empty()); // the third result has not been delivered
    post_chat(&f, session, "researcher", &history, chat_reply(vec![])).await;
    let warn = warnings(&f, session);
    assert_eq!(warn.len(), 1);
    assert_eq!(warn[0]["calls"], json!([1, 2, 3]));
    assert_eq!(warn[0]["outcomes"], json!(["error", "empty", "error"]));
    drop(f._server.take());
    let (server, url) = launch_cli(
        &f._dir.path().join("routes.toml"),
        &f.path,
        &["--warn-tool-retries"],
    );
    f._server = Some(server);
    f.url = url;
    assert_eq!(warnings(&f, session), warn);
    let planner = post_chat(
        &f,
        session,
        "planner",
        &[json!({"role":"user","content":"finish"})],
        chat_reply(vec![]),
    )
    .await;
    let db = Database::read_only(&f.path).unwrap();
    let snapshot = db.inspect(session).unwrap().snapshot;
    assert!(snapshot.trip.is_none());
    assert_eq!(
        (f.chat.count(), snapshot.spent, snapshot.reserved),
        (5, 700, 0)
    );
    let export = std::process::Command::new(env!("CARGO_BIN_EXE_scram"))
        .args([
            "report",
            "--db",
            f.path.to_str().unwrap(),
            "--session",
            session,
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        export.status.success(),
        "{}",
        String::from_utf8_lossy(&export.stderr)
    );
    let report: Value = serde_json::from_slice(&export.stdout).unwrap();
    assert_eq!(report["settled_microdollars"], json!(snapshot.spent));
    assert_eq!(report["outstanding_microdollars"], json!(snapshot.reserved));
    assert_eq!(
        report["unresolved_calls"].as_array().unwrap().len(),
        snapshot.open
    );
    assert_eq!(report["status"], "open");
    assert_eq!(report["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(report["warnings"][0]["kind"], "tool_retry");
    assert_eq!(report["warnings"][0]["metadata"]["calls"], json!([1, 2, 3]));
    assert_eq!(report["calls"][4]["node"], "planner");
    assert_eq!(report["calls"][4]["status"], "settled");
    assert_eq!(report["usage"]["known_input_tokens"], 50);
    assert_eq!(report["usage"]["known_output_tokens"], 10);
    assert!(!report.to_string().contains("checkout"));
    assert!(!report.to_string().contains("search-0"));
    println!(
        "REPORT_JSON_BEGIN\n{}REPORT_JSON_END",
        String::from_utf8(export.stdout).unwrap()
    );
    let capture = f.inspect(session);
    println!(
        "{}\nplanner HTTP {} call={} upstream={} spend={} reserved={}",
        capture
            .lines()
            .find(|l| l.starts_with("tool_retry_warning="))
            .unwrap(),
        planner.status(),
        planner.headers()["x-scram-call-id"].to_str().unwrap(),
        f.chat.count(),
        snapshot.spent,
        snapshot.reserved
    );
    assert!(
        db.dashboard(Default::default(), session.into(), false)
            .unwrap()
            .feed
            .iter()
            .any(|(_, line)| line.contains("WARNING tool retry"))
    );
    for _ in 0..10 {
        post_chat(&f, session, "researcher", &history, chat_reply(vec![])).await;
    }
    assert_eq!(warnings(&f, session).len(), 1);
    assert!(!warn[0].to_string().contains("checkout"));

    let mut messages = vec![json!({"role":"user","content":"read pages"})];
    for page in 1..=4 {
        let id = format!("page-{page}");
        let content = if page <= 3 {
            json!([{"type":"tool_use","id":id,"name":"search_docs","input":{"query":"checkout payment timeout","page":page}}])
        } else {
            json!([{"type":"text","text":"finished"}])
        };
        f.messages.queue(
            &json!({"content":content,"usage":{"input_tokens":10,"output_tokens":2}}).to_string(),
        );
        let res = f
            .request(
                MSG,
                &json!({"model":"fixture","max_tokens":20,"messages":messages}).to_string(),
            )
            .header("x-agent-session", "genuine-progress")
            .header("x-agent-node", "researcher")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        messages.push(json!({"role":"assistant","content":content}));
        messages.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":format!(r#"{{"results":["finding {page}"]}}"#)}]}));
    }
    assert_eq!(f.messages.count(), 4);
    assert!(warnings(&f, "genuine-progress").is_empty());
    println!("genuine-progress pages=1,2,3 upstream=4 retry_warnings=0");
}

#[tokio::test]
async fn multi_tool_out_of_order_missing_and_isolated_results() {
    let f = Fixture::prompt_server(&["--warn-tool-retries"]).await;
    let calls = ["alpha beta", "alpha beta cat", "alpha beta dog"]
        .into_iter()
        .enumerate()
        .map(|(i, q)| search(&format!("key{i}"), json!({"q":q})))
        .collect();
    let user = json!({"role":"user","content":"start"});
    post_chat(&f, "s", "r", std::slice::from_ref(&user), chat_reply(calls)).await;
    let result = |i| json!({"role":"tool","tool_call_id":format!("key{i}"),"content":""});
    post_chat(&f, "other", "r", &[result(1)], chat_reply(vec![])).await;
    post_chat(&f, "s", "sibling", &[result(1)], chat_reply(vec![])).await;
    post_chat(&f, "s", "r", &[result(2), result(0)], chat_reply(vec![])).await;
    assert!(warnings(&f, "s").is_empty());
    post_chat(&f, "s", "r", &[result(1)], chat_reply(vec![])).await;
    let w = warnings(&f, "s");
    assert_eq!(w.len(), 1);
    assert_eq!(w[0]["calls"], json!([1, 1, 1]));
    assert_eq!(w[0]["slots_from_end"], json!([2, 1, 0]));
    assert!(warnings(&f, "other").is_empty());
}

#[tokio::test]
async fn ambiguous_provider_ids_do_not_qualify() {
    let f = Fixture::prompt_server(&["--warn-tool-retries"]).await;
    let calls = [
        ("one", "red green"),
        ("duplicate", "red green blue"),
        ("duplicate", "red green yellow"),
        ("four", "red green gray"),
    ]
    .into_iter()
    .map(|(id, q)| search(id, json!({"query":q})))
    .collect();
    post_chat(
        &f,
        "s",
        "r",
        &[json!({"role":"user","content":"start"})],
        chat_reply(calls),
    )
    .await;
    let results = ["one", "duplicate", "four"]
        .map(|id| json!({"role":"tool","tool_call_id":id,"content":r#"{"ok":false}"#}));
    post_chat(&f, "s", "r", &results, chat_reply(vec![])).await;
    assert!(warnings(&f, "s").is_empty());
}

#[tokio::test]
async fn continued_streak_and_reset_after_useful_result() {
    let f = Fixture::prompt_server(&["--warn-tool-retries"]).await;
    let mut messages = vec![json!({"role":"user","content":"start"})];
    for (i, word) in [
        "one", "two", "three", "four", "five", "six", "seven", "eight",
    ]
    .iter()
    .enumerate()
    {
        let id = format!("id{i}");
        let reply = chat_reply(vec![search(
            &id,
            json!({"query":format!("find incident {word}")}),
        )]);
        post_chat(&f, "s", "r", &messages, reply).await;
        assert_eq!(warnings(&f, "s").len(), usize::from(i >= 3));
        messages.push(json!({"role":"tool","tool_call_id":id,"content":if i==4{r#"{"results":["fixed error"]}"#}else{"[]"}}));
    }
    post_chat(&f, "s", "r", &messages, chat_reply(vec![])).await;
    let w = warnings(&f, "s");
    assert_eq!(w.len(), 2);
    assert_eq!(w[1]["calls"], json!([6, 7, 8]));
}
