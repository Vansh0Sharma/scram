use super::config::Dialect;
use crate::detector::Tool;
use serde_json::Value;

pub struct Parsed {
    pub components: crate::pricing::Components,
    pub origins: Option<crate::retry::Origins>,
    pub reported_input: bool,
    pub reported_output: bool,
    pub visible: Option<crate::semantic::Text>,
    pub input: u32,
    pub output: u32,
    pub source: &'static str,
    pub tools: Vec<Tool>,
    pub tool_warning: Option<&'static str>,
}

pub fn estimate(bytes: usize) -> u32 {
    bytes.div_ceil(4).max(1) as u32
}

fn tokens(usage: &Value, field: &str) -> Result<Option<u32>, &'static str> {
    usage
        .get(field)
        .map(|v| {
            v.as_u64()
                .and_then(|n| n.try_into().ok())
                .ok_or("invalid provider token count")
        })
        .transpose()
}

// Byte counts cannot approximate the tokens behind media references.
pub fn contains_media(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(contains_media),
        Value::Object(obj) => {
            matches!(
                value["type"].as_str(),
                Some("image" | "image_url" | "input_audio" | "document" | "file" | "video")
            ) || obj.get("audio").is_some_and(|v| !v.is_null())
                || obj.values().any(contains_media)
        }
        _ => false,
    }
}

fn function(f: &Value) -> Result<Tool, &'static str> {
    let name = f["name"].as_str().ok_or("invalid tool name")?;
    let raw = f["arguments"]
        .as_str()
        .ok_or("missing function arguments")?;
    let args = serde_json::from_str(raw).map_err(|_| "invalid function arguments")?;
    Ok(Tool {
        name: name.into(),
        args,
    })
}
fn structured(name: &Value, args: Option<&Value>) -> Result<Tool, &'static str> {
    Ok(Tool {
        name: name.as_str().ok_or("invalid tool name")?.into(),
        args: args.ok_or("missing tool input")?.clone(),
    })
}

fn collect_tools(
    dialect: Dialect,
    response: &Value,
    parsed: &mut Parsed,
) -> Result<(), &'static str> {
    let mut record = |result, id: Option<&str>| match result {
        Ok(tool) => {
            parsed.tools.push(tool);
            if let Some(ids) = &mut parsed.origins {
                ids.push(id)
            }
        }
        Err(why) => parsed.tool_warning = Some(why),
    };
    match dialect {
        Dialect::Openai => {
            for choice in response["choices"]
                .as_array()
                .ok_or("missing chat choices")?
            {
                let message = choice["message"]
                    .as_object()
                    .ok_or("missing assistant message")?;
                if let Some(legacy) = message.get("function_call").filter(|v| !v.is_null()) {
                    record(function(legacy), None);
                }
                if let Some(calls) = message.get("tool_calls").filter(|v| !v.is_null()) {
                    for call in calls.as_array().ok_or("invalid tool_calls")? {
                        record(
                            if let Some(custom) = call.get("custom") {
                                structured(&custom["name"], custom.get("input"))
                            } else {
                                function(&call["function"])
                            },
                            call["id"].as_str(),
                        );
                    }
                }
            }
        }
        Dialect::Anthropic => {
            for block in response["content"]
                .as_array()
                .ok_or("missing message content")?
            {
                if block["type"] == "tool_use" || block["type"] == "server_tool_use" {
                    record(
                        structured(&block["name"], block.get("input")),
                        if block["type"] == "tool_use" {
                            block["id"].as_str()
                        } else {
                            None
                        },
                    );
                }
            }
        }
    }
    Ok(())
}

fn cache_write(usage: &Value) -> Result<u32, &'static str> {
    if let Some(total) = tokens(usage, "cache_creation_input_tokens")? {
        return Ok(total);
    }
    let split = &usage["cache_creation"];
    tokens(split, "ephemeral_5m_input_tokens")?
        .unwrap_or_default()
        .checked_add(tokens(split, "ephemeral_1h_input_tokens")?.unwrap_or_default())
        .ok_or("cache creation token count overflow")
}

