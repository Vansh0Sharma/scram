//! Local HTTP proxy. Validation and request construction precede
//! admission. A detached task owns admission, dispatch and the final DB write.
pub mod config;
mod dialect;
mod stream;
mod turn;
use crate::{
    database::{Database, Error},
    ledger::Quote,
    state::{Mode, Settings},
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use config::{Dialect, Routes};
use reqwest::{Client, Request};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

const REQUEST_LIMIT: usize = 1024 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
struct Proxy {
    warn_tool_retries: bool,
    prompt: crate::prompt::Policy,
    routes: Routes,
    client: Client,
    db: Database,
    settings: Settings,
    idle: Duration,
    drain: Drain,
}
type Shared = Arc<Proxy>;

#[derive(Clone, Default)]
pub struct Drain {
    tracker: tokio_util::task::TaskTracker,
    stop: tokio_util::sync::CancellationToken,
}
impl Drain {
    pub async fn finish(&self) {
        self.tracker.close();
        if tokio::time::timeout(Duration::from_secs(3), self.tracker.wait())
            .await
            .is_err()
        {
            self.stop.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), self.tracker.wait()).await;
        }
    }
}
pub fn router(
    routes: Routes,
    db: Database,
    settings: Settings,
    timeout: Duration,
) -> Result<Router, Error> {
    managed_router(routes, db, settings, timeout, Drain::default())
}
pub fn managed_router(
    routes: Routes,
    db: Database,
    settings: Settings,
    timeout: Duration,
    drain: Drain,
) -> Result<Router, Error> {
    router_with_prompt(routes, db, settings, timeout, drain, Default::default())
}
pub fn router_with_prompt(
    routes: Routes,
    db: Database,
    settings: Settings,
    timeout: Duration,
    drain: Drain,
    prompt: crate::prompt::Policy,
) -> Result<Router, Error> {
    router_with_options(routes, db, settings, timeout, drain, prompt, false)
}
pub fn router_with_options(
    routes: Routes,
    db: Database,
    settings: Settings,
    timeout: Duration,
    drain: Drain,
    prompt: crate::prompt::Policy,
    warn_tool_retries: bool,
) -> Result<Router, Error> {
    settings.validate()?;
    let client = Client::builder()
        .tcp_nodelay(std::env::var_os("SCRAM_BENCH_UPSTREAM_NAGLE").is_none())
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(timeout)
        .build()?;
    Ok(Router::new()
        .route("/v1/chat/completions", post(chat))
        .route("/v1/messages", post(messages))
        .layer(axum::middleware::from_fn(
            |mut r: axum::extract::Request, next: axum::middleware::Next| async move {
                r.extensions_mut().insert(std::time::Instant::now());
                next.run(r).await
            },
        ))
        .layer(DefaultBodyLimit::max(REQUEST_LIMIT))
        .with_state(Arc::new(Proxy {
            warn_tool_retries,
            prompt,
            routes,
            client,
            db,
            drain,
            idle: (timeout / 2).min(Duration::from_secs(10)),
            settings,
        })))
}
async fn chat(
    State(p): State<Shared>,
    axum::Extension(start): axum::Extension<std::time::Instant>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    forward(p, Dialect::Openai, h, b, start).await
}
async fn messages(
    State(p): State<Shared>,
    axum::Extension(start): axum::Extension<std::time::Instant>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    forward(p, Dialect::Anthropic, h, b, start).await
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error":{"code":code,"message":message}})),
    )
        .into_response()
}
fn bad(message: &str) -> Response {
    failure(StatusCode::BAD_REQUEST, "invalid_request", message)
}
fn internal() -> Response {
    failure(
        StatusCode::INTERNAL_SERVER_ERROR,
        "accounting_error",
        "local accounting failed; inspect session state",
    )
}
fn nominated(headers: &HeaderMap, name: &str) -> bool {
    headers.get_all("connection").iter().any(|v| {
        v.as_bytes()
            .split(|b| *b == b',')
            .any(|token| token.trim_ascii().eq_ignore_ascii_case(name.as_bytes()))
    })
}
fn copy_header(from: &HeaderMap, to: &mut HeaderMap, name: &'static str) {
    if !nominated(from, name) {
        for value in from.get_all(name) {
            to.append(name, value.clone());
        }
    }
}
fn identity<'a>(h: &'a HeaderMap, key: &str) -> Result<Option<&'a str>, &'static str> {
    let mut values = h.get_all(key).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err("duplicate identity or routing header");
    }
    value
        .to_str()
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .map(Some)
        .ok_or("invalid identity or routing header")
}
struct Dispatch {
    pricing: crate::pricing::Price,
    prompt: Option<crate::prompt::Audit>,
    session: String,
    node: String,
    dialect: Dialect,
    quote: Quote,
    text_estimate: Option<u32>,
    request: Request,
    streaming: bool,
    start: std::time::Instant,
}
async fn forward(
    p: Shared,
    dialect: Dialect,
    h: HeaderMap,
    body: Bytes,
    start: std::time::Instant,
) -> Response {
    let parse = crate::profile::span("parse");
    let v: Value = match serde_json::from_slice(&body) {
        Ok(x) => x,
        Err(_) => return bad("invalid JSON body"),
    };
    drop(parse);
    let streaming = match v.get("stream") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => return bad("stream must be boolean"),
    };
    if p.settings.mode == Mode::Strict {
        return failure(
            StatusCode::NOT_IMPLEMENTED,
            "unsupported_feature",
            "strict HTTP reservation requires a verified maximum billable cost",
        );
    }
    let Some(model) = v["model"].as_str() else {
        return bad("model must be a string");
    };
    if !v["messages"]
        .as_array()
        .is_some_and(|m| !m.is_empty() && m.iter().all(|v| v["role"].is_string()))
    {
        return bad("expected a nonempty messages array with role fields");
    }
    if dialect == Dialect::Anthropic && !v["max_tokens"].as_u64().is_some_and(|n| n > 0) {
        return bad("messages requires a positive max_tokens");
    }
    let name = match identity(&h, "x-scram-upstream") {
        Ok(name) => name.unwrap_or(&p.routes.defaults[&dialect]),
        Err(e) => return bad(e),
    };
    let Some(target) = p.routes.targets.get(name) else {
        return bad("unknown upstream target");
    };
    if target.dialect != dialect {
        return bad("upstream dialect mismatch");
    }
    let Ok(Some(pricing)) = target.price(model) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "unpriced_model",
            "no configured rates for this target and model",
        );
    };
    let session = match identity(&h, "x-agent-session") {
        Ok(v) => v.unwrap_or("default").to_owned(),
        Err(e) => return bad(e),
    };
    let node = match identity(&h, "x-agent-node") {
        Ok(v) => v.unwrap_or("default").to_owned(),
        Err(e) => return bad(e),
    };
    let v = if p.warn_tool_retries {
        let request = Arc::new(v);
        let observed = request.clone();
        let (db, session, node) = (p.db.clone(), session.clone(), node.clone());
        let recorded = tokio::task::spawn_blocking(move || {
            let outcomes = crate::retry::results(dialect, &observed);
            if !outcomes.is_empty() {
                db.retry_results(session, node, dialect, outcomes)?
            }
            Ok::<_, Error>(())
        })
        .await;
        if !matches!(recorded, Ok(Ok(()))) {
            eprintln!("tool retry observation unavailable");
        }
        Arc::unwrap_or_clone(request)
    } else {
        v
    };
    let mut headers = HeaderMap::new();
    let names: &[_] = match dialect {
        Dialect::Openai => &[
            "authorization",
            "api-key",
            "openai-organization",
            "openai-project",
            "openai-beta",
        ],
        Dialect::Anthropic => &[
            "x-api-key",
            "authorization",
            "anthropic-version",
            "anthropic-beta",
        ],
    };
    for &name in names {
        copy_header(&h, &mut headers, name);
    }
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    if streaming {
        headers.insert("accept", HeaderValue::from_static("text/event-stream"));
        headers.insert("accept-encoding", HeaderValue::from_static("identity"));
    }
    let mut quote = Quote {
        input: dialect::estimate(body.len()),
        max_output: u32::MAX,
        input_rate: 0,
        output_rate: 0,
    };
    let Ok(url) = target.endpoint() else {
        return internal();
    };
    let Ok(request) = p.client.post(url).headers(headers).body(body).build() else {
        return bad("invalid upstream request");
    };
    let (prompt, text_estimate) = if p.prompt.enabled() {
        let upstream = name.to_owned();

        let measurement = match tokio::task::spawn_blocking(move || {
            crate::prompt::measure(
                &v,
                dialect,
                &upstream,
                v["model"].as_str().expect("validated model"),
            )
        })
        .await
        {
            Ok(m) => m,
            Err(_) => return internal(),
        };
        if let Some(cap) = p.prompt.max_tokens
            && measurement.count.is_none_or(|n| n > cap)
        {
            let (status, code) = if measurement.count.is_none() {
                (StatusCode::UNPROCESSABLE_ENTITY, "prompt_unassessable")
            } else {
                (StatusCode::PAYLOAD_TOO_LARGE, "prompt_limit_exceeded")
            };
            let detail = json!({"code":code,"session":session,"node":node,"observed":measurement.count,"cap":cap,"method":measurement.basis.method,"model":measurement.basis.model,"upstream":measurement.basis.upstream,"dialect":measurement.basis.dialect,"message":measurement.limitation.as_deref().unwrap_or("prune the prompt or increase --max-prompt-tokens")});
            let db = p.db.clone();
            let settings = p.settings;
            let record = detail.clone();
            let result = tokio::task::spawn_blocking(move || {
                db.resume(&session, settings)?;
                db.prompt_refusal(&session, &node, record)
            })
            .await;
            return if matches!(result, Ok(Ok(()))) {
                (status, Json(json!({"error":detail}))).into_response()
            } else {
                internal()
            };
        }
        let count = measurement.count;
        quote.input = count.unwrap_or_default();
        (
            Some(crate::prompt::Audit {
                measurement,
                growth: p.prompt.warn_growth,
            }),
            count,
        )
    } else {
        let estimate = (!dialect::contains_media(&v)).then_some(quote.input);
        drop(v);
        (None, estimate)
    };
    let call = Dispatch {
        pricing,
        prompt,
        session,
        node,
        dialect,
        quote,
        text_estimate,
        request,
        streaming,
        start,
    };
    p.drain
        .tracker
        .clone()
        .spawn(dispatch(p, call))
        .await
        .unwrap_or_else(|_| internal())
}

