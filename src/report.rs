//! A session export reads only committed operational metadata in one SQLite transaction.
use crate::{
    dashboard::{NodeStats, trip_text},
    database::{Database, Error, load},
    ledger::{Money, dollars},
    policy::LimitStatus,
    state::{Call, Mode, Reason},
};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write};

#[derive(Serialize)]
pub struct Report {
    schema_version: u32,
    session: String,
    status: &'static str,
    reason: Option<Reason>,
    triggering_turn: Option<u64>,
    triggering_node: Option<String>,
    mode: &'static str,
    settled_microdollars: Money,
    submicro_picos: u32,
    outstanding_microdollars: Money,
    usage: Tokens,
    unresolved_calls: Vec<u64>,
    nodes: BTreeMap<String, Node>,
    calls: Vec<CallRow>,
    current_limits: Vec<LimitStatus>,
    last_limit_refusal: Option<LimitStatus>,
    warnings: Vec<Event>,
    prevention: Prevention,
}

#[derive(Default, Serialize)]
struct Tokens {
    known_input_tokens: u128,
    known_output_tokens: u128,
    unknown_input_calls: usize,
    unknown_output_calls: usize,
    calls_by_usage_source: BTreeMap<String, usize>,
}
impl Tokens {
    fn account(&mut self, call: &CallRow) {
        if call.status == "open" {
            return;
        }
        if let Some(n) = call.input_tokens {
            self.known_input_tokens += u128::from(n)
        } else {
            self.unknown_input_calls += 1
        }
        if let Some(n) = call.output_tokens {
            self.known_output_tokens += u128::from(n)
        } else {
            self.unknown_output_calls += 1
        }
        *self
            .calls_by_usage_source
            .entry(call.usage_source.clone())
            .or_default() += 1;
    }
}
#[derive(Default, Serialize)]
struct Node {
    admitted_calls: usize,
    settled_microdollars: Money,
    submicro_picos: u32,
    outstanding_microdollars: Money,
    usage: Tokens,
    mean_latency_us: Option<f64>,
    p95_latency_us: Option<u64>,
    mean_ttft_us: Option<f64>,
}
#[derive(Serialize)]
struct CallRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<crate::pricing::Price>,
    #[serde(skip_serializing_if = "Option::is_none")]
    billing_components: Option<crate::pricing::Components>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_picodollars: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing_limitation: Option<String>,
    turn: u64,
    node: String,
    status: String,
    cost_microdollars: Option<Money>,
    outstanding_microdollars: Money,
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
    usage_source: String,
}
#[derive(Serialize)]
struct Event {
    kind: String,
    metadata: Value,
}
#[derive(Serialize)]
struct Block {
    node: String,
    scope: String,
    detail: Option<String>,
    after_trip: Option<bool>,
}
#[derive(Serialize)]
struct Prevention {
    recorded_blocked_requests: usize,
    admissions: Vec<Block>,
    prompt_refusals: Vec<Value>,
    admission_history: &'static str,
    prompt_history_available: bool,
    counterfactual_cost_microdollars: Option<Money>,
}

fn fields(raw: &str, keys: &[&str]) -> Result<Value, Error> {
    let source: Value = serde_json::from_str(raw)?;
    Ok(Value::Object(
        keys.iter()
            .filter_map(|&k| Some((k.to_owned(), source.get(k)?.clone())))
            .collect(),
    ))
}