pub(super) fn usage_counts(
    dialect: Dialect,
    usage: &Value,
) -> Result<(Option<u32>, Option<u32>), &'static str> {
    Ok(match dialect {
        Dialect::Openai => (
            tokens(usage, "prompt_tokens")?,
            tokens(usage, "completion_tokens")?,
        ),
        Dialect::Anthropic => {
            let read = tokens(usage, "cache_read_input_tokens")?.unwrap_or(0);
            let write = cache_write(usage)?;
            let input = tokens(usage, "input_tokens")?
                .map(|n| {
                    n.checked_add(read)
                        .and_then(|n| n.checked_add(write))
                        .ok_or("input token count overflow")
                })
                .transpose()?;
            (input, tokens(usage, "output_tokens")?)
        }
    })
}

pub(super) fn components(
    dialect: Dialect,
    usage: &Value,
) -> Result<crate::pricing::Components, &'static str> {
    let mut c = crate::pricing::Components::default();
    match dialect {
        Dialect::Openai => {
            c.cache_read =
                tokens(&usage["prompt_tokens_details"], "cached_tokens")?.unwrap_or_default();
            if [
                &usage["prompt_tokens_details"],
                &usage["completion_tokens_details"],
            ]
            .iter()
            .any(|d| d.get("audio_tokens").is_some_and(|n| n.as_u64() != Some(0)))
            {
                c.limitation = Some("audio token pricing unavailable".into());
            }
        }
        Dialect::Anthropic => {
            c.cache_read = tokens(usage, "cache_read_input_tokens")?.unwrap_or_default();
            c.cache_write = cache_write(usage)?;
            c.write_5m = tokens(&usage["cache_creation"], "ephemeral_5m_input_tokens")?;
            c.write_1h = tokens(&usage["cache_creation"], "ephemeral_1h_input_tokens")?;
        }
    }
    if let Some(why) = unrecognized_usage(usage) {
        c.limitation = Some(why.into());
    }
    if let Some(why) = billing_limitation(usage) {
        c.limitation = Some(why.into());
    }
    Ok(c)
}

pub(super) fn unrecognized_usage(usage: &Value) -> Option<&'static str> {
    let known = [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "input_tokens",
        "output_tokens",
        "prompt_tokens_details",
        "completion_tokens_details",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "cache_creation",
        "server_tool_use",
        "service_tier",
        "inference_geo",
        "iterations",
        "speed",
    ];
    if usage
        .as_object()
        .is_some_and(|o| o.keys().any(|k| !known.contains(&k.as_str())))
    {
        return Some("unrecognized provider usage component");
    }
    for (field, allowed) in [
        (
            "prompt_tokens_details",
            &["cached_tokens", "audio_tokens"][..],
        ),
        (
            "completion_tokens_details",
            &[
                "audio_tokens",
                "reasoning_tokens",
                "accepted_prediction_tokens",
                "rejected_prediction_tokens",
            ][..],
        ),
        (
            "cache_creation",
            &["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"][..],
        ),
    ] {
        if let Some(v) = usage.get(field).filter(|v| !v.is_null())
            && v.as_object()
                .is_none_or(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
        {
            return Some("unrecognized provider token breakdown");
        }
    }
    None
}

