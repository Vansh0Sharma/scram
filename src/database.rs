//! Each handle owns one connection on a blocking worker. Writer decisions load
//! the authoritative session inside BEGIN IMMEDIATE. Only committed results
//! leave the worker; failed transactions discard their private Rust state.
use crate::{
    detector::Tool,
    ledger::{Money, Quote},
    state::{
        Blocked, Call, Completion, HttpAccounting, Mode, Session, Settings, Snapshot, StreamMetrics,
    },
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{path::Path, sync::mpsc, thread, time::Duration};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;
type Job = Box<dyn FnOnce(&mut Connection) + Send>;
#[derive(Clone)]
pub struct Database(
    mpsc::Sender<Job>,
    pub(crate) crate::policy::Clock,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    Option<crate::semantic::Sender>,
);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY, settings TEXT NOT NULL, state TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS calls (
    id INTEGER PRIMARY KEY, session TEXT NOT NULL REFERENCES sessions(id),
    admission TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'open'
        CHECK(status IN ('open','settled','resolved')),
    actual_cost TEXT, output_tokens INTEGER, completed_at TEXT
);
CREATE INDEX IF NOT EXISTS calls_by_session_status ON calls(session,status,id);
";

const SEMANTIC_SCHEMA:&str = "
CREATE TABLE IF NOT EXISTS semantic_runtime(singleton INTEGER PRIMARY KEY CHECK(singleton=1), status TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS semantic_warnings(turn INTEGER PRIMARY KEY, session TEXT NOT NULL, metadata TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS semantic_by_session ON semantic_warnings(session,turn);
CREATE TABLE IF NOT EXISTS semantic_skips(session TEXT NOT NULL, reason TEXT NOT NULL, count INTEGER NOT NULL, PRIMARY KEY(session,reason));";

fn skipped(c: &Connection, session: &str, reason: &str) -> Result<()> {
    c.execute("INSERT INTO semantic_skips VALUES(?1,?2,1) ON CONFLICT(session,reason) DO UPDATE SET count=count+1",params![session,reason])?;
    Ok(())
}
const EVENTS: &str = "
CREATE TABLE IF NOT EXISTS prompt_events(seq INTEGER PRIMARY KEY,session TEXT NOT NULL,kind TEXT NOT NULL,metadata TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS prompt_by_session ON prompt_events(session,seq);
CREATE TABLE IF NOT EXISTS dashboard_events (
 seq INTEGER PRIMARY KEY, session TEXT NOT NULL, turn INTEGER, description TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS dashboard_by_session ON dashboard_events(session,seq);";

pub(crate) fn event(
    c: &Connection,
    session: &str,
    turn: Option<u64>,
    description: String,
) -> Result<()> {
    c.execute(
        "INSERT INTO dashboard_events(session,turn,description) VALUES(?1,?2,?3)",
        params![session, turn.map(i64::try_from).transpose()?, description],
    )?;
    c.execute(
        "DELETE FROM dashboard_events WHERE session=?1 AND seq <= (
        SELECT seq FROM dashboard_events WHERE session=?1 ORDER BY seq DESC LIMIT 1 OFFSET 64)",
        [session],
    )?;
    Ok(())
}
fn trip_event(
    c: &Connection,
    session: &str,
    turn: u64,
    state: &Session,
    previously_tripped: bool,
) -> Result<()> {
    if !previously_tripped && let Some(reason) = state.snapshot().trip {
        event(c, session, Some(turn), crate::dashboard::trip_text(&reason))?;
    }
    Ok(())
}
pub struct Inspection {
    pub policy: crate::state::PolicyView,
    pub reasons: std::collections::BTreeMap<u64, String>,
    pub settings: Settings,
    pub snapshot: Snapshot,
    pub unresolved: Vec<(u64, String, Money)>,
}
#[derive(Debug)]
pub struct Resolution {
    pub reservation: Money,
    pub cost: Money,
    pub replay: bool,
}

#[derive(Default)]
pub(crate) struct ResponseEvidence {
    pub components: crate::pricing::Components,
    pub metrics: Option<StreamMetrics>,
    pub text: Option<crate::semantic::Text>,
    pub success: bool,
    pub origins: Option<crate::retry::Origins>,
}

impl Database {
    pub fn with_semantics(mut self, sender: crate::semantic::Sender) -> Self {
        self.3 = Some(sender);
        self
    }
    pub fn semantic_enabled(&self) -> bool {
        self.3.is_some()
    }
    pub fn semantic_status(&self, status: &str) -> Result<()> {
        let status = status.to_owned();
        self.run(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO semantic_runtime VALUES(1,?1)",
                [status],
            )?;
            Ok(())
        })
    }
    pub(crate) fn semantic_skip(&self, session: &str, reason: &'static str) -> Result<()> {
        let session = session.to_owned();
        self.run(move |c| skipped(c, &session, reason))
    }
    pub(crate) fn semantic_warn(&self, w: crate::semantic::Warning) -> Result<()> {
        self.run(move |c| {
            let tx = c.transaction()?;
            let id = w.pairs.last().expect("a warning has a match").1;
            if tx.execute(
                "INSERT OR IGNORE INTO semantic_warnings VALUES(?1,?2,?3)",
                params![i64::try_from(id)?, w.session, serde_json::to_string(&w)?],
            )? != 0
            {
                event(
                    &tx,
                    &w.session,
                    Some(id),
                    format!(
                        "WARNING semantic {} pairs={:?} cosine={:.3}",
                        crate::dashboard::label(&w.node),
                        w.pairs,
                        w.score
                    ),
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }
    pub(crate) fn prompt_refusal(
        &self,
        session: &str,
        node: &str,
        detail: serde_json::Value,
    ) -> Result<()> {
        let session = session.to_owned();
        let label = crate::dashboard::label(node);
        self.run(move |c| {
            let tx = c.transaction()?;
            let description = format!(
                "REFUSED prompt {label} tokens={} cap={} {}",
                detail["observed"],
                detail["cap"],
                detail["method"].as_str().unwrap_or("")
            );
            tx.execute(
                "INSERT INTO prompt_events(session,kind,metadata) VALUES(?1,'prompt_refusal',?2)",
                params![session, detail.to_string()],
            )?;
            event(&tx, &session, None, description)?;
            tx.commit()?;
            Ok(())
        })
    }
    pub fn prompt_report(&self, session: &str) -> Result<Vec<String>> {
        let session = session.to_owned();
        self.run(move |c| {
            if !c.table_exists(None, "prompt_events")? {
                return Ok(vec![]);
            }
            let mut stmt =
                c.prepare("SELECT kind,metadata FROM prompt_events WHERE session=?1 ORDER BY seq")?;
            let lines = stmt
                .query_map([session], |r| {
                    Ok(format!(
                        "{}={}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(lines)
        })
    }
    pub fn semantic_report(&self, session: &str) -> Result<Vec<String>> {
        let session = session.to_owned();
        self.run(move |c| {
            if !c.table_exists(None, "semantic_runtime")? {
                return Ok(vec!["semantic=disabled".into()]);
            }
            let status: Option<String> = c
                .query_row(
                    "SELECT status FROM semantic_runtime WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let mut lines = vec![format!(
                "semantic={}",
                status.as_deref().unwrap_or("disabled")
            )];
            let mut skips = c.prepare(
                "SELECT reason,count FROM semantic_skips WHERE session=?1 ORDER BY reason",
            )?;
            for row in skips.query_map([&session], |r| {
                Ok(format!(
                    "semantic_skipped={} reason={}",
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(0)?
                ))
            })? {
                lines.push(row?)
            }
            let mut warnings =
                c.prepare("SELECT metadata FROM semantic_warnings WHERE session=?1 ORDER BY turn")?;
            for row in warnings.query_map([session], |r| r.get::<_, String>(0))? {
                lines.push(format!("semantic_warning={}", row?))
            }
            Ok(lines)
        })
    }
    pub fn open(path: &Path) -> Result<Self> {
        Self::connect(path, true, false)
    }
    pub fn existing(path: &Path) -> Result<Self> {
        Self::connect(path, false, false)
    }
    pub fn read_only(path: &Path) -> Result<Self> {
        Self::connect(path, false, true)
    }
    pub fn memory() -> Result<Self> {
        Self::connect(Path::new(":memory:"), true, false)
    }
    pub fn with_clock(mut self, clock: crate::policy::Clock) -> Self {
        self.1 = clock;
        self
    }
    pub fn stop_admissions(&self) {
        self.2.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    fn connect(path: &Path, create: bool, readonly: bool) -> Result<Self> {
        let path = path.to_owned();
        let (tx, rx) = mpsc::channel::<Job>();
        let (ready, opened) = mpsc::channel();
        thread::Builder::new()
            .name("scram-sqlite".into())
            .spawn(move || {
                let init = || -> Result<Connection> {
                    let flags = if readonly {
                        OpenFlags::SQLITE_OPEN_READ_ONLY
                    } else if create {
                        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
                    } else {
                        OpenFlags::SQLITE_OPEN_READ_WRITE
                    };
                    let memory = path == Path::new(":memory:");
                    let conn = Connection::open_with_flags(path, flags)?;
                    conn.busy_timeout(Duration::from_secs(5))?;
                    if !readonly {
                        let mode: String =
                            conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
                        if !memory && mode != "wal" {
                            return Err(format!("SQLite refused WAL mode: {mode}").into());
                        }
                        conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")?;
                        if create {
                            conn.execute_batch(SCHEMA)?;
                        }
                        conn.execute_batch(EVENTS)?;
                        conn.execute_batch(crate::retry::SCHEMA)?;
                        conn.execute_batch(SEMANTIC_SCHEMA)?;
                    }
                    Ok(conn)
                };
                match init() {
                    Ok(mut conn) => {
                        if ready.send(Ok(())).is_ok() {
                            for job in rx {
                                job(&mut conn);
                            }
                        }
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                }
            })?;
        opened.recv()??;
        Ok(Self(tx, Default::default(), Default::default(), None))
    }
    pub(crate) fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        self.0
            .send(Box::new(move |c| {
                let _ = tx.send(f(c));
            }))
            .map_err(|_| "SQLite worker stopped")?;
        rx.recv()?
    }
    pub fn resume(&self, id: &str, settings: Settings) -> Result<()> {
        settings.validate()?;
        let id = id.to_owned();
        self.run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO sessions(id,settings,state) VALUES(?1,?2,?3)
                 ON CONFLICT(id) DO NOTHING",
                params![id, serde_json::to_string(&settings)?, serde_json::to_string(&Session::default())?],
            )?;
            let (stored, _) = load(&tx, &id)?;
            if stored != settings {
                return Err(format!(
                    "session {id} settings conflict (microdollars): stored {stored:?}, requested {settings:?}"
                ).into());
            }
            tx.commit()?;
            Ok(())
        })
    }
    pub fn admit(
        &self,
        id: &str,
        node: &str,
        quote: Quote,
    ) -> Result<std::result::Result<u64, Blocked>> {
        self.admit_inner(id, node, quote, false, None, None)
    }
    pub fn admit_http(
        &self,
        id: &str,
        node: &str,
        quote: Quote,
    ) -> Result<std::result::Result<u64, Blocked>> {
        self.admit_inner(id, node, quote, true, None, None)
    }
    pub(crate) fn admit_measured_http(
        &self,
        id: &str,
        node: &str,
        quote: Quote,
        prompt: Option<crate::prompt::Audit>,
        pricing: Option<crate::pricing::Price>,
    ) -> Result<std::result::Result<u64, Blocked>> {
        self.admit_inner(id, node, quote, true, prompt, pricing)
    }
    fn admit_inner(
        &self,
        id: &str,
        node: &str,
        quote: Quote,
        http: bool,
        prompt: Option<crate::prompt::Audit>,
        pricing: Option<crate::pricing::Price>,
    ) -> Result<std::result::Result<u64, Blocked>> {
        let id = id.to_owned();
        let node = node.to_owned();
        let stopped = self.2.clone();
        let clock = self.1.clone();
        self.run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (settings, mut state) = load(&tx, &id)?;
            if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("admissions stopped".into());
            }
            if http && settings.mode != Mode::Measured {
                return Err("strict HTTP unsupported".into());
            }
            let mut call = match state.admit(settings, &id, &node, quote, clock.now()) {
                Ok(call) => call,
                Err(b) => {
                    let detail = if let crate::state::Reason::Limit(hit) = &b.reason {
                        save(&tx, &id, &state)?;
                        format!(" {}", hit.summary())
                    } else {
                        String::new()
                    };

                    event(
                        &tx,
                        &id,
                        None,
                        format!(
                            "BLOCKED {}  follow-up admission{detail}",
                            crate::dashboard::label(&node)
                        ),
                    )?;
                    tx.commit()?;
                    return Ok(Err(b));
                }
            };
            if http {
                call.http = Some(HttpAccounting {
                    pricing,
                    billing_components: None,
                    cost_picodollars: None,
                    prompt,
                    duration_us: None,
                    stream: None,
                    source: "unresolved".into(),
                    input: None,
                    unresolved_reason: Some("admitted; dispatch outcome unknown".into()),
                });
            }
            tx.execute(
                "INSERT INTO calls(session,admission) VALUES(?1,?2)",
                params![id, serde_json::to_string(&call)?],
            )?;
            let turn = tx.last_insert_rowid().try_into()?;
            event(
                &tx,
                &id,
                Some(turn),
                format!("admit {}", crate::dashboard::label(&node)),
            )?;
            save(&tx, &id, &state)?;
            tx.commit()?;
            Ok(Ok(turn))
        })
    }
    pub fn settle(
        &self,
        session: &str,
        id: u64,
        output: u32,
        tool: Option<Tool>,
    ) -> Result<Snapshot> {
        self.settle_usage(session, id, None, output, tool.into_iter().collect())
    }
    pub fn settle_usage(
        &self,
        session: &str,
        id: u64,
        usage: Option<(u32, &'static str)>,
        output: u32,
        tools: Vec<Tool>,
    ) -> Result<Snapshot> {
        self.finish_usage(
            session,
            id,
            usage.map(|(i, s)| (i, s, None)),
            output,
            tools,
            (None, None),
        )
    }
    pub fn finish_usage(
        &self,
        session: &str,
        id: u64,
        usage: Option<(u32, &'static str, Option<u64>)>,
        output: u32,
        tools: Vec<Tool>,
        evidence: (Option<StreamMetrics>, Option<crate::semantic::Text>),
    ) -> Result<Snapshot> {
        self.finish_response(
            session,
            id,
            usage,
            output,
            tools,
            ResponseEvidence {
                components: Default::default(),
                metrics: evidence.0,
                text: evidence.1,
                success: true,
                origins: None,
            },
        )
    }
    pub(crate) fn finish_response(
        &self,
        session: &str,
        id: u64,
        usage: Option<(u32, &'static str, Option<u64>)>,
        output: u32,
        tools: Vec<Tool>,
        evidence: ResponseEvidence,
    ) -> Result<Snapshot> {
        let ResponseEvidence {
            components,
            metrics,
            text,
            success,
            origins,
        } = evidence;
        let semantic = self.3.clone();
        let session = session.to_owned();
        let clock = self.1.clone();
        self.run(move |c| {
            let mut tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (mut call, status, _) = lookup(&tx, &session, id)?;
            if status != "open" || call.http.as_ref().is_some_and(|h|h.billing_components.is_some()){
                return Err(format!("call {id} already {status} or finalized").into());
            }
            let (settings, mut state) = load(&tx, &session)?;
            if usage.is_none() && call.http.as_ref().is_some_and(|h|h.pricing.is_some()){
                return Err("priced HTTP call requires final usage".into());
            }
            if let Some((input, source, duration)) = usage {
                let audit = call
                    .http
                    .as_mut()
                    .ok_or("usage override requires an HTTP admission")?;
                audit.duration_us = duration;
                audit.stream = metrics;
                audit.input = Some(input);
                audit.source = source.into();
                audit.unresolved_reason = None;
                if let Some(price) = &audit.pricing {
                    let priced = price.cost(input, output, &components);
                    audit.billing_components = Some(components);
                    match priced {
                        Ok(exact) => audit.cost_picodollars = Some(exact),
                        Err(why) => {
                            audit.unresolved_reason = Some(why.into());
                            let was_tripped = state.snapshot().trip.is_some();
                            state.record_tools(settings, id, &call, tools);
                            update_call(&tx, id, &call)?;
                            save(&tx, &session, &state)?;
                            tx.execute("UPDATE calls SET output_tokens=?1 WHERE id=?2", params![output, i64::try_from(id)?])?;
                            let description = format!("{} unresolved pricing", crate::dashboard::label(&call.node));
                            event(&tx, &session, Some(id), description)?;
                            trip_event(&tx, &session, id, &state, was_tripped)?;
                            tx.commit()?;
                            return Ok(state.snapshot());
                        }
                    }
                }
                update_call(&tx, id, &call)?;
            }
            let mut description = format!("{} settled", crate::dashboard::label(&call.node));
            for tool in tools.iter().take(3) {
                description.push(' ');
                description.push_str(&crate::dashboard::label(&tool.name));
            }
            let was_tripped = state.snapshot().trip.is_some();
            let cost = state
                .finish(
                    settings,
                    id,
                    &call,
                    Completion::Provider {
                        input: usage.map(|v| v.0),
                        output,
                        tools,
                    },
                    clock.now(),
                )
                .map_err(|e| format!("call {id}: {e:?}"))?;
            event(&tx, &session, Some(id), description)?;
            if success
                && let Some(http) = &call.http
                && http.source != "not-dispatched"
                && let Some(warning) = state.observe_prompt(&call.node, id, http.prompt.as_ref())
            {
                let description = format!(
                    "WARNING context growth {} #{} {} -> #{} {} tokens {} {}",
                    crate::dashboard::label(&call.node),warning.previous_call,warning.previous_tokens,
                    id,warning.current_tokens,crate::dashboard::label(&warning.basis.model),warning.basis.method
                );
                let mut metadata = serde_json::to_value(warning)?;
                metadata["session"] = serde_json::Value::from(session.as_str());
                metadata["node"] = serde_json::Value::from(call.node.as_str());
                tx.execute(
                    "INSERT INTO prompt_events(session,kind,metadata) VALUES(?1,'context_growth',?2)",
                    params![session,metadata.to_string()],
                )?;
                event(&tx,&session,Some(id),description)?;
            }
            trip_event(&tx, &session, id, &state, was_tripped)?;
            if let Some(origins) = origins.filter(|batch| !batch.is_empty()) {
                let register=|| -> Result<()> {
                    let savepoint=tx.savepoint()?;
                    origins.register(&savepoint,&session,&call.node,id)?;
                    savepoint.commit()?;
                    Ok(())
                };
                if register().is_err(){eprintln!("tool retry correlation unavailable");}
            }
            record_completion(&tx, id, "settled", cost, Some(output))?;
            let previous = if semantic.is_some() && text.is_some() {
                state.mark_semantic(&call.node, id)
            } else {
                None
            };
            save(&tx, &session, &state)?;
            tx.commit()?;
            if let (Some(worker), Some(text)) = (semantic, text)
                && let Err(reason) = worker.offer(&session, &call.node, id, previous, text)
                && let Err(e) = skipped(c, &session, reason)
            {
                eprintln!("semantic skip accounting failed: {e}");
            }
            Ok(state.snapshot())
        })
    }
    pub fn unresolved(&self, session: &str, id: u64, reason: &'static str) -> Result<()> {
        let session = session.to_owned();
        self.run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (mut call, status, _) = lookup(&tx, &session, id)?;
            if status != "open" {
                return Err(format!("call {id} already {status}").into());
            }
            call.http
                .as_mut()
                .ok_or("expected HTTP admission")?
                .unresolved_reason = Some(reason.into());
            event(
                &tx,
                &session,
                Some(id),
                format!("{} unresolved", crate::dashboard::label(&call.node)),
            )?;
            update_call(&tx, id, &call)?;
            tx.commit()?;
            Ok(())
        })
    }
    pub(crate) fn interrupt_stream(
        &self,
        session: &str,
        id: u64,
        reason: &'static str,
        metrics: StreamMetrics,
        tools: Vec<Tool>,
    ) -> Result<()> {
        let session = session.to_owned();
        self.run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (mut call, status, _) = lookup(&tx, &session, id)?;
            let audit = call.http.as_mut().ok_or("expected HTTP admission")?;
            if status != "open" || audit.stream.is_some() {
                return Err("stream already finalized".into());
            }
            audit.source = "partial".into();
            audit.unresolved_reason = Some(reason.into());
            audit.stream = Some(metrics);
            let (settings, mut state) = load(&tx, &session)?;
            let was_tripped = state.snapshot().trip.is_some();
            state.record_tools(settings, id, &call, tools);
            save(&tx, &session, &state)?;
            event(
                &tx,
                &session,
                Some(id),
                format!("{} unresolved", crate::dashboard::label(&call.node)),
            )?;
            trip_event(&tx, &session, id, &state, was_tripped)?;
            update_call(&tx, id, &call)?;
            tx.commit()?;
            Ok(())
        })
    }
    pub fn inspect_call(&self, session: &str, id: u64) -> Result<serde_json::Value> {
        let session = session.to_owned();
        self.run(move|c|{
            let tx=c.transaction()?;
            let (call,status,cost)=lookup(&tx,&session,id)?;
            let output:Option<u32>=tx.query_row("SELECT output_tokens FROM calls WHERE id=?1",[i64::try_from(id)?],|r|r.get(0))?;
            let audit=call.http.as_ref();
            let input=if status=="settled"{call.settled_input()}else{audit.and_then(|a|a.input)};
            let mut view=serde_json::json!({
                "session":session,"call":id,"node":call.node,"status":status,"cost_microdollars":cost,
                "usage_source":audit.map(|a|&a.source),"input_tokens":input,"output_tokens":output,
                "interruption_reason":audit.and_then(|a|a.unresolved_reason.as_ref()),
                "stream":audit.and_then(|a|a.stream.as_ref())
            });
            if let Some(h)=audit && let Some(price)=&h.pricing {
                view["pricing"]=serde_json::to_value(price)?;
                view["billing_components"]=serde_json::to_value(&h.billing_components)?;
                view["cost_picodollars"]=serde_json::to_value(h.cost_picodollars)?;
            }
            if let Some(prompt)=audit.and_then(|a|a.prompt.as_ref()){ view["preflight"]=serde_json::to_value(&prompt.measurement)?; }
            Ok(view)
        })
    }
    pub fn resolve(&self, session: &str, id: u64, cost: Money) -> Result<Resolution> {
        let session = session.to_owned();
        let clock = self.1.clone();
        self.run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (call, status, previous) = lookup(&tx, &session, id)?;
            match status.as_str() {
                "resolved" if previous == Some(cost) => (),
                "resolved" => {
                    let previous = previous.ok_or("missing recorded cost")?;
                    return Err(format!(
                        "conflicting resolution for call {id}: recorded {previous} microdollars, requested {cost}"
                    ).into());
                }
                "open" => {
                    let (settings, mut state) = load(&tx, &session)?;
                    let was_tripped=state.snapshot().trip.is_some();
                    state.finish(settings, id, &call, Completion::Operator { cost },clock.now())
                        .map_err(|e| format!("call {id}: {e:?}"))?;
                    event(&tx,&session,Some(id),format!("{} resolved",crate::dashboard::label(&call.node)))?;
                    trip_event(&tx,&session,id,&state,was_tripped)?;
                    record_completion(&tx, id, "resolved", cost, None)?;
                    save(&tx, &session, &state)?;
                }
                _ => return Err(format!("call {id} already {status}").into()),
            }
            tx.commit()?;
            Ok(Resolution { reservation: call.reservation, cost, replay: status == "resolved" })
        })
    }
    pub fn inspect(&self, id: &str) -> Result<Inspection> {
        let id = id.to_owned();
        let clock = self.1.clone();
        self.run(move |c| {
            let tx = c.transaction()?;
            let (settings, state) = load(&tx, &id)?;
            let mut unresolved = Vec::new();
            let mut reasons = std::collections::BTreeMap::new();
            let mut stmt = tx.prepare(
                "SELECT id,admission FROM calls WHERE session=?1 AND status='open' ORDER BY id",
            )?;
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                let call: Call = serde_json::from_str(&row.get::<_, String>(1)?)?;
                let turn = u64::try_from(row.get::<_, i64>(0)?)?;
                if let Some(reason) = call.http.and_then(|h| h.unresolved_reason) {
                    reasons.insert(turn, reason);
                }
                unresolved.push((turn, call.node, call.reservation));
            }
            Ok(Inspection {
                policy: state.policy_view(settings, clock.now()),
                reasons,
                settings,
                snapshot: state.snapshot(),
                unresolved,
            })
        })
    }
}
pub(crate) fn load(c: &Connection, id: &str) -> Result<(Settings, Session)> {
    let (settings, state): (String, String) = c
        .query_row(
            "SELECT settings,state FROM sessions WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| format!("unknown session {id}"))?;
    Ok((
        serde_json::from_str(&settings)?,
        serde_json::from_str(&state)?,
    ))
}
fn save(c: &Connection, id: &str, state: &Session) -> Result<()> {
    c.execute(
        "UPDATE sessions SET state=?1 WHERE id=?2",
        params![serde_json::to_string(state)?, id],
    )?;
    Ok(())
}
fn lookup(c: &Connection, session: &str, id: u64) -> Result<(Call, String, Option<Money>)> {
    let (call, status, cost): (String, String, Option<String>) = c
        .query_row(
            "SELECT admission,status,actual_cost FROM calls WHERE session=?1 AND id=?2",
            params![session, i64::try_from(id)?],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| format!("unknown call {id} in session {session}"))?;
    Ok((
        serde_json::from_str(&call)?,
        status,
        cost.map(|s| s.parse()).transpose()?,
    ))
}

fn record_completion(
    c: &Connection,
    id: u64,
    status: &str,
    cost: Money,
    output: Option<u32>,
) -> Result<()> {
    c.execute(
        "UPDATE calls SET status=?1, actual_cost=?2, output_tokens=?3,
         completed_at=CURRENT_TIMESTAMP WHERE id=?4",
        params![status, cost.to_string(), output, i64::try_from(id)?],
    )?;
    Ok(())
}

fn update_call(c: &Connection, id: u64, call: &Call) -> Result<()> {
    c.execute(
        "UPDATE calls SET admission=?1 WHERE id=?2",
        params![serde_json::to_string(call)?, i64::try_from(id)?],
    )?;
    Ok(())
}