async fn dispatch(p: Shared, call: Dispatch) -> Response {
    let Dispatch {
        pricing,
        prompt,
        session,
        node,
        dialect,
        quote,
        text_estimate,
        request,
        streaming,
        start,
    } = call;
    let db = p.db.clone();
    let settings = p.settings;
    let before = start.elapsed().as_micros();
    let admission = db
        .dispatch_admission(&session, &node, quote, settings, prompt, pricing)
        .await;
    let id = match admission {
        Ok(Ok(id)) => id,
        Ok(Err(blocked)) => {
            let mut error = json!({
                "code": "agent_circuit_breaker_tripped",
                "session": blocked.session,
                "spent_microdollars": blocked.spent,
                "reason": blocked.reason,
            });
            if blocked.submicro_picos != 0 {
                error["spent_submicro_picos"] = json!(blocked.submicro_picos);
            }
            let retry = match &blocked.reason {
                crate::state::Reason::Limit(hit) => {
                    error["reason"] = json!("budget_limit");
                    let fields = serde_json::to_value(hit).expect("serializable limit");
                    error
                        .as_object_mut()
                        .unwrap()
                        .extend(fields.as_object().unwrap().clone());
                    hit.retry_after_ms
                }
                crate::state::Reason::Budget | crate::state::Reason::Reservation { .. } => {
                    let fields = json!({"scope":"session","unit":"microdollars","limit":settings.budget,"observed":blocked.spent});
                    error
                        .as_object_mut()
                        .unwrap()
                        .extend(fields.as_object().unwrap().clone());
                    None
                }
                crate::state::Reason::ToolLoop { .. } => None,
            };
            let mut response =
                (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error":error}))).into_response();
            if let Some(ms) = retry {
                response
                    .headers_mut()
                    .insert("retry-after", ms.div_ceil(1000).into());
            }
            return response;
        }
        _ => return internal(),
    };
    use crate::profile;
    profile::sample("T1", id, before);
    profile::mark("T2", id, start);
    profile::mark("T3", id, start);
    let result = tokio::select! {
        r=p.client.execute(request)=>r,
        _=p.drain.stop.cancelled()=>return shutdown_call(p.db.clone(),session,id).await,
    };
    let db = p.db.clone();
    profile::mark("T4", id, start);
    let mut response = match result {
        Err(e) if e.is_connect() && !e.is_timeout() => {
            let result = tokio::task::spawn_blocking(move || {
                db.settle_usage(&session, id, Some((0, "not-dispatched")), 0, vec![])
            })
            .await;
            if matches!(result, Ok(Ok(_))) {
                failure(
                    StatusCode::BAD_GATEWAY,
                    "connect_failed",
                    "upstream connection failed before dispatch",
                )
            } else {
                internal()
            }
        }
        Err(e) => {
            let (status, why) = if e.is_timeout() {
                (
                    StatusCode::GATEWAY_TIMEOUT,
                    "upstream timeout after possible dispatch",
                )
            } else {
                (
                    StatusCode::BAD_GATEWAY,
                    "transport failure after possible dispatch",
                )
            };
            ambiguous(db, session, id, why, failure(status, "upstream_error", why)).await
        }
        Ok(upstream)
            if streaming
                && upstream.status().is_success()
                && upstream
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| {
                        v.split(';')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .eq_ignore_ascii_case("text/event-stream")
                    }) =>
        {
            stream::StreamCall {
                retries: p.warn_tool_retries,
                db,
                session,
                id,
                dialect,
                estimate: text_estimate,
                start,
                idle: p.idle,
                drain: p.drain.clone(),
            }
            .response(upstream)
        }
        Ok(upstream) => relay(p, session, id, dialect, text_estimate, upstream, start).await,
    };
    response.headers_mut().insert("x-scram-call-id", id.into());
    response
}

