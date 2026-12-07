use super::*;

fn restart(f: &mut Fixture, extra: &str, args: &[&str]) {
    drop(f._server.take());
    let config = f._dir.path().join("routes.toml");
    let mut raw = std::fs::read_to_string(&config).unwrap();
    raw.push_str(extra);
    std::fs::write(&config, raw).unwrap();
    let (server, url) = launch_cli(&config, &f.path, args);
    f._server = Some(server);
    f.url = url;
}
async fn call(
    f: &Fixture,
    route: &str,
    model: &str,
    node: &str,
    reply: Value,
) -> reqwest::Response {
    let fake = if route == CHAT { &f.chat } else { &f.messages };
    fake.queue(&reply.to_string());
    let mut b: Value = serde_json::from_str(if route == CHAT { BODY } else { ANTH }).unwrap();
    b["model"] = model.into();
    f.request(route, &b.to_string())
        .header("x-agent-node", node)
        .send()
        .await
        .unwrap()
}
fn chat(input: u32, output: u32, cached: u32) -> Value {
    json!({"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":input,"completion_tokens":output,"prompt_tokens_details":{"cached_tokens":cached}}})
}
fn view(f: &Fixture) -> Value {
    serde_json::to_value(
        Database::read_only(&f.path)
            .unwrap()
            .report("default")
            .unwrap(),
    )
    .unwrap()
}
#[tokio::test]
async fn fractional_restart_replay_and_exact_budget() {
    let args = ["--budget", "0.000003"];
    let mut f = Fixture::prompt_server(&args).await;
    restart(
        &mut f,
        "\n[targets.chat.models.synthetic]\ninput_usd_per_million='0.15'\noutput_usd_per_million='0'\n",
        &args,
    );
    for i in 0..20 {
        let node = if i % 2 == 0 { "researcher" } else { "planner" };
        assert_eq!(
            call(&f, CHAT, "synthetic", node, chat(1, 0, 0))
                .await
                .status(),
            200
        );
        if i == 9 {
            assert!(f.inspect("default").contains("settled=$0.0000015"));
            println!(
                "10 calls before restart: {}",
                f.inspect("default").lines().nth(1).unwrap()
            );
            restart(&mut f, "", &args);
            println!(
                "10 calls after reopen: {}",
                f.inspect("default").lines().nth(1).unwrap()
            );
            let db = Database::existing(&f.path).unwrap();
            assert!(
                db.settle_usage("default", 10, Some((1, "provider-reported")), 0, vec![])
                    .is_err()
            );
            let report = view(&f);
            assert_eq!(report["submicro_picos"], 500000);
            assert_eq!(report["nodes"]["planner"]["submicro_picos"], 750000);
        }
    }
    println!("20 calls: {}", f.inspect("default").lines().nth(1).unwrap());
    let report = view(&f);
    assert_eq!(report["settled_microdollars"], 3);
    assert_eq!(report["submicro_picos"], 0);
    for node in ["researcher", "planner"] {
        assert_eq!(report["nodes"][node]["settled_microdollars"], 1);
        assert_eq!(report["nodes"][node]["submicro_picos"], 500000);
    }
    let dashboard = Database::read_only(&f.path)
        .unwrap()
        .dashboard(Default::default(), "default".into(), true)
        .unwrap();
    assert_eq!((dashboard.spent, dashboard.submicro_picos), (3, 0));
    assert_eq!(
        (
            dashboard.nodes["planner"].cost,
            dashboard.nodes["planner"].submicro_picos
        ),
        (1, 500000)
    );
    assert_eq!(report["calls"][0]["cost_picodollars"], 150000);
    assert_eq!(
        call(&f, CHAT, "synthetic", "planner", chat(1, 0, 0))
            .await
            .status(),
        429
    );
    assert_eq!(f.chat.count(), 20);
}

