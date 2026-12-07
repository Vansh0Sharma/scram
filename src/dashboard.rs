//! Read model for the dashboard. A reader can be paused or dropped without
//! registering a consumer on the writer. The event cursor is per session.
use crate::{
    database::{Database, Error},
    ledger::{Ledger, Money},
    state::{Call, Reason, Settings},
};
use rusqlite::{Row, params};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

pub fn label(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .take(80)
        .collect()
}
pub fn trip_text(reason: &Reason) -> String {
    match reason {
        Reason::Limit(hit) => hit.summary(),
        Reason::ToolLoop { node, turns } => {
            format!("TRIPPED {}  matching turns {turns:?}", label(node))
        }
        Reason::Budget => "TRIPPED budget reached".into(),
        Reason::Reservation { .. } => "reservation exceeds available budget".into(),
    }
}
#[derive(Default)]
pub struct NodeStats {
    pub calls: u64,
    pub input: Option<u128>,
    pub output: Option<u128>,
    pub cost: Money,
    pub submicro_picos: u32,
    // Last 128 timed, settled calls per node, ordered by admission ID.
    timings: BTreeMap<u64, (u64, Option<u64>, u32, bool)>,
}
impl NodeStats {
    pub(crate) fn add_settlement(
        &mut self,
        id: u64,
        input: Option<u32>,
        output: Option<u32>,
        http: Option<&crate::state::HttpAccounting>,
    ) {
        if let Some(input) = input {
            *self.input.get_or_insert(0) += u128::from(input);
        }
        if let Some(output) = output {
            *self.output.get_or_insert(0) += u128::from(output);
        }
        if let Some(http) = http {
            let stream = http.stream.as_ref();
            if let Some(us) = stream.map(|m| m.duration_us).or(http.duration_us) {
                self.timings.insert(
                    id,
                    (
                        us,
                        stream.and_then(|m| m.ttft_us),
                        output.unwrap_or_default(),
                        stream.is_some() && output.is_some(),
                    ),
                );
                if self.timings.len() > 128 {
                    self.timings.pop_first();
                }
            }
        }
    }
    pub fn latency(&self) -> Option<(f64, u64)> {
        let mut samples: Vec<_> = self.timings.values().map(|t| t.0).collect();
        if samples.is_empty() {
            return None;
        }
        samples.sort_unstable();
        Some((
            samples.iter().map(|v| *v as f64).sum::<f64>() / samples.len() as f64,
            samples[(95 * samples.len()).div_ceil(100) - 1],
        ))
    }
    pub fn ttft(&self) -> Option<f64> {
        let mut n = 0;
        let sum = self
            .timings
            .values()
            .filter_map(|v| v.1)
            .map(|v| {
                n += 1;
                v as f64
            })
            .sum::<f64>();
        (n > 0).then(|| sum / f64::from(n))
    }
    pub fn rate(&self) -> Option<f64> {
        let mut us = 0u128;
        let mut tokens = 0u128;
        for &(duration, _, output, stream) in self.timings.values() {
            if stream && duration > 0 {
                us += u128::from(duration);
                tokens += u128::from(output);
            }
        }
        (us > 0).then(|| tokens as f64 * 1e6 / us as f64)
    }
}
#[derive(Default)]
pub struct Dashboard {
    pub policy: crate::state::PolicyView,
    pub sessions: Vec<String>,
    pub selected: String,
    pub settings: Option<Settings>,
    pub spent: Money,
    pub submicro_picos: u32,
    pub reserved: Money,
    pub trip: Option<Reason>,
    pub nodes: BTreeMap<String, NodeStats>,
    pub feed: Vec<(i64, String)>,
    stamp: Option<(i64, u64)>,
    last_id: u64,
    open: BTreeSet<u64>,
}
#[derive(Deserialize)]
struct Totals {
    ledger: Ledger,
    trip: Option<Reason>,
}

