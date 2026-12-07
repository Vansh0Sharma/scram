//! Rolling usage is settled in (now - 60s, now]. Open reservations have no expiry.
use crate::ledger::Money;
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub const WINDOW_MS: u64 = 60_000;
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> u64 + Send + Sync>);
impl Clock {
    pub fn new(f: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
    pub fn now(&self) -> u64 {
        (self.0)()
    }
}
impl Default for Clock {
    fn default() -> Self {
        Self::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64
        })
    }
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub unlimited_session_dollars: bool,
    pub session_tokens: Option<u128>,
    pub node_dollars: Option<Money>,
    pub node_tokens: Option<u128>,
    pub minute_dollars: Option<Money>,
    pub minute_tokens: Option<u128>,
}
impl Limits {
    pub fn enabled(self) -> bool {
        self != Self::default()
    }
    pub fn rolling(self) -> bool {
        self.minute_dollars.is_some() || self.minute_tokens.is_some()
    }
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Amount {
    #[serde(default)]
    pub submicro_picos: u32,
    pub dollars: Money,
    pub tokens: u128,
    pub unknown: u64,
}
impl Amount {
    pub fn sum(&mut self, v: Self) {
        (self.dollars, self.submicro_picos) = crate::ledger::add_cost(
            self.dollars,
            self.submicro_picos,
            v.dollars,
            v.submicro_picos,
        )
        .expect("subset of checked session spend");
        self.tokens += v.tokens;
        self.unknown += v.unknown
    }
    pub fn release(&mut self, v: Self) {
        let borrow = u32::from(self.submicro_picos < v.submicro_picos);
        self.dollars -= v.dollars + u128::from(borrow);
        self.submicro_picos = self.submicro_picos + borrow * 1_000_000 - v.submicro_picos;
        self.tokens -= v.tokens;
        self.unknown -= v.unknown
    }
    fn value(self, u: Unit) -> u128 {
        match u {
            Unit::Microdollars => self.dollars,
            Unit::Tokens => self.tokens,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Session,
    Node,
    RollingMinute,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Microdollars,
    Tokens,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitStatus {
    #[serde(default, skip_serializing_if = "crate::ledger::is_zero")]
    pub observed_submicro_picos: u32,
    pub scope: Scope,
    pub unit: Unit,
    pub limit: u128,
    pub observed: Option<u128>,
    pub reserved: u128,
    pub unknown_calls: u64,
    pub node: Option<String>,
    pub requested: u128,
    pub blocked: bool,
    pub retry_after_ms: Option<u64>,
}
impl LimitStatus {
    pub fn summary(&self) -> String {
        let scope = match self.scope {
            Scope::Session => "session".into(),
            Scope::RollingMinute => "rolling-60s".into(),
            Scope::Node => format!(
                "node={}",
                crate::dashboard::label(self.node.as_deref().unwrap_or(""))
            ),
        };
        let unit = match self.unit {
            Unit::Tokens => "tokens",
            Unit::Microdollars => "microdollars",
        };
        let observed = self
            .observed
            .map(|v| {
                if self.observed_submicro_picos > 0 {
                    format!("{v}.{:06}", self.observed_submicro_picos)
                        .trim_end_matches('0')
                        .to_owned()
                } else {
                    v.to_string()
                }
            })
            .unwrap_or_else(|| format!("unknown({} calls)", self.unknown_calls));
        let retry = self
            .retry_after_ms
            .map(|v| format!(" retry_after_ms={v}"))
            .unwrap_or_default();
        format!(
            "{scope} {unit} {observed}/{} held={} {}{retry}",
            self.limit,
            self.reserved,
            if self.blocked { "blocked" } else { "available" }
        )
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Settlement {
    pub at: u64,
    pub used: Amount,
}
impl Settlement {
    pub fn expires(&self) -> u64 {
        self.at.saturating_add(WINDOW_MS)
    }
}

pub(crate) struct Check<'a> {
    pub used: Amount,
    pub held: Amount,
    pub quote: Amount,
    pub strict: bool,
    pub now: u64,
    pub window: &'a [Settlement],
}
impl Check<'_> {
    pub fn status(&self, scope: Scope, node: Option<&str>, unit: Unit, limit: u128) -> LimitStatus {
        let requested = if self.strict {
            self.quote.value(unit)
        } else {
            0
        };
        let held = self.held.value(unit);
        let exceeds = |usage: Amount| {
            if unit == Unit::Tokens && usage.unknown > 0 {
                return true;
            }
            let used = usage.value(unit);
            if self.strict {
                limit
                    .checked_sub(used)
                    .and_then(|v| v.checked_sub(held))
                    .is_none_or(|room| requested > room)
            } else {
                used >= limit
            }
        };
        let blocked = exceeds(self.used);
        let mut retry = None;
        if blocked && scope == Scope::RollingMinute {
            let mut remaining = self.used;
            // Entries are kept in timestamp order, including after a wall clock adjustment.
            for e in self.window.iter().filter(|e| e.expires() > self.now) {
                remaining.release(e.used);
                if !exceeds(remaining) {
                    retry = Some(e.expires() - self.now);
                    break;
                }
            }
        }
        let unknown_calls = if unit == Unit::Tokens {
            self.used.unknown
        } else {
            0
        };
        LimitStatus {
            observed_submicro_picos: if unit == Unit::Microdollars {
                self.used.submicro_picos
            } else {
                0
            },
            scope,
            unit,
            limit,
            observed: (unknown_calls == 0).then(|| self.used.value(unit)),
            reserved: held,
            requested,
            unknown_calls,
            node: node.map(str::to_owned),
            blocked,
            retry_after_ms: retry,
        }
    }
}
