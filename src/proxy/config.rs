use crate::{
    database::Error,
    pricing::{DecimalRates, Price, Schedule, catalog},
};
use reqwest::Url;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    Openai,
    Anthropic,
}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Rates {
    Legacy { input: u32, output: u32 },
    Decimal(DecimalRates),
    Simulation { pricing_profile: String },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub dialect: Dialect,
    base_url: String,
    #[serde(default)]
    pub models: HashMap<String, Rates>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routes {
    pub defaults: HashMap<Dialect, String>,
    pub targets: HashMap<String, Target>,
}
impl Target {
    pub fn price(&self, model: &str) -> Result<Option<Price>, Error> {
        let schedule = match self.models.get(model) {
            None => return Ok(catalog(model, model, self.dialect, false)),
            Some(Rates::Simulation { pricing_profile }) => {
                return catalog(model, pricing_profile, self.dialect, true)
                    .map(Some)
                    .ok_or_else(|| {
                        format!("unknown pricing profile {pricing_profile} for route dialect")
                            .into()
                    });
            }
            Some(Rates::Decimal(r)) => r.schedule()?,
            Some(Rates::Legacy { input, output }) => {
                let flat = u64::from(*input) * 1_000_000;
                Schedule {
                    input: flat,
                    output: u64::from(*output) * 1_000_000,
                    cache_read: Some(flat),
                    write_5m: Some(flat),
                    write_1h: Some(flat),
                }
            }
        };
        Ok(Some(Price {
            requested_model: model.into(),
            profile: model.into(),
            origin: "override".into(),
            source: "route configuration".into(),
            snapshot_date: None,
            picodollars_per_token: schedule,
        }))
    }
    pub fn endpoint(&self) -> Result<Url, Error> {
        let mut url = Url::parse(&self.base_url)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("expected HTTP(S) base URL without credentials, query or fragment".into());
        }
        let path = url.path().trim_end_matches('/');
        let version = if path.ends_with("/v1") { "" } else { "/v1" };
        let suffix = match self.dialect {
            Dialect::Openai => "/chat/completions",
            Dialect::Anthropic => "/messages",
        };
        url.set_path(&format!("{path}{version}{suffix}"));
        Ok(url)
    }
}
impl Routes {
    pub fn parse(raw: &str) -> Result<Self, Error> {
        let routes: Self = toml::from_str(raw)?;
        for t in routes.targets.values() {
            t.endpoint()?;
            for model in t.models.keys() {
                t.price(model)?;
            }
        }
        for d in [Dialect::Openai, Dialect::Anthropic] {
            if !routes
                .defaults
                .get(&d)
                .and_then(|n| routes.targets.get(n))
                .is_some_and(|t| t.dialect == d)
            {
                return Err("each dialect requires a matching default target".into());
            }
        }
        Ok(routes)
    }
}