impl Dashboard {
    fn apply(&mut self, row: &Row) -> Result<(), Error> {
        let id = u64::try_from(row.get::<_, i64>(0)?)?;
        let call: Call = serde_json::from_str(&row.get::<_, String>(1)?)?;
        let status: String = row.get(2)?;
        let node = self.nodes.entry(call.node.clone()).or_default();
        if id > self.last_id {
            node.calls += 1;
            self.last_id = id;
        } else if !self.open.contains(&id) {
            return Ok(());
        }
        if status == "open" {
            self.open.insert(id);
            return Ok(());
        }
        self.open.remove(&id);
        let fraction = (call
            .http
            .as_ref()
            .and_then(|h| h.cost_picodollars)
            .unwrap_or_default()
            % 1_000_000) as u32;
        (node.cost, node.submicro_picos) = crate::ledger::add_cost(
            node.cost,
            node.submicro_picos,
            row.get::<_, String>(3)?.parse::<Money>()?,
            fraction,
        )
        .ok_or("node spend overflow")?;
        if status == "settled" {
            let input = call.settled_input();
            node.add_settlement(id, input, row.get(4)?, call.http.as_ref());
        }
        Ok(())
    }
}
impl Database {
    pub fn dashboard(
        &self,
        mut view: Dashboard,
        selected: String,
        force: bool,
    ) -> Result<Dashboard, Error> {
        let clock = self.1.clone();
        self.run(move |conn| {
            let now=clock.now();
            let stamp = (conn.query_row("PRAGMA data_version", [], |r| r.get(0))?, conn.total_changes());
            if !force && view.selected == selected && view.stamp == Some(stamp) && view.policy.next_expiry.is_none_or(|at|at>now) {
                return Ok(view);
            }
            let tx = conn.transaction()?;
            let sessions = tx.prepare("SELECT id FROM sessions ORDER BY id")?
                .query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>,_>>()?;
            let Some(id) = sessions.iter().find(|s| **s == selected).or(sessions.first()).cloned() else {
                return Ok(Dashboard { stamp: Some(stamp), ..Default::default() });
            };
            let cursor = view.feed.last().map(|e| e.0);
            let (settings, state): (String,String) = tx.query_row(
                "SELECT settings,state FROM sessions WHERE id=?1", [&id], |r| Ok((r.get(0)?,r.get(1)?)))?;
            let mut stmt = tx.prepare(
                "SELECT seq,turn,description FROM dashboard_events WHERE session=?1 ORDER BY seq")?;
            let events = stmt.query_map([&id], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,String>(2)?)))?
                .collect::<Result<Vec<_>,_>>()?;
            let missed = match cursor {
                Some(n) => events.first().is_none_or(|e| e.0 > n),
                None => !events.is_empty(),
            };
            if force || view.selected != id || missed {
                view = Dashboard::default();
                let mut calls = tx.prepare(
                    "SELECT id,admission,status,actual_cost,output_tokens FROM calls WHERE session=?1 ORDER BY id")?;
                let mut rows = calls.query([&id])?;
                while let Some(row) = rows.next()? { view.apply(row)?; }
            } else {
                let changed: BTreeSet<_> = events.iter().filter(|e| cursor.is_none_or(|n| e.0>n)).filter_map(|e|e.1).collect();
                let mut calls = tx.prepare(
                    "SELECT id,admission,status,actual_cost,output_tokens FROM calls WHERE session=?1 AND id=?2")?;
                for turn in changed {
                    let mut rows = calls.query(params![id,turn])?;
                    if let Some(row) = rows.next()? { view.apply(row)?; }
                }
            }
            let totals: Totals = serde_json::from_str(&state)?;
            view.spent = totals.ledger.spent;
            view.submicro_picos=totals.ledger.submicro_picos;
            view.reserved = totals.ledger.reserved;
            view.trip = totals.trip;
            let settings:Settings=serde_json::from_str(&settings)?;
            if settings.limits.enabled(){let full:crate::state::Session=serde_json::from_str(&state)?;view.policy=full.policy_view(settings,now);}
            view.settings=Some(settings);
            view.selected = id;
            view.sessions = sessions;
            view.stamp = Some(stamp);
            view.feed = events.into_iter().map(|(seq,id,msg)| {
                (seq, if let Some(id)=id {format!("turn {id}  {msg}")} else {msg})
            }).collect();
            Ok(view)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ledger::Quote,
        state::{Mode, Settings, StreamMetrics},
    };
    fn setup() -> Database {
        let db = Database::memory().unwrap();
        db.resume(
            "s",
            Settings {
                limits: Default::default(),
                budget: 1_000_000,
                mode: Mode::Measured,
                repeats: 3.try_into().unwrap(),
            },
        )
        .unwrap();
        db
    }
    fn quote() -> Quote {
        Quote {
            input: 10,
            max_output: 10,
            input_rate: 1,
            output_rate: 2,
        }
    }
    #[test]
    fn aggregation_tracks_open_settled_resolved_and_missing_samples() {
        let db = setup();
        let first = db.admit_http("s", "n", quote()).unwrap().unwrap();
        let mut view = db.dashboard(Default::default(), "s".into(), false).unwrap();
        assert_eq!(view.nodes["n"].input, None);
        db.finish_usage(
            "s",
            first,
            Some((4, "provider-reported", None)),
            8,
            vec![],
            (
                Some(StreamMetrics {
                    duration_us: 4000,
                    ttft_us: Some(1000),
                    ..Default::default()
                }),
                None,
            ),
        )
        .unwrap();
        let second = db.admit_http("s", "n", quote()).unwrap().unwrap();
        db.finish_usage(
            "s",
            second,
            Some((3, "provider-reported", Some(2000))),
            2,
            vec![],
            (None, None),
        )
        .unwrap();
        let third = db.admit("s", "n", quote()).unwrap().unwrap();
        db.resolve("s", third, 77).unwrap();
        db.admit("s", "n", quote()).unwrap().unwrap();
        for _ in 0..2 {
            view = db.dashboard(view, "s".into(), false).unwrap();
        }
        let n = &view.nodes["n"];
        assert_eq!(
            (n.calls, n.cost, n.input, n.output),
            (4, 104, Some(7), Some(10))
        );
        assert_eq!(n.latency(), Some((3000., 4000)));
        assert_eq!(n.ttft(), Some(1000.));
        assert_eq!(n.rate(), Some(2000.));
    }
    #[test]
    fn missed_window_recovers_totals_and_durable_trip() {
        let db = setup();
        let id = db.admit("s", "n", quote()).unwrap().unwrap();
        let stale = db.dashboard(Default::default(), "s".into(), false).unwrap();
        db.settle("s", id, 1, None).unwrap();
        for _ in 0..39 {
            let id = db.admit("s", "n", quote()).unwrap().unwrap();
            db.settle("s", id, 1, None).unwrap();
        }
        for _ in 0..3 {
            let id = db.admit("s", "n", quote()).unwrap().unwrap();
            db.settle(
                "s",
                id,
                1,
                Some(crate::detector::Tool {
                    name: "lookup".into(),
                    args: serde_json::json!({"secret":"private"}),
                }),
            )
            .unwrap();
        }
        assert!(db.admit("s", "sibling", quote()).unwrap().is_err());
        let view = db.dashboard(stale, "s".into(), false).unwrap();
        assert_eq!(view.feed.len(), 64);
        assert_eq!(view.nodes["n"].calls, 43);
        assert_eq!(view.spent, 43 * 12);
        assert!(matches!(view.trip, Some(Reason::ToolLoop { .. })));
        assert!(view.feed.last().unwrap().1.contains("BLOCKED sibling"));
        assert!(!format!("{:?}", view.feed).contains("private"));
    }
}