fn read_events(c: &Connection, id: &str, warnings: &mut Vec<Event>) -> Result<Vec<Value>, Error> {
    let mut refusals = Vec::new();
    for (table, query) in [
        (
            "semantic_warnings",
            "SELECT 'semantic',metadata FROM semantic_warnings WHERE session=?1 ORDER BY turn",
        ),
        (
            "retry_warnings",
            "SELECT 'tool_retry',metadata FROM retry_warnings WHERE session=?1 ORDER BY seq",
        ),
        (
            "prompt_events",
            "SELECT kind,metadata FROM prompt_events WHERE session=?1 ORDER BY seq",
        ),
    ] {
        if !c.table_exists(None, table)? {
            continue;
        }
        let mut stmt = c.prepare(query)?;
        let mut rows = stmt.query([id])?;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            let raw: String = row.get(1)?;
            let mut metadata = match kind.as_str() {
                "semantic" => fields(&raw, &["node", "model", "score", "threshold", "pairs"])?,
                "tool_retry" => fields(
                    &raw,
                    &[
                        "node",
                        "tool",
                        "calls",
                        "slots_from_end",
                        "changes",
                        "outcomes",
                    ],
                )?,
                "context_growth" => fields(
                    &raw,
                    &[
                        "node",
                        "previous_call",
                        "current_call",
                        "previous_tokens",
                        "current_tokens",
                    ],
                )?,
                "prompt_refusal" => {
                    refusals.push(fields(
                        &raw,
                        &["node", "code", "observed", "cap", "method"],
                    )?);
                    continue;
                }
                _ => continue,
            };
            if kind == "context_growth" {
                let source: Value = serde_json::from_str(&raw)?;
                metadata["basis"] = fields(
                    &source["basis"].to_string(),
                    &["model", "dialect", "upstream", "method"],
                )?;
            }
            warnings.push(Event { kind, metadata });
        }
    }
    Ok(refusals)
}

impl Database {
    pub fn report(&self, id: &str) -> Result<Report, Error> {
        self.export(id, true)
    }
    pub fn markdown_report(&self, id: &str) -> Result<String, Error> {
        let report = self.export(id, false)?;
        let _format = crate::profile::span("markdown");
        Ok(report.markdown())
    }
    fn export(&self, id: &str, full: bool) -> Result<Report, Error> {
        let id = id.to_owned();
        let clock = self.1.clone();
        self.run(move |c| {
            let tx = c.transaction()?;
            snapshot(&tx, id, clock.now(), full)
        })
    }
}

