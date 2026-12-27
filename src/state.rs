use crate::detector::{Detector, Tool, WINDOW};
use crate::ledger::{Ledger, Money, Quote, Usage};
use crate::policy::{Amount, Check, Clock, LimitStatus, Limits, Scope, Settlement, Unit};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Measured,
    Strict,
}
impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Measured => "measured-stop",
            Self::Strict => "strict-reserve",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub limits: Limits,
    pub budget: Money,
    pub mode: Mode,
    pub repeats: NonZeroUsize,
}
impl Settings {
    pub fn validate(self) -> Result<(), String> {
        if self.repeats.get() > WINDOW {
            return Err(format!("--max-tool-repeats must be in 1..={WINDOW}"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    Budget,
    Limit(Box<LimitStatus>),
    Reservation { open: Money, requested: Money },
    ToolLoop { node: String, turns: Vec<u64> },
}
#[derive(Debug, PartialEq, Eq)]
pub struct Blocked {
    pub submicro_picos: u32,
    pub session: String,
    pub reason: Reason,
    pub spent: Money,
}
#[derive(Debug, PartialEq, Eq)]
pub enum SettlementError {
    UnknownCall,
    AlreadySettled,
    OutputLimitExceeded,
    SpendOverflow,
}

#[derive(Default, Serialize, Deserialize)]
struct Node {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_history: Option<crate::prompt::Growth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    semantic_turn: Option<u64>,
    #[serde(default)]
    spent: Money,
    #[serde(default)]
    submicro_picos: u32,
    #[serde(default)]
    held: Amount,
    calls: u64,
    usage: Usage,
    unknown_usage_calls: u64,
    detector: Detector,
}
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Session {
    ledger: Ledger,
    #[serde(default)]
    window: Vec<Settlement>,
    #[serde(default)]
    last_refusal: Option<LimitStatus>,
    nodes: HashMap<String, Node>,
    trip: Option<Reason>,
    open: usize,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Call {
    pub node: String,
    pub quote: Quote,
    pub reservation: Money,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpAccounting>,
}
impl Call {
    pub(crate) fn settled_input(&self) -> Option<u32> {
        match &self.http {
            Some(http) => http.input,
            None => Some(self.quote.input),
        }
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) struct HttpAccounting {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<crate::pricing::Price>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_components: Option<crate::pricing::Components>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_picodollars: Option<u128>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<crate::prompt::Audit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_us: Option<u64>,
    pub source: String,
    pub input: Option<u32>,
    pub unresolved_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamMetrics>,
}
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct StreamMetrics {
    pub reported_input: Option<u32>,
    pub reported_output: Option<u32>,
    pub output_bytes_observed: u64,
    pub completed_tools: usize,
    pub pending_tools: usize,
    pub ttft_us: Option<u64>,
    pub duration_us: u64,
    pub output_tokens_per_second: Option<f64>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub submicro_picos: u32,
    pub spent: Money,
    pub reserved: Money,
    pub open: usize,
    pub trip: Option<Reason>,
}

pub(crate) enum Completion {
    Provider {
        input: Option<u32>,
        output: u32,
        tools: Vec<Tool>,
    },
    Operator {
        cost: Money,
    },
}
impl Session {
    pub(crate) fn tool_history(&self, n: &str) -> impl DoubleEndedIterator<Item = &(u64, Tool)> {
        self.nodes
            .get(n)
            .into_iter()
            .flat_map(|node| node.detector.history())
    }
    pub(crate) fn observe_prompt(
        &mut self,
        node: &str,
        id: u64,
        audit: Option<&crate::prompt::Audit>,
    ) -> Option<crate::prompt::GrowthWarning> {
        crate::prompt::Growth::observe(&mut self.nodes.get_mut(node)?.prompt_history, id, audit)
    }
    pub(crate) fn mark_semantic(&mut self, node: &str, id: u64) -> Option<u64> {
        self.nodes
            .get_mut(node)
            .expect("admitted node")
            .semantic_turn
            .replace(id)
    }
    fn checks(
        &self,
        settings: Settings,
        node: Option<&str>,
        quote: Amount,
        strict: bool,
        now: u64,
    ) -> Vec<LimitStatus> {
        let limits = settings.limits;
        let mut statuses = Vec::new();
        let mut total = Amount::default();
        let mut held = Amount::default();
        for n in self.nodes.values() {
            total.tokens += n.usage.input + n.usage.output;
            total.unknown += n.unknown_usage_calls;
            held.sum(n.held);
        }
        let mut check = Check {
            used: total,
            held,
            quote,
            strict,
            now,
            window: &self.window,
        };
        if let Some(cap) = limits.session_tokens {
            statuses.push(check.status(Scope::Session, None, Unit::Tokens, cap));
        }
        if let Some(name) = node {
            statuses.extend(self.node_checks(settings, name, quote, strict, now));
        }
        if limits.rolling() {
            check.held = held;
            check.used = Amount::default();
            for e in self.window.iter().filter(|e| e.expires() > now) {
                check.used.sum(e.used);
            }
            for (unit, cap) in [
                (Unit::Microdollars, limits.minute_dollars),
                (Unit::Tokens, limits.minute_tokens),
            ] {
                if let Some(cap) = cap {
                    statuses.push(check.status(Scope::RollingMinute, None, unit, cap));
                }
            }
        }
        statuses
    }
    fn node_checks(
        &self,
        settings: Settings,
        name: &str,
        quote: Amount,
        strict: bool,
        now: u64,
    ) -> Vec<LimitStatus> {
        let n = self.nodes.get(name);
        let check = Check {
            used: n.map_or_else(Amount::default, |n| Amount {
                dollars: n.spent,
                submicro_picos: n.submicro_picos,
                tokens: n.usage.input + n.usage.output,
                unknown: n.unknown_usage_calls,
            }),
            held: n.map_or_else(Amount::default, |n| n.held),
            quote,
            strict,
            now,
            window: &[],
        };
        [
            (Unit::Microdollars, settings.limits.node_dollars),
            (Unit::Tokens, settings.limits.node_tokens),
        ]
        .into_iter()
        .filter_map(|(unit, limit)| {
            limit.map(|cap| check.status(Scope::Node, Some(name), unit, cap))
        })
        .collect()
    }
    pub(crate) fn policy_view(&self, settings: Settings, now: u64) -> PolicyView {
        let mut view = PolicyView {
            unknown_token_calls: self.nodes.values().map(|n| n.unknown_usage_calls).sum(),
            last_refusal: self.last_refusal.clone(),
            ..Default::default()
        };
        if !settings.limits.enabled() {
            return view;
        }
        // Inspect remaining capacity for one more unit. Strict requests for
        // less (including a zero-cost request) still use their actual quote.
        let probe = Amount {
            dollars: 1,
            submicro_picos: 0,
            tokens: 1,
            unknown: 0,
        };
        let strict = settings.mode == Mode::Strict;
        view.limits = self.checks(settings, None, probe, strict, now);
        let mut names: Vec<_> = self.nodes.keys().collect();
        if let Some(name) = self.last_refusal.as_ref().and_then(|hit| hit.node.as_ref())
            && !self.nodes.contains_key(name)
        {
            names.push(name);
        }
        names.sort();
        for node in names {
            view.limits
                .extend(self.node_checks(settings, node, probe, strict, now));
        }
        view.next_expiry = self
            .window
            .iter()
            .map(Settlement::expires)
            .find(|at| *at > now);
        view
    }

    pub fn admit(
        &mut self,
        settings: Settings,
        session: &str,
        node: &str,
        quote: Quote,
        now: u64,
    ) -> Result<Call, Blocked> {
        let reservation = if settings.mode == Mode::Strict {
            quote.cost(quote.max_output)
        } else {
            0
        };
        let quoted = Amount {
            dollars: reservation,
            submicro_picos: 0,
            tokens: u128::from(quote.input) + u128::from(quote.max_output),
            unknown: 0,
        };
        let ledger = &self.ledger;
        let remaining = settings
            .budget
            .checked_sub(ledger.spent)
            .and_then(|v| v.checked_sub(ledger.reserved));
        let reason = self
            .trip
            .clone()
            .or_else(|| {
                if settings.limits.unlimited_session_dollars {
                    return None;
                }
                match settings.mode {
                    Mode::Measured if ledger.spent >= settings.budget => Some(Reason::Budget),
                    Mode::Strict if remaining.is_none_or(|v| reservation > v) => {
                        Some(Reason::Reservation {
                            open: ledger.reserved,
                            requested: reservation,
                        })
                    }
                    _ => None,
                }
            })
            .or_else(|| {
                if !settings.limits.enabled() {
                    return None;
                }
                let mut failures = self
                    .checks(
                        settings,
                        Some(node),
                        quoted,
                        settings.mode == Mode::Strict,
                        now,
                    )
                    .into_iter()
                    .filter(|d| d.blocked);
                let mut hit = failures.next()?;
                // A retry must satisfy both minute caps, including held reservations.
                for other in failures {
                    hit.retry_after_ms = hit
                        .retry_after_ms
                        .zip(other.retry_after_ms)
                        .map(|(a, b)| a.max(b));
                }
                self.last_refusal = Some(hit.clone());
                Some(Reason::Limit(Box::new(hit)))
            });
        // The trip records the triggering settlement. A rejection describes current usage,
        // which may include later settlements of previously admitted calls.
        let reason = match reason {
            Some(Reason::Limit(hit)) if hit.scope == Scope::Session && self.trip.is_some() => self
                .checks(settings, None, quoted, settings.mode == Mode::Strict, now)
                .into_iter()
                .find(|d| d.scope == Scope::Session)
                .map(|d| Reason::Limit(Box::new(d))),
            other => other,
        };
        if let Some(reason) = reason {
            return Err(Blocked {
                submicro_picos: self.ledger.submicro_picos,
                session: session.into(),
                reason,
                spent: self.ledger.spent,
            });
        }
        if settings.mode == Mode::Strict && settings.limits.enabled() {
            self.nodes.entry(node.into()).or_default().held.sum(quoted);
        }
        self.ledger.reserved += reservation;

        self.open += 1;
        self.nodes.entry(node.into()).or_default().calls += 1;
        Ok(Call {
            node: node.into(),
            quote,
            reservation,
            http: None,
        })
    }
    pub fn finish(
        &mut self,
        settings: Settings,
        id: u64,
        call: &Call,
        completion: Completion,
        now: u64,
    ) -> Result<Money, SettlementError> {
        let mut fraction = 0;
        let cost = match &completion {
            Completion::Provider { output, .. } if *output > call.quote.max_output => {
                return Err(SettlementError::OutputLimitExceeded);
            }
            Completion::Provider { input, output, .. } => {
                let quote = Quote {
                    input: input.unwrap_or(call.quote.input),
                    ..call.quote
                };
                if let Some(exact) = call.http.as_ref().and_then(|h| h.cost_picodollars) {
                    fraction = (exact % 1_000_000) as u32;
                    exact / 1_000_000
                } else {
                    quote.cost(*output)
                }
            }
            Completion::Operator { cost } => *cost,
        };
        (self.ledger.spent, self.ledger.submicro_picos) = crate::ledger::add_cost(
            self.ledger.spent,
            self.ledger.submicro_picos,
            cost,
            fraction,
        )
        .ok_or(SettlementError::SpendOverflow)?;
        self.ledger.reserved -= call.reservation;
        self.open -= 1;
        let node = self.nodes.get_mut(&call.node).expect("admitted node");
        let tokens = match &completion {
            Completion::Provider { input, output, .. } => {
                Some(u128::from(input.unwrap_or(call.quote.input)) + u128::from(*output))
            }
            Completion::Operator { .. } => None,
        };
        if settings.limits.enabled() {
            (node.spent, node.submicro_picos) =
                crate::ledger::add_cost(node.spent, node.submicro_picos, cost, fraction)
                    .ok_or(SettlementError::SpendOverflow)?;
            if settings.mode == Mode::Strict {
                node.held.release(Amount {
                    dollars: call.reservation,
                    submicro_picos: 0,
                    tokens: u128::from(call.quote.input) + u128::from(call.quote.max_output),
                    unknown: 0,
                });
            }
            if settings.limits.rolling() {
                self.window.retain(|e| e.expires() > now);
                let used = Amount {
                    dollars: cost,
                    submicro_picos: fraction,
                    tokens: tokens.unwrap_or_default(),
                    unknown: u64::from(tokens.is_none()),
                };
                match self.window.binary_search_by_key(&now, |e| e.at) {
                    Ok(i) => self.window[i].used.sum(used),
                    Err(i) => self.window.insert(i, Settlement { at: now, used }),
                }
            }
        }
        match completion {
            Completion::Provider {
                input,
                output,
                tools,
            } => {
                node.usage.input += u128::from(input.unwrap_or(call.quote.input));
                node.usage.output += u128::from(output);
                self.record_tools(settings, id, call, tools);
            }
            Completion::Operator { .. } => node.unknown_usage_calls += 1,
        }
        if !settings.limits.unlimited_session_dollars
            && (settings.mode == Mode::Measured && self.ledger.spent >= settings.budget
                || self.ledger.spent > settings.budget)
        {
            self.trip.get_or_insert(Reason::Budget);
        }
        if settings.limits.session_tokens.is_some()
            && self.trip.is_none()
            && let Some(hit) = self
                .checks(
                    settings,
                    None,
                    Amount::default(),
                    settings.mode == Mode::Strict,
                    now,
                )
                .into_iter()
                .find(|hit| hit.scope == Scope::Session && hit.blocked)
        {
            self.trip = Some(Reason::Limit(Box::new(hit)));
        }
        Ok(cost)
    }
    pub(crate) fn record_tools(
        &mut self,
        settings: Settings,
        id: u64,
        call: &Call,
        tools: Vec<Tool>,
    ) {
        let node = self.nodes.get_mut(&call.node).expect("admitted node");
        for tool in tools {
            if let Some(turns) = node.detector.record(id, tool, settings.repeats.get()) {
                self.trip.get_or_insert_with(|| Reason::ToolLoop {
                    node: call.node.clone(),
                    turns,
                });
            }
        }
    }
    pub(crate) fn trip(&self) -> Option<&Reason> {
        self.trip.as_ref()
    }
    pub fn snapshot(&self) -> Snapshot {
        let _timer = crate::profile::span("snapshot");
        Snapshot {
            submicro_picos: self.ledger.submicro_picos,
            spent: self.ledger.spent,
            reserved: self.ledger.reserved,
            open: self.open,
            trip: self.trip.clone(),
        }
    }
}
#[derive(Default)]
pub struct PolicyView {
    pub limits: Vec<LimitStatus>,
    pub last_refusal: Option<LimitStatus>,
    pub next_expiry: Option<u64>,
    pub unknown_token_calls: u64,
}

#[derive(Default)]
struct Book {
    sessions: HashMap<String, Session>,
    last_id: u64,
    open: HashMap<u64, (String, Call)>,
}
#[derive(Clone)]
pub struct Engine {
    book: Arc<Mutex<Book>>,
    clock: Clock,
    settings: Settings,
}
impl Engine {
    pub fn new(budget: Money, mode: Mode, repeats: NonZeroUsize) -> Self {
        let settings = Settings {
            limits: Default::default(),
            budget,
            mode,
            repeats,
        };
        Self::configured(settings, Clock::default())
    }
    pub fn configured(settings: Settings, clock: Clock) -> Self {
        settings.validate().expect("valid detector threshold");
        Self {
            book: Default::default(),
            clock,
            settings,
        }
    }
    pub fn admit(&self, session: &str, node: &str, quote: Quote) -> Result<u64, Blocked> {
        let mut book = self.book.lock().unwrap();
        let id = book.last_id.checked_add(1).expect("call IDs exhausted");
        let call = book.sessions.entry(session.into()).or_default().admit(
            self.settings,
            session,
            node,
            quote,
            self.clock.now(),
        )?;
        book.last_id = id;
        book.open.insert(id, (session.into(), call));
        Ok(id)
    }
    pub fn settle(
        &self,
        id: u64,
        output: u32,
        tool: Option<Tool>,
    ) -> Result<Snapshot, SettlementError> {
        let mut book = self.book.lock().unwrap();
        let Book {
            sessions,
            open,
            last_id,
        } = &mut *book;
        let Some((session, call)) = open.get(&id) else {
            return Err(if id > 0 && id <= *last_id {
                SettlementError::AlreadySettled
            } else {
                SettlementError::UnknownCall
            });
        };
        let state = sessions.get_mut(session).unwrap();
        state.finish(
            self.settings,
            id,
            call,
            Completion::Provider {
                input: None,
                output,
                tools: tool.into_iter().collect(),
            },
            self.clock.now(),
        )?;
        open.remove(&id);
        Ok(state.snapshot())
    }
    pub fn snapshot(&self, session: &str) -> Option<Snapshot> {
        self.book
            .lock()
            .unwrap()
            .sessions
            .get(session)
            .map(Session::snapshot)
    }
    pub fn usage(&self, session: &str, node: &str) -> Option<Usage> {
        Some(
            self.book
                .lock()
                .unwrap()
                .sessions
                .get(session)?
                .nodes
                .get(node)?
                .usage,
        )
    }
}
