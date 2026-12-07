//! Local prompt measurements use a stable compact JSON projection of the input.
//! Provider-side message framing and tool compilation are not observable here.
use crate::proxy::config::Dialect;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use tiktoken_rs::tokenizer::{Tokenizer, get_tokenizer};

#[derive(Clone, Copy, Default)]
pub struct Policy {
    pub max_tokens: Option<u32>,
    pub warn_growth: bool,
}
impl Policy {
    pub fn enabled(self) -> bool {
        self.warn_growth || self.max_tokens.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Basis {
    pub dialect: String,
    pub upstream: String,
    pub model: String,
    pub method: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Measurement {
    pub count: Option<u32>,
    #[serde(flatten)]
    pub basis: Basis,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limitation: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Audit {
    pub measurement: Measurement,
    pub growth: bool,
}

fn text_content(value: &Value) -> bool {
    match value {
        Value::Null | Value::String(_) => true,
        Value::Array(parts) => parts.iter().all(|b| match b["type"].as_str() {
            Some("text" | "input_text" | "output_text" | "refusal") => b.get("citations").is_none(),
            Some("tool_result") => text_content(&b["content"]),
            Some("tool_use") => true,
            _ => false,
        }),
        _ => false,
    }
}
fn external_schema_ref(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(external_schema_ref),
        Value::Object(fields) => fields.iter().any(|(key, v)| {
            matches!(key.as_str(), "$ref" | "$dynamicRef")
                && v.as_str().is_some_and(|r| !r.starts_with('#'))
                || external_schema_ref(v)
        }),
        _ => false,
    }
}
fn projection(v: &Value) -> Result<String, &'static str> {
    let mut input = BTreeMap::new();
    for (key, value) in v.as_object().expect("validated request").iter() {
        match key.as_str() {
            "model"
            | "max_tokens"
            | "max_completion_tokens"
            | "stream"
            | "stream_options"
            | "temperature"
            | "top_p"
            | "top_k"
            | "metadata"
            | "user"
            | "store"
            | "n"
            | "seed"
            | "frequency_penalty"
            | "presence_penalty"
            | "logprobs"
            | "top_logprobs"
            | "logit_bias"
            | "stop"
            | "stop_sequences"
            | "service_tier"
            | "parallel_tool_calls"
            | "reasoning_effort"
            | "safety_identifier"
            | "prompt_cache_key"
            | "prompt_cache_retention"
            | "verbosity"
            | "thinking"
            | "modalities"
            | "audio" => continue,
            "messages" => {
                for m in value.as_array().expect("validated messages") {
                    if !text_content(&m["content"])
                        || !m["audio"].is_null()
                        || m.get("file_id").is_some()
                    {
                        return Err(
                            "media, references or unsupported message content; send inline text or remove the prompt cap",
                        );
                    }
                    if m.as_object().is_none_or(|obj| {
                        obj.keys().any(|k| {
                            !matches!(
                                k.as_str(),
                                "role"
                                    | "content"
                                    | "name"
                                    | "tool_calls"
                                    | "tool_call_id"
                                    | "function_call"
                                    | "refusal"
                                    | "audio"
                            )
                        })
                    }) {
                        return Err(
                            "unsupported message field; send inline text or remove the prompt cap",
                        );
                    }
                }
            }
            "system" if !text_content(value) => {
                return Err(
                    "unsupported system content; send inline text or remove the prompt cap",
                );
            }
            "tools"
                if !value.as_array().is_some_and(|tools| {
                    tools.iter().all(|tool| {
                        matches!(
                            tool.get("type").and_then(Value::as_str),
                            None | Some("function" | "custom")
                        ) && tool.get("defer_loading") != Some(&Value::Bool(true))
                    })
                }) =>
            {
                return Err(
                    "hosted or opaque tool; provide an inline tool schema or remove the prompt cap",
                );
            }
            "tools" | "functions" | "response_format" | "output_config"
                if external_schema_ref(value) =>
            {
                return Err(
                    "external schema reference; inline its definition or remove the prompt cap",
                );
            }
            "prediction" if value["type"] == "content" && text_content(&value["content"]) => {}
            "system" | "tools" | "functions" | "function_call" | "tool_choice"
            | "response_format" | "output_config" | "instructions" => {}
            _ => {
                return Err(
                    "unsupported request option or external reference; remove it, inline its text, or remove the prompt cap",
                );
            }
        }
        input.insert(key, value);
    }
    Ok(serde_json::to_string(&input).expect("JSON request fields are serializable"))
}

pub(crate) fn measure(v: &Value, dialect: Dialect, upstream: &str, model: &str) -> Measurement {
    let mut basis = Basis {
        dialect: match dialect {
            Dialect::Openai => "openai",
            Dialect::Anthropic => "anthropic",
        }
        .into(),
        upstream: upstream.into(),
        model: model.into(),
        method: "unassessable".into(),
    };
    let text = match projection(v) {
        Ok(text) => text,
        Err(reason) => {
            return Measurement {
                count: None,
                basis,
                limitation: Some(reason.into()),
            };
        }
    };
    let encoding = (dialect == Dialect::Openai)
        .then(|| get_tokenizer(model))
        .flatten();
    let (method, count) = match encoding {
        Some(Tokenizer::Cl100kBase) => (
            "json-v1/cl100k_base",
            tiktoken_rs::cl100k_base_singleton().count_ordinary(&text),
        ),
        Some(Tokenizer::O200kBase) => (
            "json-v1/o200k_base",
            tiktoken_rs::o200k_base_singleton().count_ordinary(&text),
        ),
        _ => ("json-v1/utf8-bytes-div4-estimate", text.len().div_ceil(4)),
    };
    basis.method = method.into();
    Measurement {
        count: Some(count as u32),
        basis,
        limitation: None,
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Growth {
    call: u64,
    count: u32,
    basis: Basis,
    rises: u8,
}
#[derive(Serialize)]
pub(crate) struct GrowthWarning {
    pub previous_call: u64,
    pub previous_tokens: u32,
    pub current_call: u64,
    pub current_tokens: u32,
    pub basis: Basis,
}

impl Growth {
    pub fn observe(
        history: &mut Option<Self>,
        id: u64,
        audit: Option<&Audit>,
    ) -> Option<GrowthWarning> {
        let previous = history.take();
        let m = &audit.filter(|a| a.growth)?.measurement;
        let count = m.count?;
        let mut rises = 0;
        let mut warning = None;
        if let Some(p) = previous
            && p.basis == m.basis
            && count.saturating_sub(p.count) >= 128
            && u64::from(count) * 2 >= u64::from(p.count) * 3
        {
            rises = p.rises.saturating_add(1);
            if rises == 2 {
                warning = Some(GrowthWarning {
                    previous_call: p.call,
                    previous_tokens: p.count,
                    current_call: id,
                    current_tokens: count,
                    basis: m.basis.clone(),
                });
            }
        }
        *history = Some(Self {
            call: id,
            count,
            basis: m.basis.clone(),
            rises,
        });
        warning
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        database::Database,
        ledger::Quote,
        state::{Mode, Settings},
    };
    use serde_json::json;

    #[test]
    fn projected_inputs_include_history_system_results_and_schemas() {
        let base = json!({"messages":[{"role":"user","content":"hello"}]});
        for dialect in [Dialect::Openai, Dialect::Anthropic] {
            let count = |v: &Value| measure(v, dialect, "local", "gpt-4").count.unwrap();
            let mut rich = base.clone();
            let mut last = count(&rich);
            for (key, value) in [
                ("system", json!("an instruction ".repeat(80))),
                (
                    "messages",
                    json!([{"role":"user","content":"hello"},{"role":"tool","tool_call_id":"t","content":"known result ".repeat(80)}]),
                ),
                (
                    "tools",
                    json!([{"name":"lookup","description":"tool schema ".repeat(80),"input_schema":{"type":"object"}}]),
                ),
            ] {
                rich[key] = value;
                assert!(count(&rich) > last);
                last = count(&rich);
            }
            rich["stream"] = json!(true);
            rich["max_tokens"] = json!(8192);
            assert_eq!(count(&rich), last);
        }
        assert_eq!(
            measure(&base, Dialect::Openai, "local", "gpt-4")
                .basis
                .method,
            "json-v1/cl100k_base"
        );
        let unknown =
            json!({"messages":[{"role":"user","content":"hello"}],"previous_response_id":"opaque"});
        assert!(
            measure(&unknown, Dialect::Openai, "local", "gpt-4")
                .count
                .is_none()
        );
    }

    #[test]
    fn external_schema_requires_inline_definition() {
        let mut req = json!({"messages":[{"role":"user","content":"hello"}],"tools":[{"name":"lookup","input_schema":{"properties":{"q":{"$ref":"https://example.invalid/schema"}}}}]});
        assert!(
            measure(&req, Dialect::Anthropic, "local", "fixture")
                .count
                .is_none()
        );
        req["tools"][0]["input_schema"]["properties"]["q"]["$ref"] = json!("#/$defs/query");
        assert!(
            measure(&req, Dialect::Anthropic, "local", "fixture")
                .count
                .is_some()
        );
    }

    fn audit(count: u32) -> Audit {
        Audit {
            growth: true,
            measurement: Measurement {
                count: Some(count),
                limitation: None,
                basis: Basis {
                    dialect: "anthropic".into(),
                    upstream: "local".into(),
                    model: "fixture".into(),
                    method: "json-v1/utf8-bytes-div4-estimate".into(),
                },
            },
        }
    }
    #[test]
    fn growth_requires_both_thresholds_and_matching_measurements() {
        for counts in [[2, 4, 8], [1000, 1200, 1400]] {
            let mut history = None;
            for (i, n) in counts.into_iter().enumerate() {
                assert!(Growth::observe(&mut history, i as u64, Some(&audit(n))).is_none());
            }
        }
        for field in ["model", "method", "upstream", "dialect"] {
            let mut history = None;
            for (id, count) in [(1, 100), (2, 228)] {
                assert!(Growth::observe(&mut history, id, Some(&audit(count))).is_none());
            }
            let mut changed = audit(456);
            let b = &mut changed.measurement.basis;
            match field {
                "model" => &mut b.model,
                "method" => &mut b.method,
                "upstream" => &mut b.upstream,
                _ => &mut b.dialect,
            }
            .push_str("-new");
            assert!(Growth::observe(&mut history, 3, Some(&changed)).is_none());
        }
        let mut history = None;
        for (i, n) in [128, 256, 384, 576].into_iter().enumerate() {
            assert_eq!(
                Growth::observe(&mut history, i as u64, Some(&audit(n))).is_some(),
                i == 2
            );
        }
    }

    #[test]
    fn settlement_order_is_scoped_and_survives_reopen_without_replay() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("scram.db");
        let db = Database::open(&path).unwrap();
        let settings = Settings {
            limits: Default::default(),
            budget: 1_000_000,
            mode: Mode::Measured,
            repeats: 3.try_into().unwrap(),
        };
        let open = |db: &Database, s: &str, node: &str, count| {
            db.resume(s, settings).unwrap();
            db.admit_measured_http(
                s,
                node,
                Quote {
                    input: count,
                    max_output: 5,
                    input_rate: 1,
                    output_rate: 1,
                },
                Some(audit(count)),
                None,
            )
            .unwrap()
            .unwrap()
        };
        let settle = |db: &Database, s: &str, id| {
            db.settle_usage(s, id, Some((7, "provider-reported")), 1, vec![])
        };
        let older = open(&db, "s", "researcher", 256);
        let newer = open(&db, "s", "researcher", 128);
        settle(&db, "s", newer).unwrap();
        settle(&db, "s", older).unwrap();
        let sibling = open(&db, "s", "planner", 384);
        settle(&db, "s", sibling).unwrap();
        let other = open(&db, "other", "researcher", 384);
        settle(&db, "other", other).unwrap();
        assert!(db.prompt_report("s").unwrap().is_empty());
        drop(db);
        let db = Database::existing(&path).unwrap();
        let last = open(&db, "s", "researcher", 384);
        settle(&db, "s", last).unwrap();
        assert!(settle(&db, "s", last).is_err());
        drop(db);
        let reader = Database::read_only(&path).unwrap();
        let lines = reader.prompt_report("s").unwrap();
        assert_eq!(lines.len(), 1);
        let warning: Value =
            serde_json::from_str(lines[0].strip_prefix("context_growth=").unwrap()).unwrap();
        assert_eq!(warning["previous_call"], older);
        assert_eq!(warning["current_call"], last);
        assert_eq!(reader.inspect("s").unwrap().snapshot.spent, 32);
        assert!(reader.prompt_report("other").unwrap().is_empty());
    }
}
