//! Outcomes are joined to the existing bounded exact-tool history only when a
//! client sends results. No similarity work runs on the SSE pump.
use crate::{
    database::{Database, Error},
    detector::Tool,
    proxy::config::Dialect,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS retry_seen(key BLOB PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS retry_ids(
 key BLOB PRIMARY KEY, scope BLOB NOT NULL, turn INTEGER NOT NULL, slot INTEGER NOT NULL,
 outcome TEXT, covered INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS retry_scope ON retry_ids(scope);
CREATE INDEX IF NOT EXISTS retry_by_origin ON retry_ids(turn,slot);
CREATE TABLE IF NOT EXISTS retry_warnings(
 seq INTEGER PRIMARY KEY, session TEXT NOT NULL, metadata TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS retry_by_session ON retry_warnings(session,seq);";

fn valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256
}
fn key(s: &str, n: &str, d: Dialect, id: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    for part in [
        s,
        n,
        match d {
            Dialect::Openai => "openai",
            Dialect::Anthropic => "anthropic",
        },
        id,
    ] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    }
    h.finalize().into()
}

/// Slots count backwards so eviction from the front of the exact history
/// cannot renumber surviving invocations from a multi-tool turn.
pub(crate) struct Origins {
    dialect: Dialect,
    ids: Vec<Option<String>>,
}
impl Origins {
    pub fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            ids: Vec::new(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.ids.iter().all(Option::is_none)
    }
    pub fn push(&mut self, id: Option<&str>) {
        self.ids.push(id.filter(|id| valid(id)).map(str::to_owned));
    }
    pub fn register(self, c: &Connection, s: &str, n: &str, turn: u64) -> Result<(), Error> {
        if self.ids.is_empty() {
            return Ok(());
        }
        let scope = key(s, n, self.dialect, "");
        let count = self.ids.len();
        let mut seen = c.prepare_cached("INSERT OR IGNORE INTO retry_seen(key) VALUES(?1)")?;
        let mut insert =
            c.prepare_cached("INSERT INTO retry_ids(key,scope,turn,slot) VALUES(?1,?2,?3,?4)")?;
        for (index, id) in self.ids.into_iter().enumerate() {
            if let Some(id) = id {
                let digest = key(s, n, self.dialect, &id);
                if seen.execute([&digest[..]])? == 0 {
                    // A reused provider ID cannot identify either invocation.
                    c.execute("DELETE FROM retry_ids WHERE key=?1", [&digest[..]])?;
                } else if count - index <= crate::detector::WINDOW {
                    insert.execute(params![
                        &digest[..],
                        &scope[..],
                        i64::try_from(turn)?,
                        (count - index - 1) as i64
                    ])?;
                }
            }
        }
        c.execute(
            "DELETE FROM retry_ids WHERE rowid IN
            (SELECT rowid FROM retry_ids WHERE scope=?1 ORDER BY rowid DESC LIMIT -1 OFFSET ?2)",
            params![&scope[..], crate::detector::WINDOW as i64],
        )?;
        Ok(())
    }
}

fn payload(v: &Value) -> &'static str {
    if v.as_array().is_some_and(Vec::is_empty) {
        return "empty";
    }
    if let Some(o) = v.as_object()
        && o.len() == 1
    {
        if let Some(ok) = v["ok"].as_bool() {
            return if ok { "success" } else { "error" };
        }
        if let Some(rows) = v["results"].as_array() {
            return if rows.is_empty() { "empty" } else { "success" };
        }
    }
    "unknown"
}
fn classify(v: &Value) -> &'static str {
    let v = match v.as_array().map(Vec::as_slice) {
        Some([block]) if block["type"] == "text" => &block["text"],
        _ => v,
    };
    if let Some(text) = v.as_str() {
        if text.trim().is_empty() {
            return "empty";
        }
        serde_json::from_str(text).map_or("unknown", |v: Value| payload(&v))
    } else {
        payload(v)
    }
}
pub(crate) type Outcomes = BTreeMap<String, &'static str>;
pub(crate) fn results(d: Dialect, v: &Value) -> Outcomes {
    let mut outcomes = Outcomes::new();
    let mut observe = |id: &Value, outcome| {
        if let Some(id) = id.as_str().filter(|s| valid(s)) {
            if outcomes.len() >= 128 && !outcomes.contains_key(id) {
                return;
            }
            outcomes
                .entry(id.to_owned())
                .and_modify(|old| {
                    if *old != outcome {
                        *old = "unknown"
                    }
                })
                .or_insert(outcome);
        }
    };
    for msg in v["messages"].as_array().into_iter().flatten().rev() {
        match d {
            Dialect::Openai if msg["role"] == "tool" => {
                observe(&msg["tool_call_id"], classify(&msg["content"]))
            }
            Dialect::Anthropic if msg["role"] == "user" => {
                for block in msg["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                    .filter(|b| b["type"] == "tool_result")
                {
                    let content = &block["content"];
                    let outcome = match block.get("is_error") {
                        Some(Value::Bool(true)) => "error",
                        None | Some(Value::Bool(false)) => classify(content),
                        _ => "unknown",
                    };
                    observe(&block["tool_use_id"], outcome);
                }
            }
            _ => {}
        }
    }
    outcomes
}

fn one_extra(long: &[&str], short: &[&str]) -> bool {
    let shared = long.iter().zip(short).take_while(|(a, b)| a == b).count();
    long[shared + 1..] == short[shared..]
}
fn edit(a: &Tool, b: &Tool) -> Option<&'static str> {
    let (a, b) = (a.args.as_object()?, b.args.as_object()?);
    if a.keys().ne(b.keys()) {
        return None;
    }
    let mut diffs = a.iter().filter(|(k, v)| Some(*v) != b.get(*k));
    let (field, v) = diffs.next()?;
    if diffs.next().is_some() || !matches!(field.as_str(), "q" | "query" | "search") {
        return None;
    }
    let (old, new) = (v.as_str()?, b[field].as_str()?);
    if old.len().max(new.len()) > 512 {
        return None;
    }
    let (old, new) = (old.to_ascii_lowercase(), new.to_ascii_lowercase());
    let a: Vec<_> = old.split_whitespace().collect();
    let b: Vec<_> = new.split_whitespace().collect();
    if a.is_empty() || b.is_empty() {
        return None;
    }
    if a == b {
        return Some("query case or spacing changed");
    }
    // Numbers often designate a page, ticket, date, or another search target.
    let numbered = |word: &&&str| word.bytes().any(|c| c.is_ascii_digit());
    if a.iter().filter(numbered).ne(b.iter().filter(numbered)) {
        return None;
    }
    if a.len() + 1 == b.len() && a.len() >= 2 && one_extra(&b, &a) {
        return Some("one query word added");
    }
    if b.len() + 1 == a.len() && b.len() >= 2 && one_extra(&a, &b) {
        return Some("one query word removed");
    }
    if a.len() == b.len() && a.len() >= 3 && a.iter().zip(b).filter(|(x, y)| **x != *y).count() == 1
    {
        return Some("one query word replaced");
    }
    None
}