pub(super) fn billing_limitation(usage: &Value) -> Option<&'static str> {
    if usage["speed"].as_str().is_some_and(|v| v != "standard") {
        return Some("nonstandard speed pricing unavailable");
    }
    if usage["server_tool_use"]
        .as_object()
        .is_some_and(|v| v.values().any(|n| n.as_u64() != Some(0)))
    {
        return Some("server tool fees unavailable");
    }
    if usage["service_tier"]
        .as_str()
        .is_some_and(|t| !matches!(t, "default" | "standard" | "auto"))
    {
        return Some("nonstandard service tier pricing unavailable");
    }
    if usage["inference_geo"]
        .as_str()
        .is_some_and(|v| v != "global")
    {
        return Some("regional pricing unavailable");
    }
    if usage.get("iterations").is_some_and(|v| !v.is_null()) {
        return Some("per-iteration pricing unavailable");
    }
    None
}
pub(super) fn chat_text(text: &mut crate::semantic::Text, message: &Value) {
    if message["role"]
        .as_str()
        .is_some_and(|role| role != "assistant")
    {
        text.incomplete();
        return;
    }
    if let Some(s) = message["content"].as_str() {
        text.push(s)
    }
    if let Some(parts) = message["content"].as_array() {
        for part in parts {
            if part["type"] == "text"
                && let Some(s) = part["text"].as_str()
            {
                text.push(s);
                text.push(" ");
            }
        }
    }
    if let Some(s) = message["refusal"].as_str() {
        text.push(s)
    }
}
fn visible(dialect: Dialect, v: &Value) -> crate::semantic::Text {
    let mut text = crate::semantic::Text::default();
    match dialect {
        Dialect::Openai => {
            if let Some(choices) = v["choices"].as_array()
                && let Some((_, choice)) = choices
                    .iter()
                    .enumerate()
                    .find(|(i, c)| c["index"].as_u64().unwrap_or(*i as u64) == 0)
            {
                chat_text(&mut text, &choice["message"]);
                if matches!(
                    choice["finish_reason"].as_str(),
                    Some("length" | "content_filter")
                ) {
                    text.incomplete();
                }
            }
        }
        Dialect::Anthropic => {
            if let Some(blocks) = v["content"].as_array() {
                for b in blocks {
                    if b["type"] == "text"
                        && let Some(s) = b["text"].as_str()
                    {
                        text.push(s);
                        text.push(" ");
                    }
                }
            }
            if matches!(
                v["stop_reason"].as_str(),
                Some("max_tokens" | "model_context_window_exceeded")
            ) || v["role"].as_str().is_some_and(|r| r != "assistant")
            {
                text.incomplete();
            }
        }
    }
    text
}
pub fn parse(
    dialect: Dialect,
    raw: &[u8],
    request_estimate: Option<u32>,
    success: bool,
    semantic: bool,
    retries: bool,
) -> Result<Parsed, &'static str> {
    let response: Value = serde_json::from_slice(raw).map_err(|_| "upstream body is not JSON")?;
    let usage = &response["usage"];
    let (input, output) = usage_counts(dialect, usage)?;
    let reported = input.is_some() && output.is_some();
    if !success && !reported {
        return Err("upstream error without complete billable usage");
    }
    if input.is_none() && request_estimate.is_none()
        || output.is_none() && contains_media(&response)
    {
        return Err("missing usage for media; text estimate unavailable");
    }
    let mut components = components(dialect, usage)?;
    if let Some(why) = billing_limitation(&response) {
        components.limitation = Some(why.into());
    }
    let mut parsed = Parsed {
        components,
        origins: (success && retries).then(|| crate::retry::Origins::new(dialect)),
        reported_input: input.is_some(),
        reported_output: output.is_some(),
        visible: (success && semantic).then(|| visible(dialect, &response)),
        input: input.or(request_estimate).ok_or("missing input usage")?,
        output: output.unwrap_or_else(|| estimate(raw.len())),
        source: if reported {
            "provider-reported"
        } else {
            "locally-estimated"
        },
        tools: Vec::new(),
        tool_warning: None,
    };
    if success && let Err(why) = collect_tools(dialect, &response, &mut parsed) {
        if !reported {
            return Err(why);
        }
        parsed.tool_warning = Some(why);
    }
    Ok(parsed)
}

#[cfg(test)]
mod semantic_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn chat_selects_choice_zero_and_only_visible_assistant_content() {
        let value = json!({"choices":[{"index":1,"message":{"content":"alternate"}},{"index":0,"message":{"role":"assistant","reasoning_content":"secret","content":[{"type":"text","text":"shown"},{"type":"thinking","text":"secret"}],"tool_calls":[{"arguments":"hidden"}]}}]});
        assert_eq!(visible(Dialect::Openai, &value).visible(), Ok("shown"));
        let mut value = value;
        value["choices"][1]["finish_reason"] = json!("length");
        assert!(visible(Dialect::Openai, &value).visible().is_err());
    }
    #[test]
    fn messages_only_embeds_text_blocks() {
        let contents = json!({"content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"A"},{"type":"tool_use","input":{"text":"secret"}},{"type":"text","text":"B"}]});
        assert_eq!(visible(Dialect::Anthropic, &contents).visible(), Ok("A B"));
        assert!(
            visible(
                Dialect::Anthropic,
                &json!({"content":[{"type":"tool_use","text":"secret"}]})
            )
            .visible()
            .is_err()
        );
    }
}