#[tokio::test]
async fn catalog_cache_simulation_and_unpriceable_components() {
    let mut f = Fixture::prompt_server(&[]).await;
    restart(
        &mut f,
        "\n[targets.chat.models.local-test]\npricing_profile='gpt-4.1-mini-2025-04-14'\n",
        &[],
    );
    assert_eq!(
        call(&f, CHAT, "local-test", "planner", chat(10, 2, 5))
            .await
            .status(),
        200
    );
    let seen: Value = serde_json::from_slice(&f.chat.seen.lock().unwrap()[0].2).unwrap();
    assert_eq!(seen["model"], "local-test");
    let inspected = Command::new(env!("CARGO_BIN_EXE_scram"))
        .args([
            "inspect",
            "--db",
            f.path.to_str().unwrap(),
            "--session",
            "default",
            "--call",
            "1",
        ])
        .output()
        .unwrap();
    assert!(inspected.status.success());
    let v: Value = serde_json::from_slice(&inspected.stdout).unwrap();
    println!("simulated inspect {}", v);
    assert_eq!(v["cost_picodollars"], 5700000);
    assert_eq!(v["pricing"]["origin"], "simulation");
    let model = "claude-haiku-4-5-20251001";
    let mut msg = json!({"content":[],"usage":{"input_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":6,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":2},"output_tokens":2}});
    assert_eq!(
        call(&f, MSG, model, "researcher", msg.clone())
            .await
            .status(),
        200
    );
    let db = Database::read_only(&f.path).unwrap();
    let anthro = db.inspect_call("default", 2).unwrap();
    assert_eq!(anthro["input_tokens"], 14);
    assert_eq!(anthro["cost_picodollars"], 24300000);
    assert_eq!(anthro["pricing"]["origin"], "catalog");
    msg["usage"]
        .as_object_mut()
        .unwrap()
        .remove("cache_creation");
    assert_eq!(call(&f, MSG, model, "researcher", msg).await.status(), 200);
    let v = db.inspect_call("default", 3).unwrap();
    assert_eq!(v["status"], "open");
    assert!(
        v["interruption_reason"]
            .as_str()
            .unwrap()
            .contains("duration")
    );
    assert!(v["cost_picodollars"].is_null());
    let report = view(&f);
    assert_eq!(report["settled_microdollars"], 30);
    assert_eq!(report["unresolved_calls"], json!([3]));
}

#[tokio::test]
async fn explicit_zero_overrides_catalog_and_unknown_fails_before_dispatch() {
    let mut f = Fixture::prompt_server(&[]).await;
    restart(
        &mut f,
        "\n[targets.chat.models.'gpt-4.1-mini-2025-04-14']\ninput=0\noutput=0\n",
        &[],
    );
    assert_eq!(
        call(&f, CHAT, "gpt-4.1-mini-2025-04-14", "n", chat(10, 2, 5))
            .await
            .status(),
        200
    );
    let report = view(&f);
    assert_eq!(report["calls"][0]["pricing"]["origin"], "override");
    assert_eq!(report["calls"][0]["cost_picodollars"], 0);
    let bad = call(
        &f,
        CHAT,
        "gpt-4.1-mini-2025-04-14-extra",
        "n",
        chat(1, 0, 0),
    )
    .await;
    assert_eq!(bad.status(), 400);
    assert_eq!(
        bad.json::<Value>().await.unwrap()["error"]["code"],
        "unpriced_model"
    );
    assert_eq!(f.chat.count(), 1);
}

#[tokio::test]
async fn legacy_inflight_and_legacy_route_keep_flat_costs() {
    let mut f = Fixture::prompt_server(&[]).await;
    drop(f._server.take());
    // Reproduce the pre-pricing session and call JSON, including an in-flight
    // quote. The new server has no model metadata from which to reprice it.
    let sql = rusqlite::Connection::open(&f.path).unwrap();
    let settings = json!({"budget":1000000,"mode":"Measured","repeats":3});
    let state = json!({"ledger":{"spent":140,"reserved":0},"nodes":{"default":{"calls":2,"usage":{"input":10,"output":2},"unknown_usage_calls":0,"detector":[]}},"trip":null,"open":1});
    sql.execute(
        "INSERT INTO sessions VALUES('default',?1,?2)",
        [settings.to_string(), state.to_string()],
    )
    .unwrap();
    let mut admission = json!({"node":"default","quote":{"input":10,"max_output":100,"input_rate":10,"output_rate":20},"reservation":0,"http":{"source":"provider-reported","input":10,"unresolved_reason":null}});
    sql.execute("INSERT INTO calls(session,admission,status,actual_cost,output_tokens) VALUES('default',?1,'settled','140',2)",[admission.to_string()]).unwrap();
    admission["http"] = json!({"source":"unresolved","input":null,"unresolved_reason":"admitted"});
    sql.execute(
        "INSERT INTO calls(session,admission) VALUES('default',?1)",
        [admission.to_string()],
    )
    .unwrap();
    drop(sql);
    restart(&mut f, "", &[]);
    let db = Database::existing(&f.path).unwrap();
    db.settle_usage("default", 2, Some((10, "provider-reported")), 2, vec![])
        .unwrap();
    assert_eq!(
        call(&f, CHAT, "fixture", "default", chat(10, 2, 5))
            .await
            .status(),
        200
    );
    let r = view(&f);
    assert_eq!(r["settled_microdollars"], 420);
    assert_eq!(r["nodes"]["default"]["settled_microdollars"], 420);
    assert!(r["calls"][0].get("pricing").is_none());
    assert_eq!(r["calls"][2]["pricing"]["origin"], "override");
}

#[tokio::test]
async fn streams_price_final_normalized_cache_usage() {
    let f = Fixture::prompt_server(&[]).await;
    for (route, model, wire, expected) in [
        (
            CHAT,
            "gpt-4.1-mini-2025-04-14",
            format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[],"usage":chat(10,2,5)["usage"]})
            ),
            5700000,
        ),
        (
            MSG,
            "claude-haiku-4-5-20251001",
            format!(
                "event: message_start\ndata: {}\n\nevent: message_delta\ndata: {}\n\nevent: message_stop\ndata: {}\n\n",
                json!({"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":6,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":2}}}}),
                json!({"type":"message_delta","usage":{"output_tokens":2}}),
                json!({"type":"message_stop"})
            ),
            24300000,
        ),
    ] {
        let fake = if route == CHAT { &f.chat } else { &f.messages };
        fake.streams
            .lock()
            .unwrap()
            .push_back(axum::body::Body::from(wire));
        let mut body: Value =
            serde_json::from_str(if route == CHAT { BODY } else { ANTH }).unwrap();
        body["model"] = model.into();
        body["stream"] = true.into();
        let res = f.request(route, &body.to_string()).send().await.unwrap();
        let id = res.headers()["x-scram-call-id"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(res.status(), 200);
        assert!(!res.bytes().await.unwrap().is_empty());
        let info = Database::read_only(&f.path)
            .unwrap()
            .inspect_call("default", id)
            .unwrap();
        assert_eq!(info["cost_picodollars"], expected, "{info}");
    }
}

#[tokio::test]
async fn saved_admission_prices_survive_route_replacement() {
    let mut f = Fixture::prompt_server(&[]).await;
    restart(
        &mut f,
        "\n[targets.chat.models.local]\npricing_profile='gpt-4.1-mini-2025-04-14'\n",
        &[],
    );
    let response_gate = Arc::new(Notify::new());
    f.chat.reply(
        StatusCode::OK,
        &chat(10, 2, 5).to_string(),
        Some(response_gate.clone()),
    );
    let body = BODY.replace("fixture", "local");
    let req = f.request(CHAT, &body);
    let task = tokio::spawn(async move { req.send().await.unwrap() });
    f.chat.received.notified().await;
    let before = Database::read_only(&f.path)
        .unwrap()
        .inspect_call("default", 1)
        .unwrap();
    assert_eq!(before["status"], "open");
    assert_eq!(before["pricing"]["origin"], "simulation");

    // A second process opens the same ledger with a different route schedule.
    let path = f._dir.path().join("routes.toml");
    let raw = std::fs::read_to_string(&path).unwrap().replace(
        "pricing_profile='gpt-4.1-mini-2025-04-14'",
        "input=0\noutput=0",
    );
    std::fs::write(&path, raw).unwrap();
    let (_second, url) = launch_cli(&path, &f.path, &[]);
    response_gate.notify_one();
    assert_eq!(task.await.unwrap().status(), 200);
    f.url = url;
    assert_eq!(
        call(&f, CHAT, "local", "planner", chat(10, 2, 5))
            .await
            .status(),
        200
    );
    let report = view(&f);
    assert_eq!(report["calls"][0]["pricing"], before["pricing"]);
    assert_eq!(report["calls"][0]["cost_picodollars"], 5700000);
    assert_eq!(report["calls"][1]["cost_picodollars"], 0);
}
