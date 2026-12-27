use scram::{
    database::{Database, Error},
    ledger::Quote,
    semantic::{self, Config, Embedder, Text},
    state::{Mode, Settings},
};
use std::{path::Path, sync::mpsc, time::Duration};

struct Fake;
impl Embedder for Fake {
    fn model(&self) -> &str {
        "deterministic-test"
    }
    fn embed(&mut self, _: &str) -> Result<Option<Vec<f64>>, Error> {
        Ok(Some(vec![1., 0.]))
    }
}
fn open_session(db: &Database, s: &str) {
    db.resume(
        s,
        Settings {
            budget: 100_000,
            mode: Mode::Measured,
            repeats: 3.try_into().unwrap(),
            limits: Default::default(),
        },
    )
    .unwrap()
}
fn admit(db: &Database, s: &str, n: &str) -> u64 {
    db.admit(
        s,
        n,
        Quote {
            input: 1,
            max_output: 1,
            input_rate: 2,
            output_rate: 3,
        },
    )
    .unwrap()
    .unwrap()
}
fn finish(db: &Database, s: &str, id: u64, body: &str) -> Result<(), Error> {
    let mut text = Text::default();
    text.push(body);
    db.finish_usage(s, id, None, 1, vec![], (None, Some(text)))?;
    Ok(())
}
fn turn(db: &Database, s: &str, n: &str, body: &str) -> u64 {
    let id = admit(db, s, n);
    finish(db, s, id, body).unwrap();
    id
}
#[test]
fn settled_order_isolated_replay_safe_and_warning_survives_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("demo.db");
    let db = Database::open(&path).unwrap();
    let (sender, w) =
        semantic::start(db.clone(), Config::default(), || Ok(Box::new(Fake)), false).unwrap();
    let db = db.with_semantics(sender);
    for s in ["s", "other"] {
        open_session(&db, s)
    }
    let first = admit(&db, "s", "n");
    let second = turn(&db, "s", "n", "private body");
    turn(&db, "other", "n", "private body");
    turn(&db, "s", "sibling", "private body");
    finish(&db, "s", first, "private body").unwrap();
    assert!(finish(&db, "s", second, "private body").is_err());
    let final_id = turn(&db, "s", "n", "private body");
    turn(&db, "s", "n", "private body");
    turn(&db, "s", "n", " "); // drops the evidence on both sides
    turn(&db, "s", "n", "private body");
    drop(db);
    w.join().unwrap().unwrap();
    let db = Database::read_only(&path).unwrap();
    let report = db.semantic_report("s").unwrap().join("\n");
    assert_eq!(report.matches("semantic_warning=").count(), 1);
    assert!(report.contains(&format!(
        r#""pairs":[[{second},{first}],[{first},{final_id}]]"#
    )));
    assert!(report.contains("semantic_skipped=1 reason=empty or tool-only"));
    assert!(!report.contains("private body"));
    assert!(
        !db.semantic_report("other")
            .unwrap()
            .join("")
            .contains("semantic_warning=")
    );
    assert_eq!(db.inspect("s").unwrap().snapshot.spent, 35);
    let v = db.dashboard(Default::default(), "s".into(), false).unwrap();
    assert!(
        v.feed
            .iter()
            .any(|(_, line)| line.contains("WARNING semantic"))
    );
    assert!(v.trip.is_none());
}
#[test]
fn missing_model_surfaces_reason_and_keeps_the_engine_available() {
    let db = Database::memory().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().to_owned();
    let (sender, w) = semantic::start(
        db.clone(),
        Config::default(),
        move || Ok(Box::new(semantic::Local::open(Path::new(&path))?)),
        false,
    )
    .unwrap();
    let reader = db.clone();
    let db = db.with_semantics(sender);
    open_session(&db, "s");
    turn(&db, "s", "n", "text");
    drop(db);
    assert!(w.join().unwrap().is_err());
    assert!(reader.semantic_report("s").unwrap()[0].contains("unavailable (tokenizer.json"));
    assert_eq!(reader.inspect("s").unwrap().snapshot.spent, 5);
    assert!(reader.inspect("s").unwrap().snapshot.trip.is_none());
}

struct Gated {
    started: mpsc::Sender<()>,
    gate: Option<mpsc::Receiver<()>>,
}
impl Embedder for Gated {
    fn model(&self) -> &str {
        "gated-test"
    }
    fn embed(&mut self, _: &str) -> Result<Option<Vec<f64>>, Error> {
        self.started.send(())?;
        if let Some(g) = self.gate.take() {
            g.recv_timeout(Duration::from_secs(10))?;
        }
        Ok(Some(vec![1., 0.]))
    }
}
#[test]
fn queue_overload_breaks_only_the_affected_chain() {
    let (entered, observed) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let db = Database::memory().unwrap();
    let (sender, worker) = semantic::start(
        db.clone(),
        Config {
            streak: 1,
            ..Default::default()
        },
        move || {
            Ok(Box::new(Gated {
                started: entered,
                gate: Some(gate),
            }))
        },
        false,
    )
    .unwrap();
    let writer = db.clone().with_semantics(sender);
    open_session(&writer, "s");
    turn(&writer, "s", "researcher", "one");
    observed.recv_timeout(Duration::from_secs(3)).unwrap();
    for n in 0..32 {
        turn(&writer, "s", &format!("n{n}"), "queued");
    }
    turn(&writer, "s", "researcher", "dropped");
    assert!(
        db.semantic_report("s")
            .unwrap()
            .join("")
            .contains("semantic_skipped=1 reason=queue full")
    );
    release.send(()).unwrap();
    for _ in 0..32 {
        observed.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    turn(&writer, "s", "researcher", "after gap");
    turn(&writer, "s", "n31", "no gap");
    drop(writer);
    worker.join().unwrap().unwrap();
    let report = db.semantic_report("s").unwrap().join("\n");
    assert_eq!(report.matches("semantic_warning=").count(), 1);
    assert!(report.contains(r#""node":"n31""#));
}

#[test]
fn identical_embeddings_are_reused_only_inside_an_unbroken_node_history() {
    struct Count(mpsc::Sender<()>);
    impl Embedder for Count {
        fn deterministic(&self) -> bool {
            true
        }
        fn model(&self) -> &str {
            "counter"
        }
        fn embed(&mut self, _: &str) -> Result<Option<Vec<f64>>, Error> {
            self.0.send(())?;
            Ok(Some(vec![3., 4.]))
        }
    }
    let (tx, rx) = mpsc::channel();
    let db = Database::memory().unwrap();
    open_session(&db, "a");
    open_session(&db, "b");
    let (sender, worker) = semantic::start(
        db.clone(),
        Config::default(),
        move || Ok(Box::new(Count(tx))),
        false,
    )
    .unwrap();
    let writer = db.clone().with_semantics(sender);
    for _ in 0..3 {
        turn(&writer, "a", "n", "one");
    }
    turn(&writer, "a", "n", " ");
    turn(&writer, "a", "n", "one");
    turn(&writer, "a", "m", "one");
    turn(&writer, "b", "n", "one");
    turn(&writer, "b", "n", "two");
    drop(writer);
    worker.join().unwrap().unwrap();
    assert_eq!(rx.iter().count(), 5);
    assert_eq!(
        db.semantic_report("a")
            .unwrap()
            .join("")
            .matches("semantic_warning=")
            .count(),
        1
    );
    assert_eq!(
        db.markdown_report("a").unwrap(),
        db.report("a").unwrap().markdown()
    );
}