fn snapshot(tx: &Connection, id: String, now: u64, full: bool) -> Result<Report, Error> {
    let (settings, state) = load(tx, &id)?;
    let snap = state.snapshot();
    let mut policy = state.policy_view(settings, now);
    if let Some(hit) = &mut policy.last_refusal {
        hit.retry_after_ms = None;
    }
    let reason = snap.trip.or_else(|| {
        (settings.mode == Mode::Measured
            && !settings.limits.unlimited_session_dollars
            && snap.spent >= settings.budget)
            .then_some(Reason::Budget)
    });
    let mut triggering_turn = match &reason {
        Some(Reason::ToolLoop { turns, .. }) => turns.last().copied(),
        _ => None,
    };
    let mut trip_seq = None;
    let mut admissions = Vec::new();
    let has_feed = tx.table_exists(None, "dashboard_events")?;
    if has_feed {
        let mut stmt = tx.prepare(
            "SELECT seq,turn,description FROM dashboard_events WHERE session=?1 ORDER BY seq",
        )?;
        let mut rows = stmt.query([&id])?;
        let trip_line = reason.as_ref().map(trip_text);
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let turn = row
                .get::<_, Option<i64>>(1)?
                .map(u64::try_from)
                .transpose()?;
            let description: String = row.get(2)?;
            if turn.is_some() && trip_line.as_ref() == Some(&description) {
                triggering_turn = turn;
                trip_seq = Some(seq);
            }
            if turn.is_none()
                && let Some((node, detail)) = description
                    .strip_prefix("BLOCKED ")
                    .and_then(|s| s.rsplit_once("  follow-up admission"))
            {
                let detail = detail.trim();
                let scope = if detail.starts_with("node=") {
                    "node"
                } else if detail.starts_with("rolling-60s ") {
                    "rolling_minute"
                } else if detail.starts_with("session ") || detail.is_empty() {
                    "session"
                } else {
                    "unknown"
                };
                admissions.push(Block {
                    node: node.to_owned(),
                    scope: scope.into(),
                    detail: (!detail.is_empty()).then(|| detail.to_owned()),
                    after_trip: trip_seq.map(|n| seq > n),
                });
            }
        }
        // If the trip marker survived, entries preceding it are known pre-trip.
        if trip_seq.is_some() {
            for b in &mut admissions {
                b.after_trip.get_or_insert(false);
            }
        }
    }
    let mut simulations = std::collections::BTreeSet::new();
    let mut calls = Vec::new();
    let mut unresolved_calls = Vec::new();
    let mut usage = Tokens::default();
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut timings: BTreeMap<String, NodeStats> = BTreeMap::new();
    let query = crate::profile::span("query");
    let mut stmt=tx.prepare("SELECT id,admission,status,actual_cost,output_tokens FROM calls WHERE session=?1 ORDER BY id")?;
    let mut rows = stmt.query([&id])?;
    drop(query);
    let mut count = 0;
    loop {
        count += 1;
        let sample = *crate::profile::ENABLED && count % 100 == 1;
        let fetch = sample.then(|| crate::profile::span("row"));
        let Some(row) = rows.next()? else { break };
        drop(fetch);
        let decode = sample.then(|| crate::profile::span("decode"));
        let turn = u64::try_from(row.get::<_, i64>(0)?)?;
        let call: Call = serde_json::from_slice(row.get_ref(1)?.as_bytes()?)?;
        drop(decode);
        let _aggregate = sample.then(|| crate::profile::span("aggregate"));
        let status: String = row.get(2)?;
        let open = status == "open";
        let input_tokens = if status == "settled" {
            call.settled_input()
        } else {
            None
        };
        let output_tokens = row.get(4)?;
        let cost_microdollars = row
            .get::<_, Option<String>>(3)?
            .map(|s| s.parse::<Money>())
            .transpose()?;
        let source = match status.as_str() {
            "settled" => call
                .http
                .as_ref()
                .map_or("simulated", |h| h.source.as_str()),
            _ => "unknown",
        };
        if status == "settled" {
            timings
                .entry(call.node.clone())
                .or_default()
                .add_settlement(turn, input_tokens, output_tokens, call.http.as_ref());
        }
        if open {
            unresolved_calls.push(turn);
        }
        let source = source.to_owned();
        let mut audit = call.http;
        let exact = audit.as_ref().and_then(|h| h.cost_picodollars);
        let fraction = (exact.unwrap_or_default() % 1_000_000) as u32;
        let item = CallRow {
            cost_picodollars: exact,
            pricing_limitation: audit
                .as_ref()
                .filter(|h| h.billing_components.is_some())
                .and_then(|h| h.unresolved_reason.clone()),
            pricing: audit.as_mut().and_then(|h| h.pricing.take()),
            billing_components: audit.and_then(|h| h.billing_components),
            turn,
            node: call.node,
            status,
            cost_microdollars,
            outstanding_microdollars: if open { call.reservation } else { 0 },
            input_tokens,
            output_tokens,
            usage_source: source,
        };
        let node = nodes.entry(item.node.clone()).or_default();
        node.admitted_calls += 1;
        (node.settled_microdollars, node.submicro_picos) = crate::ledger::add_cost(
            node.settled_microdollars,
            node.submicro_picos,
            item.cost_microdollars.unwrap_or_default(),
            fraction,
        )
        .ok_or("node spend overflow")?;
        node.outstanding_microdollars += item.outstanding_microdollars;
        usage.account(&item);
        node.usage.account(&item);
        // Markdown needs the trigger, unresolved calls and one example
        // of each simulated price. JSON still exports every row.
        if full
            || item.pricing.as_ref().is_some_and(|p| {
                p.origin == "simulation"
                    && simulations.insert((p.requested_model.clone(), p.profile.clone()))
            })
            || open
            || Some(turn) == triggering_turn
        {
            calls.push(item);
        }
    }
    for (name, stats) in timings {
        let node = nodes.get_mut(&name).expect("timed call belongs to a node");
        if let Some((mean, p95)) = stats.latency() {
            node.mean_latency_us = Some(mean);
            node.p95_latency_us = Some(p95);
        }
        node.mean_ttft_us = stats.ttft();
    }
    let triggering_node = calls
        .iter()
        .find(|c| Some(c.turn) == triggering_turn)
        .map(|c| c.node.clone());
    let mut warnings = Vec::new();
    let _events = crate::profile::span("warning_events");
    let prompt_refusals = read_events(tx, &id, &mut warnings)?;
    Ok(Report {
        schema_version: 1,
        session: id,
        status: if reason.is_some() { "tripped" } else { "open" },
        reason,
        triggering_turn,
        triggering_node,
        mode: settings.mode.name(),
        settled_microdollars: snap.spent,
        submicro_picos: snap.submicro_picos,
        outstanding_microdollars: snap.reserved,
        usage,
        nodes,
        calls,
        unresolved_calls,
        current_limits: policy.limits,
        last_limit_refusal: policy.last_refusal,
        warnings,
        prevention: Prevention {
            recorded_blocked_requests: admissions.len() + prompt_refusals.len(),
            admissions,
            prompt_refusals,
            admission_history: if has_feed {
                "latest 64 session feed events"
            } else {
                "no retained feed"
            },
            prompt_history_available: tx.table_exists(None, "prompt_events")?,
            counterfactual_cost_microdollars: None,
        },
    })
}

