use scram::{
    detector::{Tool, WINDOW},
    ledger::{Quote, Usage, parse_dollars},
    state::{Engine, Mode, Reason, SettlementError},
};
use std::{
    sync::{Arc, Barrier},
    thread,
};

fn engine(budget: u128, mode: Mode) -> Engine {
    Engine::new(budget, mode, 3.try_into().unwrap())
}
fn quote(input: u32, max_output: u32) -> Quote {
    Quote {
        input,
        max_output,
        input_rate: 1000,
        output_rate: 2000,
    }
}
fn race(engine: &Engine, q: Quote) -> Vec<Result<u64, scram::state::Blocked>> {
    let gate = Arc::new(Barrier::new(2));
    thread::scope(|scope| {
        let handles: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|node| {
                let gate = gate.clone();
                scope.spawn(move || {
                    gate.wait();
                    engine.admit("s", node, q)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

#[test]
fn measured_concurrent_calls_finish_across_exact_boundary() {
    let e = engine(70_000, Mode::Measured);
    let ids: Vec<_> = race(&e, quote(10, 30))
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_ne!(ids[0], ids[1]);
    assert_eq!(e.snapshot("s").unwrap().open, 2);
    assert_eq!(e.settle(ids[0], 30, None).unwrap().spent, 70_000);
    let blocked = e.admit("s", "c", quote(1, 0)).unwrap_err();
    assert_eq!(
        (blocked.session.as_str(), blocked.reason, blocked.spent),
        ("s", Reason::Budget, 70_000)
    );
    assert_eq!(e.settle(ids[1], 10, None).unwrap().spent, 100_000);
    assert_eq!(
        e.usage("s", "b"),
        Some(Usage {
            input: 10,
            output: 10
        })
    );
}

#[test]
fn strict_concurrent_reservations_allow_only_one() {
    let e = engine(100_000, Mode::Strict);
    let results = race(&e, quote(10, 30));
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let block = results.into_iter().find_map(Result::err).unwrap();
    assert_eq!(
        block.reason,
        Reason::Reservation {
            open: 70_000,
            requested: 70_000
        }
    );
    // Smaller call fits exactly even with the first reservation still open.
    e.admit("s", "small", quote(10, 10)).unwrap();
    assert_eq!(e.snapshot("s").unwrap().reserved, 100_000);
}

#[test]
fn strict_releases_unused_reserve_and_charges_once() {
    let e = engine(100_000, Mode::Strict);
    let id = e.admit("s", "n", quote(10, 45)).unwrap();
    let state = e.settle(id, 5, None).unwrap();
    assert_eq!((state.spent, state.reserved, state.open), (20_000, 0, 0));
    assert_eq!(e.settle(id, 5, None), Err(SettlementError::AlreadySettled));
    assert_eq!(e.snapshot("s"), Some(state));
    assert_eq!(
        e.usage("s", "n"),
        Some(Usage {
            input: 10,
            output: 5
        })
    );
    e.admit("s", "n", quote(0, 40)).unwrap();
}

#[test]
fn interrupted_dispatcher_leaves_unknown_usage_reserved() {
    let e = engine(70_000, Mode::Strict);
    let dispatcher = e.clone();
    let id = dispatcher.admit("s", "n", quote(10, 30)).unwrap();
    drop(dispatcher);
    assert_eq!(
        e.settle(id, 31, None),
        Err(SettlementError::OutputLimitExceeded)
    );
    let state = e.snapshot("s").unwrap();
    assert_eq!((state.spent, state.reserved, state.open), (0, 70_000, 1));
    assert!(e.admit("s", "n", quote(1, 0)).is_err());
}

fn turn(e: &Engine, session: &str, node: &str, name: &str, args: &str) -> u64 {
    let id = e.admit(session, node, quote(0, 0)).unwrap();
    e.settle(
        id,
        0,
        Some(Tool {
            name: name.into(),
            args: serde_json::from_str(args).unwrap(),
        }),
    )
    .unwrap();
    id
}
#[test]
fn canonical_arguments_trip_only_on_third_match() {
    let e = engine(1, Mode::Measured);
    let a = r#"{"q":"a b","filters":{"ids":[1,2],"on":true}}"#;
    let b = r#"{ "filters": { "on":true, "ids":[1, 2]}, "q": "a b"}"#;
    let first = turn(&e, "s", "r", "search_docs", a);
    turn(&e, "s", "r", "search_docs", &a.replace("[1,2]", "[2,1]"));
    turn(&e, "s", "r", "search_docs", &a.replace("a b", "a  b"));
    turn(&e, "s", "r", "lookup", a);
    let second = turn(&e, "s", "r", "search_docs", b);
    turn(&e, "s", "sibling", "search_docs", b);
    turn(&e, "other", "r", "search_docs", a);
    let third = turn(&e, "s", "r", "search_docs", a);
    let blocked = e.admit("s", "sibling", quote(0, 0)).unwrap_err();
    assert_eq!(
        blocked.reason,
        Reason::ToolLoop {
            node: "r".into(),
            turns: vec![first, second, third]
        }
    );
    turn(&e, "other", "r", "search_docs", a);
}

#[test]
fn history_evicts_by_completed_tool_calls() {
    let e = engine(1, Mode::Measured);
    turn(&e, "s", "r", "target", "{}");
    for i in 0..WINDOW {
        turn(&e, "s", "r", "filler", &i.to_string());
    }
    let first = turn(&e, "s", "r", "target", "{}");
    for _ in 0..WINDOW {
        let id = e.admit("s", "r", quote(0, 0)).unwrap();
        e.settle(id, 0, None).unwrap();
    }
    let second = turn(&e, "s", "r", "target", "{}");
    let third = turn(&e, "s", "r", "target", "{}");
    assert_eq!(
        e.snapshot("s").unwrap().trip,
        Some(Reason::ToolLoop {
            node: "r".into(),
            turns: vec![first, second, third]
        })
    );
}

#[test]
fn dollars_are_exact_and_validated() {
    assert_eq!(parse_dollars("1.000001"), Some(1_000_001));
    for invalid in [
        "-1",
        "NaN",
        "",
        "1e2",
        "0.0000001",
        "1.2.3",
        "340282366920938463463374607431768211456",
    ] {
        assert_eq!(parse_dollars(invalid), None);
    }
}
