use rusqlite::Connection;
use scram::{
    database::Database,
    detector::{Tool, WINDOW},
    ledger::Quote,
    state::{Mode, Reason, Settings},
};
use std::{
    env,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Barrier},
    thread,
};

fn settings() -> Settings {
    Settings {
        limits: Default::default(),
        budget: 100_000,
        mode: Mode::Strict,
        repeats: 3.try_into().unwrap(),
    }
}
fn quote() -> Quote {
    Quote {
        input: 10,
        max_output: 30,
        input_rate: 1000,
        output_rate: 2000,
    }
}
fn open(path: &Path) -> Database {
    let db = Database::open(path).unwrap();
    db.resume("s", settings()).unwrap();
    db
}
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite");
    (dir, path)
}
fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scram"))
        .args(args)
        .output()
        .unwrap()
}
fn success(args: &[&str]) -> String {
    let out = cli(args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn abrupt_exit_keeps_committed_allowance() {
    const CHILD: &str = "SCRAM_TEST_CRASH_PATH";
    if let Some(path) = env::var_os(CHILD) {
        let db = open(Path::new(&path));
        assert_eq!(db.admit("s", "r", quote()).unwrap().unwrap(), 1);
        // Bypass destructors, including SQLite connection cleanup/checkpointing.
        std::process::exit(73);
    }
    let (_dir, path) = fixture();
    let status = Command::new(env::current_exe().unwrap())
        .args(["--exact", "abrupt_exit_keeps_committed_allowance"])
        .env(CHILD, &path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let db = open(&path);
    assert_eq!(
        db.inspect("s").unwrap().unresolved,
        vec![(1, "r".into(), 70_000)]
    );
    let blocked = db.admit("s", "sibling", quote()).unwrap().unwrap_err();
    assert_eq!(
        blocked.reason,
        Reason::Reservation {
            open: 70_000,
            requested: 70_000
        }
    );
}

#[test]
fn settlement_replay_after_reopen_charges_once() {
    let (_dir, path) = fixture();
    let db = open(&path);
    let id = db.admit("s", "r", quote()).unwrap().unwrap();
    let expected = db.settle("s", id, 0, None).unwrap();
    drop(db);
    let db = open(&path);
    assert!(
        db.settle("s", id, 0, None)
            .unwrap_err()
            .to_string()
            .contains("already settled")
    );
    assert_eq!(expected.spent, 10_000);
    assert_eq!(db.inspect("s").unwrap().snapshot, expected);
    let persisted: String = Connection::open(&path)
        .unwrap()
        .query_row("SELECT state FROM sessions", [], |r| r.get(0))
        .unwrap();
    let state: serde_json::Value = serde_json::from_str(&persisted).unwrap();
    assert_eq!(state["nodes"]["r"]["calls"], 1);
    assert_eq!(
        state["nodes"]["r"]["usage"],
        serde_json::json!({"input":10,"output":0})
    );
}

#[test]
fn matching_turns_and_trip_survive_restarts() {
    let (_dir, path) = fixture();
    let turn = |db: &Database| {
        let id = db.admit("s", "r", quote()).unwrap().unwrap();
        db.settle(
            "s",
            id,
            0,
            Some(Tool {
                name: "search".into(),
                args: serde_json::json!({"q":"x"}),
            }),
        )
        .unwrap();
        id
    };
    let db = open(&path);
    let first = turn(&db);
    let second = turn(&db);
    drop(db);
    let db = open(&path);
    let third = turn(&db);
    drop(db);
    let db = open(&path);
    let trip = Reason::ToolLoop {
        node: "r".into(),
        turns: vec![first, second, third],
    };
    assert_eq!(
        db.admit("s", "planner", quote())
            .unwrap()
            .unwrap_err()
            .reason,
        trip
    );
    db.resume("other", settings()).unwrap();
    assert!(db.admit("other", "r", quote()).unwrap().is_ok());
}

#[test]
fn independent_writers_serialize_budget_check() {
    let (_dir, path) = fixture();
    let writers = [open(&path), open(&path)];
    let gate = Arc::new(Barrier::new(2));
    let admitted = thread::scope(|s| {
        let handles = writers
            .iter()
            .map(|db| {
                let gate = gate.clone();
                s.spawn(move || {
                    gate.wait();
                    db.admit("s", "r", quote()).unwrap().is_ok()
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|h| usize::from(h.join().unwrap()))
            .sum::<usize>()
    });
    assert_eq!(admitted, 1);
    let view = writers[0].inspect("s").unwrap();
    assert_eq!((view.snapshot.reserved, view.unresolved.len()), (70_000, 1));
}

#[test]
fn failed_state_write_rolls_back_admission_and_settlement() {
    let (_dir, path) = fixture();
    let db = open(&path);
    let sql = Connection::open(&path).unwrap();
    let fault = "CREATE TRIGGER fail_save BEFORE UPDATE ON sessions BEGIN SELECT RAISE(ABORT,'injected failure'); END;";
    sql.execute_batch(fault).unwrap();
    assert!(
        db.admit("s", "r", quote())
            .unwrap_err()
            .to_string()
            .contains("injected failure")
    );
    let clean = db.inspect("s").unwrap();
    assert_eq!(
        (
            clean.snapshot.spent,
            clean.snapshot.reserved,
            clean.snapshot.open
        ),
        (0, 0, 0)
    );
    assert!(clean.unresolved.is_empty());
    sql.execute_batch("DROP TRIGGER fail_save").unwrap();
    let id = db.admit("s", "r", quote()).unwrap().unwrap();
    sql.execute_batch(fault).unwrap();
    assert!(db.settle("s", id, 2, None).is_err());
    let held = db.inspect("s").unwrap();
    assert_eq!(
        (
            held.snapshot.spent,
            held.snapshot.reserved,
            held.unresolved.len()
        ),
        (0, 70_000, 1)
    );
    sql.execute_batch("DROP TRIGGER fail_save").unwrap();
    assert_eq!(db.settle("s", id, 2, None).unwrap().spent, 14_000);
}

#[test]
fn inspect_and_resolve_from_cli_with_a_live_writer() {
    let (_dir, path) = fixture();
    let p = path.to_str().unwrap();
    let inspect = ["inspect", "--db", p, "--session", "s"];
    assert!(!cli(&inspect).status.success());
    assert!(!path.exists());
    let db = open(&path);
    db.admit("s", "r", quote()).unwrap().unwrap();
    let sql = Connection::open(&path).unwrap();
    sql.execute_batch("BEGIN IMMEDIATE").unwrap();
    let view = success(&inspect);
    assert!(view.contains("outstanding=$0.070000 available=$0.030000"));
    assert!(view.contains("call=1 node=r reservation=$0.070000"));
    sql.execute_batch("ROLLBACK").unwrap();
    let mut resolve = [
        "resolve",
        "--db",
        p,
        "--session",
        "s",
        "--call",
        "1",
        "--actual-cost",
        "0",
    ];
    assert!(success(&resolve).contains("replay=false provider_tokens=unknown"));
    assert!(success(&resolve).contains("replay=true"));
    resolve[8] = "0.01";
    let conflict = cli(&resolve);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("conflicting resolution"));
    assert!(
        success(&inspect).contains("settled=$0.000000 outstanding=$0.000000 available=$0.100000")
    );
    let has_audit_record: bool = sql
        .query_row(
            "SELECT status='resolved' AND actual_cost='0' AND output_tokens IS NULL
         AND completed_at IS NOT NULL FROM calls WHERE id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(has_audit_record);
    db.admit("s", "r", quote()).unwrap().unwrap();
    resolve[6] = "2";
    resolve[8] = "0.11";
    assert!(success(&resolve).contains("exceeds reservation by $0.040000"));
    assert_eq!(db.inspect("s").unwrap().snapshot.spent, 110_000);
    assert!(db.admit("s", "r", quote()).unwrap().is_err());
}
#[test]
fn conflicting_session_settings_are_diagnosed() {
    let (_dir, path) = fixture();
    let db = open(&path);
    for changed in [
        Settings {
            budget: 1,
            ..settings()
        },
        Settings {
            mode: Mode::Measured,
            ..settings()
        },
        Settings {
            repeats: 1.try_into().unwrap(),
            ..settings()
        },
    ] {
        let msg = db.resume("s", changed).unwrap_err().to_string();
        assert!(
            msg.contains("session s settings conflict")
                && msg.contains("stored")
                && msg.contains("requested")
        );
    }
    assert_eq!(db.inspect("s").unwrap().settings, settings());
}
#[test]
fn cli_accepts_window_boundary_and_rejects_out_of_range() {
    for n in [0, WINDOW + 1] {
        let result = cli(&["--mock", "--max-tool-repeats", &n.to_string()]);
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains(&format!("1..={WINDOW}")));
    }
    success(&["--mock", "--max-tool-repeats", &WINDOW.to_string()]);
}

#[test]
fn two_processes_share_one_reservation_budget() {
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    const CHILD: &str = "SCRAM_TEST_WRITER_DB";
    if let Some(path) = env::var_os(CHILD) {
        let db = Database::existing(Path::new(&path)).unwrap();
        std::fs::write(env::var_os("SCRAM_TEST_READY").unwrap(), []).unwrap();
        std::io::stdin().read_exact(&mut [0u8]).unwrap();
        let admitted = db.admit("s", "r", quote()).unwrap().is_ok();
        std::process::exit(if admitted { 70 } else { 71 });
    }
    let (dir, path) = fixture();
    let db = open(&path);
    let mut writers = Vec::new();
    let mut ready = Vec::new();
    for n in 0..2 {
        let flag = dir.path().join(n.to_string());
        writers.push(
            Command::new(env::current_exe().unwrap())
                .args(["--exact", "two_processes_share_one_reservation_budget"])
                .env(CHILD, &path)
                .env("SCRAM_TEST_READY", &flag)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        ready.push(flag);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.iter().all(|p| p.exists()) {
        assert!(
            Instant::now() < deadline,
            "writers failed to reach admission barrier"
        );
        thread::sleep(Duration::from_millis(5));
    }
    for writer in &mut writers {
        writer.stdin.take().unwrap().write_all(b"x").unwrap();
    }
    let mut exits: Vec<_> = writers
        .iter_mut()
        .map(|w| w.wait().unwrap().code().unwrap())
        .collect();
    exits.sort();
    assert_eq!(exits, [70, 71]);
    let state = db.inspect("s").unwrap();
    assert_eq!(
        (
            state.snapshot.spent,
            state.snapshot.reserved,
            state.unresolved.len()
        ),
        (0, 70_000, 1)
    );
}

#[test]
fn report_reads_committed_ledger_with_an_active_writer_and_missing_optional_tables() {
    let (_dir, path) = fixture();
    let db = open(&path);
    let resolved = db.admit("s", "researcher", quote()).unwrap().unwrap();
    db.resolve("s", resolved, 4500).unwrap();
    let unresolved = db.admit("s", "planner", quote()).unwrap().unwrap();
    let mut writer = Connection::open(&path).unwrap();
    writer.execute_batch("DROP TABLE dashboard_events; DROP TABLE semantic_warnings; DROP TABLE retry_warnings; DROP TABLE prompt_events;").unwrap();
    let tx = writer.transaction().unwrap();
    tx.execute(
        "UPDATE calls SET actual_cost='999999' WHERE id=?1",
        [resolved as i64],
    )
    .unwrap();
    let args = [
        "report",
        "--db",
        path.to_str().unwrap(),
        "--session",
        "s",
        "--format",
        "json",
    ];
    let text = success(&args);
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["settled_microdollars"], 4500);
    assert_eq!(report["status"], "open");
    assert_eq!(report["nodes"]["researcher"]["settled_microdollars"], 4500);
    assert_eq!(report["outstanding_microdollars"], 70000);
    assert_eq!(
        report["nodes"]["planner"]["outstanding_microdollars"],
        70000
    );
    assert_eq!(report["unresolved_calls"], serde_json::json!([unresolved]));
    assert_eq!(report["usage"]["unknown_input_calls"], 1);
    assert_eq!(report["usage"]["unknown_output_calls"], 1);
    assert!(report["calls"][0]["input_tokens"].is_null());
    assert_eq!(
        report["prevention"]["admission_history"],
        "no retained feed"
    );
    assert_eq!(report["prevention"]["prompt_history_available"], false);
    assert_eq!(success(&args), text);
    tx.rollback().unwrap();
}

#[test]
fn report_rejects_missing_path_and_unknown_session() {
    let (_dir, path) = fixture();
    let args = [
        "report",
        "--db",
        path.to_str().unwrap(),
        "--session",
        "missing",
    ];
    let out = cli(&args);
    assert!(!out.status.success());
    assert!(!path.exists());
    let _db = open(&path);
    let out = cli(&args);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("unknown session missing")
    );
}

#[test]
fn report_counts_retained_admissions_and_durable_prompt_refusals_once() {
    let (_dir, path) = fixture();
    let db = open(&path);
    let big = Quote {
        max_output: 200,
        ..quote()
    };
    for _ in 0..70 {
        assert!(db.admit("s", "planner", big).unwrap().is_err());
    }
    let writer = Connection::open(&path).unwrap();
    writer.execute("INSERT INTO prompt_events(session,kind,metadata) VALUES('s','prompt_refusal',?1)",[r#"{"node":"planner","code":"prompt_limit_exceeded","observed":4,"cap":3,"method":"estimate","prompt":"must-stay-private"}"#]).unwrap();
    writer.execute("INSERT INTO dashboard_events(session,description) VALUES('s','REFUSED prompt planner')",[]).unwrap();
    writer
        .execute(
            "DELETE FROM dashboard_events WHERE seq=(SELECT MIN(seq) FROM dashboard_events)",
            [],
        )
        .unwrap();
    let raw = success(&[
        "report",
        "--db",
        path.to_str().unwrap(),
        "--session",
        "s",
        "--format",
        "json",
    ]);
    assert!(!raw.contains("must-stay-private"));
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["prevention"]["recorded_blocked_requests"], 64);
    assert_eq!(
        v["prevention"]["prompt_refusals"].as_array().unwrap().len(),
        1
    );
    assert_eq!(v["calls"], serde_json::json!([]));
    assert_eq!(v["status"], "open");
}

#[test]
fn report_shows_node_and_rolling_limits_at_their_scopes() {
    let (_dir, path) = fixture();
    let db = Database::open(&path).unwrap();
    for session in ["node", "minute"] {
        let mut config = settings();
        config.mode = Mode::Measured;
        if session == "node" {
            config.limits.node_tokens = Some(4);
        } else {
            config.limits.minute_tokens = Some(4);
        }
        db.resume(session, config).unwrap();
        let turn = db
            .admit_http(session, "researcher", quote())
            .unwrap()
            .unwrap();
        db.finish_usage(
            session,
            turn,
            Some((3, "estimated-input/reported-output", Some(2500))),
            1,
            vec![],
            (None, None),
        )
        .unwrap();
        assert!(db.admit(session, "researcher", quote()).unwrap().is_err());
        let report = serde_json::to_value(db.report(session).unwrap()).unwrap();
        assert_eq!(report["status"], "open");
        assert_eq!(
            report["prevention"]["admissions"][0]["scope"],
            if session == "node" {
                "node"
            } else {
                "rolling_minute"
            }
        );
        assert_eq!(
            report["usage"]["calls_by_usage_source"]["estimated-input/reported-output"],
            1
        );
        assert_eq!(report["nodes"]["researcher"]["mean_latency_us"], 2500.0);
        assert!(report["nodes"]["researcher"]["mean_ttft_us"].is_null());
    }
}

#[test]
fn report_identifies_settled_trigger_and_refused_follow_up() {
    let (_dir, path) = fixture();
    let path = path.to_str().unwrap();
    success(&[
        "--mock",
        "--db",
        path,
        "--session",
        "demo",
        "--budget",
        "1.00",
        "--max-tool-repeats",
        "3",
    ]);
    let md = success(&["report", "--db", path, "--session", "demo"]);
    for expected in [
        "Turn 4 (researcher) settled",
        "Matching turns [2, 3, 4]",
        "planner × 1 after the trip",
        "$0.105000 settled",
    ] {
        assert!(md.contains(expected), "{md}");
    }
    assert!(!md.contains("circuit breakers"));
}