struct Entry<'a> {
    turn: u64,
    slot: i64,
    tool: &'a Tool,
    outcome: String,
    covered: bool,
}
fn finish_run(c: &Connection, s: &str, n: &str, run: &[Entry<'_>]) -> Result<(), Error> {
    if run.len() < 3 {
        return Ok(());
    }
    if !run.iter().any(|e| e.covered) {
        // If outcomes were delivered together, report the first three in invocation order.
        let first = &run[..3];
        let tool = &first[0].tool.name;
        let calls: Vec<_> = first.iter().map(|e| e.turn).collect();
        let warning = json!({"session":s,"node":n,"tool":tool,"calls":calls,
            "slots_from_end":first.iter().map(|e|e.slot).collect::<Vec<_>>(),
            "outcomes":first.iter().map(|e|&e.outcome).collect::<Vec<_>>(),
            "changes":first.windows(2).map(|p|edit(p[0].tool,p[1].tool)).collect::<Vec<_>>()});
        c.execute(
            "INSERT INTO retry_warnings(session,metadata) VALUES(?1,?2)",
            params![s, warning.to_string()],
        )?;
        crate::database::event(
            c,
            s,
            Some(first[2].turn),
            format!(
                "WARNING tool retry {} {} calls={calls:?} outcomes={} changes={}",
                crate::dashboard::label(n),
                crate::dashboard::label(tool),
                warning["outcomes"],
                warning["changes"]
            ),
        )?;
    }
    for e in run.iter().filter(|e| !e.covered) {
        c.execute(
            "UPDATE retry_ids SET covered=1 WHERE turn=?1 AND slot=?2",
            params![i64::try_from(e.turn)?, e.slot],
        )?;
    }
    Ok(())
}

fn evaluate(tx: &Connection, s: &str, n: &str) -> Result<(), Error> {
    let (_, state) = crate::database::load(tx, s)?;
    let mut groups = BTreeMap::<&str, Vec<Entry>>::new();
    let mut last = None;
    let mut slot = 0i64;
    let mut lookup = tx.prepare_cached(
        "SELECT COALESCE(outcome,'unknown'),covered FROM retry_ids WHERE turn=?1 AND slot=?2",
    )?;
    for (turn, tool) in state.tool_history(n).rev() {
        if last != Some(*turn) {
            last = Some(*turn);
            slot = 0
        }
        let (outcome, covered) = lookup
            .query_row(params![i64::try_from(*turn)?, slot], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .unwrap_or_default();
        groups.entry(&tool.name).or_default().push(Entry {
            turn: *turn,
            slot,
            tool,
            outcome,
            covered,
        });
        slot += 1;
    }
    for entries in groups.into_values() {
        let mut run = Vec::<Entry>::new();
        for e in entries.into_iter().rev() {
            let bad = matches!(e.outcome.as_str(), "error" | "empty");
            if !bad || run.last().is_some_and(|p| edit(p.tool, e.tool).is_none()) {
                finish_run(tx, s, n, &run)?;
                run.clear();
            }
            if bad {
                run.push(e);
            }
        }
        finish_run(tx, s, n, &run)?;
    }
    Ok(())
}
impl Database {
    pub(crate) fn retry_results(
        &self,
        s: String,
        n: String,
        d: Dialect,
        results: Outcomes,
    ) -> Result<(), Error> {
        self.run(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut changed = false;
            {
                let mut update = tx.prepare_cached(
                    "UPDATE retry_ids SET outcome=CASE WHEN outcome IS NULL THEN ?2 ELSE 'unknown' END
                     WHERE key=?1 AND (outcome IS NULL OR (outcome<>?2 AND outcome<>'unknown'))"
                )?;
                for (id, outcome) in results {
                    changed |= update.execute(params![&key(&s, &n, d, &id)[..], outcome])? > 0;
                }
            }
            if changed {
                evaluate(&tx, &s, &n)?;
            }
            tx.commit()?;
            Ok(())
        })
    }
    pub fn retry_report(&self, session: &str) -> Result<Vec<String>, Error> {
        let s = session.to_owned();
        self.run(move |c| {
            if !c.table_exists(None, "retry_warnings")? {
                return Ok(Vec::new());
            }
            let mut q =
                c.prepare("SELECT metadata FROM retry_warnings WHERE session=?1 ORDER BY seq")?;
            Ok(q.query_map([s], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tool(args: Value) -> Tool {
        Tool {
            name: "lookup".into(),
            args,
        }
    }
    #[test]
    fn narrow_argument_edits_leave_progress_alone() {
        let a = tool(json!({"q":"incident logs","page":1,"scope":["a","b"]}));
        for (q, expected) in [
            ("incident LOGS", Some("query case or spacing changed")),
            ("incident recent logs", Some("one query word added")),
            ("billing report", None),
        ] {
            let b = tool(json!({"scope":["a","b"],"page":1,"q":q}));
            assert_eq!(edit(&a, &b), expected);
        }
        assert!(
            edit(
                &tool(json!({"q":"fetch logs page 1"})),
                &tool(json!({"q":"fetch logs page 2"}))
            )
            .is_none()
        );
        for args in [
            json!({"q":"incident logs","page":2,"scope":["a","b"]}),
            json!({"q":"incident LOGS","page":1,"scope":["b","a"]}),
            a.args.clone(),
        ] {
            assert!(edit(&a, &tool(args)).is_none());
        }
    }
    #[test]
    fn unsupported_or_contradictory_evidence_is_unknown() {
        for text in [
            "error",
            "Success: the error was corrected",
            r#"{"error":"sometimes"}"#,
            r#"{"ok":false,"results":[1]}"#,
            "null",
        ] {
            assert_eq!(classify(&json!(text)), "unknown");
        }
        let msgs = json!({"messages":[{"role":"tool","tool_call_id":"t","content":""},{"role":"tool","tool_call_id":"t","content":r#"{"ok":true}"#},{"role":"assistant","content":""}]});
        assert_eq!(results(Dialect::Openai, &msgs)["t"], "unknown");
        assert!(results(Dialect::Anthropic, &msgs).is_empty());
    }
}