fn md(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .flat_map(|c| {
            if "\\|`*_[]<>&#!".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}
fn quantity(n: u128, unknown: usize) -> String {
    if unknown == 0 {
        n.to_string()
    } else {
        format!("{n} known + {unknown} unknown")
    }
}
impl Report {
    pub fn markdown(&self) -> String {
        let mut out = format!("# Scram report · {}\n\n", md(&self.session));
        match &self.reason {
            Some(reason) => {
                let why = match reason {
                    Reason::Budget => "lifetime budget reached".into(),
                    Reason::ToolLoop { .. } => "repeated tool call".into(),
                    Reason::Limit(hit) => md(&hit.summary()),
                    Reason::Reservation { .. } => "reservation exceeds budget".into(),
                };
                write!(out, "**Tripped** — {why}. ").unwrap();
                if let Some(turn) = self
                    .calls
                    .iter()
                    .find(|c| Some(c.turn) == self.triggering_turn)
                {
                    write!(
                        out,
                        "Turn {} ({}) {}.",
                        turn.turn,
                        md(&turn.node),
                        turn.status
                    )
                    .unwrap();
                } else {
                    out.push_str("No triggering turn recorded.");
                }
                if let Reason::ToolLoop { turns, .. } = reason {
                    write!(out, " Matching turns {turns:?}.").unwrap();
                }
            }
            None => {
                write!(
                    out,
                    "**Open** — no session breaker trip. Recorded advisory warnings: {}.",
                    self.warnings.len()
                )
                .unwrap();
            }
        }
        out.push('\n');
        for hit in self.current_limits.iter().filter(|h| h.blocked) {
            writeln!(out, "\nCurrent limit — {}.", md(&hit.summary())).unwrap();
        }
        if let Some(hit) = &self.last_limit_refusal {
            writeln!(out, "\nLast limit refusal — {}.", md(&hit.summary())).unwrap();
        }
        let p = &self.prevention;
        write!(
            out,
            "\n**{} recorded {} blocked before dispatch.**",
            p.recorded_blocked_requests,
            if p.recorded_blocked_requests == 1 {
                "request"
            } else {
                "requests"
            }
        )
        .unwrap();
        let mut grouped = BTreeMap::new();
        for b in &p.admissions {
            *grouped
                .entry((&b.node, &b.detail, b.after_trip))
                .or_insert(0usize) += 1;
        }
        for ((node, detail, after), count) in grouped {
            write!(
                out,
                " {} × {count}{}",
                md(node),
                if after == Some(true) {
                    " after the trip"
                } else {
                    ""
                }
            )
            .unwrap();
            if let Some(detail) = detail {
                write!(out, " ({})", md(detail)).unwrap();
            }
            out.push('.');
        }
        for r in &p.prompt_refusals {
            write!(
                out,
                " Request cap for {} ({}, observed {}, cap {}).",
                md(r["node"].as_str().unwrap_or("unknown")),
                md(r["code"].as_str().unwrap_or("unknown")),
                r["observed"],
                r["cap"]
            )
            .unwrap();
        }
        write!(out, "\nAdmission history covers {}. ", p.admission_history).unwrap();
        out.push_str(if p.prompt_history_available {
            "Prompt refusals counted separately from their durable records."
        } else {
            "Prompt history unavailable."
        });
        out.push_str(" Older admission refusals may have expired. Requests may include retries. Counterfactual cost is unknown.\n");
        for warning in &self.warnings {
            let m = &warning.metadata;
            let node = md(m["node"].as_str().unwrap_or("unknown"));
            match warning.kind.as_str() {
                "tool_retry" => writeln!(
                    out,
                    "\nTool-retry warning for {node} — {} on calls {} ({}).",
                    md(m["tool"].as_str().unwrap_or("unknown")),
                    m["calls"],
                    m["outcomes"]
                ),
                "semantic" => writeln!(
                    out,
                    "\nSemantic warning for {node} — call pairs {}, cosine {}, threshold {}.",
                    m["pairs"], m["score"], m["threshold"]
                ),
                _ => writeln!(
                    out,
                    "\nContext-growth warning for {node} — turn {} had {} tokens, turn {} had {}.",
                    m["previous_call"],
                    m["previous_tokens"],
                    m["current_call"],
                    m["current_tokens"]
                ),
            }
            .unwrap();
        }
        write!(
            out,
            "\n**Accounting** · {} · {} settled · {} outstanding · {} unresolved\n",
            self.mode,
            crate::ledger::exact_dollars(self.settled_microdollars, self.submicro_picos),
            dollars(self.outstanding_microdollars),
            self.unresolved_calls.len()
        )
        .unwrap();
        let simulations: std::collections::BTreeSet<_> = self
            .calls
            .iter()
            .filter_map(|c| c.pricing.as_ref())
            .filter(|p| p.origin == "simulation")
            .map(|p| (&p.requested_model, &p.profile))
            .collect();
        for (model, profile) in simulations {
            writeln!(
                out,
                "Simulated pricing for {} uses {}.",
                md(model),
                md(profile)
            )
            .unwrap();
        }
        for c in self.calls.iter().filter(|c| c.status == "open") {
            writeln!(
                out,
                "- Turn {} ({}) holds {}.",
                c.turn,
                md(&c.node),
                dollars(c.outstanding_microdollars)
            )
            .unwrap();
        }
        writeln!(
            out,
            "\nInput/output tokens: {} / {}. Completed calls by usage source: {}.",
            quantity(
                self.usage.known_input_tokens,
                self.usage.unknown_input_calls
            ),
            quantity(
                self.usage.known_output_tokens,
                self.usage.unknown_output_calls
            ),
            if self.usage.calls_by_usage_source.is_empty() {
                "none".into()
            } else {
                self.usage
                    .calls_by_usage_source
                    .iter()
                    .map(|(s, n)| format!("{n} {}", md(s)))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        )
        .unwrap();
        out.push_str("\n| Node | Admitted | Settled spend | Input | Output | Mean / P95 latency (ms) | Mean TTFT (ms) |\n|---|---:|---:|---:|---:|---:|---:|\n");
        let ms = |v: Option<f64>| {
            v.map(|v| format!("{:.2}", v / 1000.))
                .unwrap_or_else(|| "—".into())
        };
        for (name, n) in &self.nodes {
            writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} / {} | {} |",
                md(name),
                n.admitted_calls,
                crate::ledger::exact_dollars(n.settled_microdollars, n.submicro_picos),
                quantity(n.usage.known_input_tokens, n.usage.unknown_input_calls),
                quantity(n.usage.known_output_tokens, n.usage.unknown_output_calls),
                ms(n.mean_latency_us),
                ms(n.p95_latency_us.map(|v| v as f64)),
                ms(n.mean_ttft_us)
            )
            .unwrap();
        }
        out.push_str("\nTiming uses each node’s latest 128 timed settlements by call ID. TTFT uses recorded samples only.\n");
        out
    }
}