async fn shutdown_call(db: Database, session: String, id: u64) -> Response {
    let mut response = ambiguous(
        db,
        session,
        id,
        "serve shutdown after possible dispatch",
        failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutdown",
            "server shutting down",
        ),
    )
    .await;
    response.headers_mut().insert("x-scram-call-id", id.into());
    response
}
async fn ambiguous(
    db: Database,
    session: String,
    id: u64,
    why: &'static str,
    mut response: Response,
) -> Response {
    if !matches!(
        tokio::task::spawn_blocking(move || db.unresolved(&session, id, why)).await,
        Ok(Ok(()))
    ) {
        return internal();
    }
    response
        .headers_mut()
        .insert("x-scram-usage", HeaderValue::from_static("unresolved"));
    response
}
async fn relay(
    proxy: Shared,
    session: String,
    id: u64,
    dialect: Dialect,
    estimate: Option<u32>,
    mut upstream: reqwest::Response,
    start: std::time::Instant,
) -> Response {
    let db = proxy.db.clone();
    let status = upstream.status();
    let mut headers = HeaderMap::new();
    for name in [
        "content-type",
        "request-id",
        "x-request-id",
        "retry-after",
        "openai-processing-ms",
        "location",
        "content-encoding",
    ] {
        copy_header(upstream.headers(), &mut headers, name);
    }
    let mut body = Vec::with_capacity(
        upstream
            .content_length()
            .unwrap_or(0)
            .min(RESPONSE_LIMIT as u64) as usize,
    );
    loop {
        let chunk = tokio::select! {
            chunk=upstream.chunk()=>chunk,
            _=proxy.drain.stop.cancelled()=>return shutdown_call(db,session,id).await,
        };
        match chunk {
            Ok(Some(chunk)) if chunk.len() <= RESPONSE_LIMIT - body.len() => {
                body.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            other => {
                let (status, why) = match other {
                    Err(e) if e.is_timeout() => {
                        (StatusCode::GATEWAY_TIMEOUT, "upstream body timed out")
                    }
                    Err(_) => (StatusCode::BAD_GATEWAY, "upstream body interrupted"),
                    _ => (
                        StatusCode::BAD_GATEWAY,
                        "upstream response exceeds size limit",
                    ),
                };
                return ambiguous(db, session, id, why, failure(status, "upstream_error", why))
                    .await;
            }
        }
    }
    let construction = crate::profile::span("response");
    let usage = dialect::parse(
        dialect,
        &body,
        estimate,
        status.is_success(),
        db.semantic_enabled(),
        proxy.warn_tool_retries,
    );
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    let usage = match usage {
        Ok(u) => u,
        Err(why) => return ambiguous(db, session, id, why, response).await,
    };
    let source = if proxy.prompt.enabled() {
        match (usage.reported_input, usage.reported_output) {
            (true, false) => "reported-input/estimated-output",
            (false, true) => "estimated-input/reported-output",
            _ => usage.source,
        }
    } else {
        usage.source
    };
    if let Some(warning) = usage.tool_warning {
        response
            .headers_mut()
            .insert("x-scram-tool-warning", HeaderValue::from_static(warning));
    }
    let duration_us = start.elapsed().as_micros() as u64;
    drop(construction);
    let settled = db
        .finish_response(
            &session,
            id,
            Some((usage.input, source, Some(duration_us))),
            usage.output,
            usage.tools,
            crate::database::ResponseEvidence {
                components: usage.components,
                metrics: None,
                text: usage.visible,
                success: status.is_success(),
                origins: usage.origins,
            },
        )
        .await;
    if settled.is_err() {
        return internal();
    }
    response
        .headers_mut()
        .insert("x-scram-usage", HeaderValue::from_static(source));
    response
}
