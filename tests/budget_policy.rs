use scram::{
    database::Database,
    ledger::Quote,
    policy::{Clock, Limits, Scope, Unit},
    state::{Engine, Mode, Reason, Settings},
};
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicU64, Ordering},
};

fn clock(now: u64) -> (Arc<AtomicU64>, Clock) {
    let time = Arc::new(AtomicU64::new(now));
    let source = time.clone();
    (time, Clock::new(move || source.load(Ordering::SeqCst)))
}
fn settings(mode: Mode, limits: Limits) -> Settings {
    Settings {
        budget: 1_000_000,
        mode,
        repeats: 3.try_into().unwrap(),
        limits,
    }
}
fn quote(input: u32, output: u32) -> Quote {
    Quote {
        input,
        max_output: output,
        input_rate: 10,
        output_rate: 20,
    }
}
fn limit(reason: Reason) -> scram::policy::LimitStatus {
    match reason {
        Reason::Limit(hit) => *hit,
        other => panic!("expected a policy limit, got {other:?}"),
    }
}
#[test]
fn session_token_only_charges_inflight_and_reports_current_usage() {
    let engine = Engine::configured(
        settings(
            Mode::Measured,
            Limits {
                unlimited_session_dollars: true,
                session_tokens: Some(5),
                ..Default::default()
            },
        ),
        Clock::default(),
    );
    let a = engine.admit("s", "r", quote(3, 2)).unwrap();
    let b = engine.admit("s", "p", quote(2, 0)).unwrap();
    engine.settle(a, 2, None).unwrap();
    assert_eq!(
        limit(engine.admit("s", "p", quote(0, 0)).unwrap_err().reason).observed,
        Some(5)
    );
    engine.settle(b, 0, None).unwrap();
    let hit = limit(engine.admit("s", "p", quote(0, 0)).unwrap_err().reason);
    assert_eq!(
        (hit.scope, hit.unit, hit.observed),
        (Scope::Session, Unit::Tokens, Some(7))
    );
    assert_eq!(engine.snapshot("s").unwrap().spent, 90);
    assert!(engine.admit("independent", "r", quote(0, 0)).is_ok());
}
#[test]
fn rolling_boundary_restart_and_dashboard_without_any_new_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scram.db");
    let (t, c) = clock(1_000);
    let s = settings(
        Mode::Measured,
        Limits {
            minute_dollars: Some(100),
            minute_tokens: Some(15),
            ..Default::default()
        },
    );
    let db = Database::open(&path).unwrap().with_clock(c.clone());
    db.resume("s", s).unwrap();
    let earlier = db.admit("s", "p", quote(5, 0)).unwrap().unwrap();
    let later = db.admit("s", "p", quote(10, 0)).unwrap().unwrap();
    db.settle("s", earlier, 0, None).unwrap();
    t.store(2_000, Ordering::SeqCst);
    db.settle("s", later, 0, None).unwrap();
    drop(db);
    t.store(32_000, Ordering::SeqCst);
    let db = Database::open(&path).unwrap().with_clock(c.clone());
    let reader = Database::read_only(&path).unwrap().with_clock(c);
    db.resume("s", s).unwrap();
    let blocked = || limit(db.admit("s", "r", quote(1, 0)).unwrap().unwrap_err().reason);
    // The first expiry leaves dollars exactly at the threshold. Both must clear.
    assert_eq!(blocked().retry_after_ms, Some(30_000));
    assert!(
        db.settle("s", later, 0, None)
            .unwrap_err()
            .to_string()
            .contains("already settled")
    );
    let snap = db.inspect("s").unwrap();
    assert_eq!(snap.snapshot.spent, 150);
    assert_eq!(
        snap.policy
            .limits
            .iter()
            .map(|l| l.observed)
            .collect::<Vec<_>>(),
        [Some(150), Some(15)]
    );
    t.store(61_999, Ordering::SeqCst);
    assert_eq!(blocked().retry_after_ms, Some(1));
    let stale = reader
        .dashboard(Default::default(), "s".into(), false)
        .unwrap();
    assert!(stale.policy.limits.iter().any(|s| s.blocked));
    t.store(62_000, Ordering::SeqCst);
    let refreshed = reader.dashboard(stale, "s".into(), false).unwrap();
    assert!(
        refreshed
            .policy
            .limits
            .iter()
            .all(|s| !s.blocked && s.observed == Some(0))
    );
    assert!(db.admit("s", "r", quote(1, 0)).unwrap().is_ok());
    t.store(62_001, Ordering::SeqCst);
    assert!(db.admit("s", "r", quote(1, 0)).unwrap().is_ok());
}
#[test]
fn overlapping_strict_caps_are_atomic_and_reservations_do_not_age() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("s.db");
    let (t, c) = clock(1_000);
    let db = Database::open(&path).unwrap().with_clock(c.clone());
    let limits = Limits {
        session_tokens: Some(20),
        node_dollars: Some(200),
        node_tokens: Some(12),
        minute_tokens: Some(12),
        minute_dollars: Some(200),
        ..Default::default()
    };
    db.resume("s", settings(Mode::Strict, limits)).unwrap();
    let gate = Arc::new(Barrier::new(2));
    let admitted = std::thread::scope(|scope| {
        let handles = ["a", "b"].map(|n| {
            let writer = Database::existing(&path).unwrap().with_clock(c.clone());
            let g = gate.clone();
            scope.spawn(move || {
                g.wait();
                writer.admit("s", n, quote(4, 4)).unwrap()
            })
        });
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let id = *admitted.iter().find_map(|r| r.as_ref().ok()).unwrap();
    assert_eq!(admitted.iter().filter(|r| r.is_ok()).count(), 1);
    t.store(200_000, Ordering::SeqCst);
    let blocked = limit(
        db.admit("s", "smaller", quote(4, 4))
            .unwrap()
            .unwrap_err()
            .reason,
    );
    assert_eq!(blocked.scope, Scope::RollingMinute);
    assert_eq!(blocked.retry_after_ms, None);
    let before = db.inspect("s").unwrap();
    assert_eq!((before.snapshot.open, before.snapshot.reserved), (1, 120));
    assert_eq!(
        before
            .policy
            .limits
            .iter()
            .find(|s| s.scope == Scope::Session)
            .unwrap()
            .reserved,
        8
    );
    // Dollars fit, node tokens do not. No dollars or tokens leak from this refusal.
    assert_eq!(
        limit(
            db.admit("s", "smaller", quote(13, 0))
                .unwrap()
                .unwrap_err()
                .reason
        )
        .unit,
        Unit::Tokens
    );
    let small = db.admit("s", "smaller", quote(4, 0)).unwrap().unwrap();
    db.settle("s", small, 0, None).unwrap();
    db.settle("s", id, 0, None).unwrap();
    drop(db);
    let db = Database::existing(&path).unwrap().with_clock(c);
    assert!(db.settle("s", id, 0, None).is_err());
    let after = db.inspect("s").unwrap();
    assert_eq!((after.snapshot.spent, after.snapshot.reserved), (80, 0));
    assert!(after.policy.limits.iter().all(|s| s.reserved == 0));
    assert_eq!(
        after
            .policy
            .limits
            .iter()
            .find(|s| s.scope == Scope::RollingMinute && s.unit == Unit::Tokens)
            .unwrap()
            .observed,
        Some(8)
    );
    assert_eq!(
        after
            .policy
            .limits
            .iter()
            .filter(|s| s.scope == Scope::Node && s.unit == Unit::Microdollars)
            .map(|s| s.observed.unwrap())
            .sum::<u128>(),
        80
    );
    let denied = limit(
        db.admit("s", "third", quote(5, 0))
            .unwrap()
            .unwrap_err()
            .reason,
    );
    assert_eq!(denied.retry_after_ms, Some(60_000));
    assert!(db.admit("s", "third", quote(4, 0)).unwrap().is_ok());
}
#[test]
fn unknown_tokens_fail_closed_only_in_covering_scopes() {
    let (t, c) = clock(10);
    let db = Database::memory().unwrap().with_clock(c);
    let limits = Limits {
        node_tokens: Some(20),
        minute_tokens: Some(20),
        ..Default::default()
    };
    db.resume("s", settings(Mode::Strict, limits)).unwrap();
    let id = db.admit("s", "r", quote(2, 2)).unwrap().unwrap();
    db.resolve("s", id, 0).unwrap(); // Confirmed cost, unknown tokens, even when unbilled.
    let hit = limit(db.admit("s", "p", quote(1, 0)).unwrap().unwrap_err().reason);
    assert_eq!(
        (hit.observed, hit.unknown_calls, hit.retry_after_ms),
        (None, 1, Some(60_000))
    );
    t.store(60_010, Ordering::SeqCst);
    assert!(db.admit("s", "p", quote(1, 0)).unwrap().is_ok());
    let hit = limit(db.admit("s", "r", quote(1, 0)).unwrap().unwrap_err().reason);
    assert_eq!(
        (hit.scope, hit.observed, hit.retry_after_ms),
        (Scope::Node, None, None)
    );
    assert_eq!(db.inspect("s").unwrap().policy.unknown_token_calls, 1);
}
#[test]
fn node_dollars_and_tokens_can_disagree() {
    let engine = Engine::configured(
        settings(
            Mode::Strict,
            Limits {
                node_dollars: Some(20),
                node_tokens: Some(10),
                ..Default::default()
            },
        ),
        Clock::default(),
    );
    let hit = limit(engine.admit("s", "a", quote(1, 1)).unwrap_err().reason);
    assert_eq!(hit.unit, Unit::Microdollars);
    let free = Quote {
        input_rate: 0,
        output_rate: 0,
        ..quote(10, 1)
    };
    assert_eq!(
        limit(engine.admit("s", "a", free).unwrap_err().reason).unit,
        Unit::Tokens
    );
    engine.admit("s", "a", quote(2, 0)).unwrap();
    engine.admit("s", "b", quote(2, 0)).unwrap();
}

#[test]
fn legacy_resolution_remains_unknown_and_legacy_settings_stay_immutable() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("legacy.db");
    let s = settings(Mode::Strict, Limits::default());
    let db = Database::open(&path).unwrap();
    db.resume("legacy", s).unwrap();
    let turn = db.admit("legacy", "r", quote(1, 5)).unwrap().unwrap();
    db.resolve("legacy", turn, 30).unwrap();
    drop(db);
    // Restore the previous milestone's serialized shape, including the
    // authoritative count of operator resolutions with unknown token usage.
    let sql = rusqlite::Connection::open(&path).unwrap();
    sql.execute_batch("UPDATE sessions SET settings=json_remove(settings,'$.limits'),state=json_remove(state,'$.last_refusal','$.window','$.nodes.r.spent','$.nodes.r.held')").unwrap();
    drop(sql);
    let db = Database::existing(&path).unwrap();
    db.resume("legacy", s).unwrap();
    let view = db.inspect("legacy").unwrap();
    assert_eq!(view.policy.unknown_token_calls, 1);
    assert_eq!(view.snapshot.spent, 30);
    assert!(
        db.resume(
            "legacy",
            settings(
                Mode::Strict,
                Limits {
                    session_tokens: Some(5),
                    ..Default::default()
                }
            )
        )
        .is_err()
    );

    // A cap-bearing session preserves that same unknown on reopen.
    let active = settings(
        Mode::Strict,
        Limits {
            session_tokens: Some(5),
            ..Default::default()
        },
    );
    db.resume("active", active).unwrap();
    let turn = db.admit("active", "r", quote(1, 4)).unwrap().unwrap();
    db.resolve("active", turn, 30).unwrap();
    drop(db);
    let db = Database::existing(&path).unwrap();
    let hit = limit(
        db.admit("active", "planner", quote(0, 0))
            .unwrap()
            .unwrap_err()
            .reason,
    );
    assert_eq!(
        (hit.scope, hit.observed, hit.unknown_calls),
        (Scope::Session, None, 1)
    );
}
