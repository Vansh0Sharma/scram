//! Rates are integral picodollars per token (six decimal places in USD/MTok).
use crate::{ledger::parse_dollars, proxy::config::Dialect};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::LazyLock};

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Schedule {
    pub input: u64,
    pub output: u64,
    pub cache_read: Option<u64>,
    pub write_5m: Option<u64>,
    pub write_1h: Option<u64>,
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Price {
    pub requested_model: String,
    pub profile: String,
    pub origin: String,
    pub source: String,
    pub snapshot_date: Option<String>,
    pub picodollars_per_token: Schedule,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecimalRates {
    input_usd_per_million: String,
    output_usd_per_million: String,
    cache_read_usd_per_million: Option<String>,
    cache_write_5m_usd_per_million: Option<String>,
    cache_write_1h_usd_per_million: Option<String>,
}
impl DecimalRates {
    pub fn schedule(&self) -> Result<Schedule, String> {
        fn rate(s: &str) -> Result<u64, String> {
            parse_dollars(s)
                .and_then(|v| v.try_into().ok())
                .ok_or_else(|| {
                    format!("invalid USD per million token rate {s:?} (up to six decimals)")
                })
        }
        Ok(Schedule {
            input: rate(&self.input_usd_per_million)?,
            output: rate(&self.output_usd_per_million)?,
            cache_read: self
                .cache_read_usd_per_million
                .as_deref()
                .map(rate)
                .transpose()?,
            write_5m: self
                .cache_write_5m_usd_per_million
                .as_deref()
                .map(rate)
                .transpose()?,
            write_1h: self
                .cache_write_1h_usd_per_million
                .as_deref()
                .map(rate)
                .transpose()?,
        })
    }
}
#[derive(Deserialize)]
struct Entry {
    dialect: Dialect,
    source: String,
    date: String,
    rates: DecimalRates,
}
static CATALOG: LazyLock<HashMap<String, Entry>> = LazyLock::new(|| {
    toml::from_str(include_str!("../examples/prices.toml")).expect("valid bundled pricing catalog")
});

pub fn catalog(model: &str, profile: &str, dialect: Dialect, simulation: bool) -> Option<Price> {
    let e = CATALOG.get(profile).filter(|e| e.dialect == dialect)?;
    Some(Price {
        requested_model: model.into(),
        profile: profile.into(),
        origin: if simulation { "simulation" } else { "catalog" }.into(),
        source: e.source.clone(),
        snapshot_date: Some(e.date.clone()),
        picodollars_per_token: e.rates.schedule().expect("valid catalog rates"),
    })
}
#[derive(Default, Serialize, Deserialize, Debug)]
pub struct Components {
    pub cache_read: u32,
    pub cache_write: u32,
    pub write_5m: Option<u32>,
    pub write_1h: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}
impl Price {
    pub fn cost(&self, input: u32, output: u32, c: &Components) -> Result<u128, &str> {
        let r = &self.picodollars_per_token;
        if c.limitation.is_some() {
            return Err("unsupported provider billing component; see billing components");
        }
        let normal = input
            .checked_sub(c.cache_read)
            .and_then(|n| n.checked_sub(c.cache_write))
            .ok_or("cache usage exceeds input")?;
        let (short, long) = match (c.write_5m, c.write_1h) {
            (None, None) if c.cache_write == 0 || r.write_5m == r.write_1h => (c.cache_write, 0),
            (None, None) => return Err("cache creation duration breakdown unavailable"),
            (a, b) if a.unwrap_or(0).checked_add(b.unwrap_or(0)) == Some(c.cache_write) => {
                (a.unwrap_or(0), b.unwrap_or(0))
            }
            _ => return Err("inconsistent cache creation duration breakdown"),
        };
        // Five u32 by u64 products fit exactly in u128.
        let mut total =
            u128::from(normal) * u128::from(r.input) + u128::from(output) * u128::from(r.output);
        for (n, price) in [
            (c.cache_read, r.cache_read),
            (short, r.write_5m),
            (long, r.write_1h),
        ] {
            if n > 0 {
                total += u128::from(n)
                    * u128::from(price.ok_or("cache component has no configured price")?);
            }
        }
        Ok(total)
    }
}
