//! LF/CRLF SSE framing. Forward partial lines at transport speed. Only the
//! suffix of a possible terminal event is fenced behind the SQLite commit.
use super::{config::Dialect, copy_header, turn::Turn};
use crate::database::Database;
use crate::profile;
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use futures_util::stream;
use std::{
    io,
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, time::timeout};

const EVENT_LIMIT: usize = 64 * 1024;
const FRAME_BYTES: usize = 16 * 1024;
const QUEUE_FRAMES: usize = 8;
const SEND_WAIT: Duration = Duration::from_millis(250);

type Frame = Option<Bytes>; // None is explicit clean EOF; a dropped sender signals failure.
struct ClientSink(Option<mpsc::Sender<Frame>>);
impl ClientSink {
    async fn send(&mut self, frame: Frame) {
        if let Some(tx) = &self.0
            && !matches!(timeout(SEND_WAIT, tx.send(frame)).await, Ok(Ok(())))
        {
            self.0 = None;
        }
    }
    async fn bytes(&mut self, bytes: &[u8]) {
        if self.0.is_some() {
            for part in bytes.chunks(FRAME_BYTES) {
                self.send(Some(Bytes::copy_from_slice(part))).await;
            }
        }
    }
}
#[derive(Default)]
struct Parser {
    event: Vec<u8>,
    line: usize,
    gated: bool,
}
enum Action {
    Pass,
    Gate,
    Release,
    Terminal,
    Failed(&'static str),
}
impl Parser {
    fn scan(&mut self, turn: &mut Turn, chunk: &[u8]) -> (usize, Action) {
        for (i, &byte) in chunk.iter().enumerate() {
            if self.event.len() >= EVENT_LIMIT {
                return (i + 1, Action::Failed("SSE event size limit"));
            }
            self.event.push(byte);
            let line = &self.event[self.line..];
            if !self.gated && is_marker(line, byte) {
                self.gated = true;
                return (i + 1, Action::Gate);
            }
            if byte == b'\n' {
                if line == b"\n" || line == b"\r\n" {
                    let result = turn.event(&self.event);
                    self.event.clear();
                    self.line = 0;
                    let gated = std::mem::take(&mut self.gated);
                    match result {
                        Ok(true) => return (i + 1, Action::Terminal),
                        Err(why) => return (i + 1, Action::Failed(why)),
                        Ok(false) if gated => return (i + 1, Action::Release),
                        _ => (),
                    }
                } else {
                    self.line = self.event.len();
                }
            }
        }
        (chunk.len(), Action::Pass)
    }
}
// Protect clients that recognize the marker's literal bytes even before the
// blank dispatch line. Ordinary content deltas (including split UTF-8) flow.
fn is_marker(line: &[u8], byte: u8) -> bool {
    match byte {
        b']' if line.ends_with(b"[DONE]") => line
            .strip_prefix(b"data:")
            .is_some_and(|v| v.trim_ascii() == b"[DONE]"),
        b'p' if line.ends_with(b"message_stop") => {
            line.strip_prefix(b"event:")
                .is_some_and(|v| v.trim_ascii() == b"message_stop")
                || line
                    .strip_suffix(b"\"message_stop")
                    .and_then(|p| p.trim_ascii_end().strip_suffix(b":"))
                    .is_some_and(|p| p.trim_ascii_end().ends_with(b"\"type\""))
        }
        _ => false,
    }
}

pub(super) struct StreamCall {
    pub retries: bool,
    pub db: Database,
    pub session: String,
    pub id: u64,
    pub dialect: Dialect,
    pub estimate: Option<u32>,
    pub start: Instant,
    pub idle: Duration,
    pub drain: super::Drain,
}
impl StreamCall {
    async fn commit(&self, mut turn: Turn, why: Option<&'static str>) -> bool {
        turn.stop_clock();
        let db = self.db.clone();
        let session = self.session.clone();
        let id = self.id;
        let estimate = self.estimate;
        let mut m = turn.metrics;
        let input = m.reported_input.or(estimate);
        let output = turn.final_output.or_else(|| {
            if turn.output_has_media {
                None
            } else {
                m.output_bytes_observed.div_ceil(4).try_into().ok()
            }
        });
        if let (None, Some(input), Some(output)) = (why, input, output) {
            let source = match (m.reported_input, turn.final_output) {
                (Some(_), Some(_)) => "provider-reported",
                (Some(_), None) => "reported-input/estimated-output",
                (None, Some(_)) => "estimated-input/reported-output",
                _ => "locally-estimated",
            };
            if m.duration_us > 0 {
                m.output_tokens_per_second =
                    Some(f64::from(output) * 1_000_000.0 / m.duration_us as f64);
            }
            return db
                .finish_response(
                    &session,
                    id,
                    Some((input, source, None)),
                    output,
                    turn.completed,
                    crate::database::ResponseEvidence {
                        components: turn.components,
                        metrics: Some(m),
                        text: turn.visible,
                        success: true,
                        origins: turn.origins,
                    },
                )
                .await
                .is_ok();
        }
        tokio::task::spawn_blocking(move || {
            db.interrupt_stream(
                &session,
                id,
                why.unwrap_or("stream usage cannot be estimated"),
                m,
                turn.completed,
            )
        })
        .await
        .is_ok_and(|r| r.is_ok())
    }
    pub fn response(self, upstream: reqwest::Response) -> Response {
        let mut headers = HeaderMap::new();
        for name in [
            "content-type",
            "request-id",
            "x-request-id",
            "retry-after",
            "cache-control",
            "content-encoding",
        ] {
            copy_header(upstream.headers(), &mut headers, name);
        }
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        let status = upstream.status();
        let (tx, rx) = mpsc::channel(QUEUE_FRAMES);
        let (id, start) = (self.id, self.start);
        let body = stream::unfold(Some((rx, true)), move |rx| async move {
            let (mut rx, first) = rx?;
            match rx.recv().await {
                Some(Some(bytes)) => {
                    if first {
                        profile::mark("T7", id, start);
                    }
                    Some((Ok(bytes), Some((rx, false))))
                }
                Some(None) => None,
                None => Some((Err(io::Error::other("interrupted SSE stream")), None)),
            }
        });
        self.drain
            .tracker
            .clone()
            .spawn(self.pump(upstream, ClientSink(Some(tx))));
        let mut response = Response::new(Body::from_stream(body));
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        response
    }
    async fn pump(self, mut upstream: reqwest::Response, mut sink: ClientSink) {
        let mut initial = Turn::new(self.dialect, self.start, self.db.semantic_enabled());
        initial.origins = self
            .retries
            .then(|| crate::retry::Origins::new(self.dialect));
        let mut first = true;
        let mut content = true;
        let encoded = upstream
            .headers()
            .get("content-encoding")
            .is_some_and(|h| !h.as_bytes().eq_ignore_ascii_case(b"identity"));
        let mut turn = if encoded {
            if !self
                .commit(initial, Some("unexpected SSE content encoding"))
                .await
            {
                return;
            }
            None
        } else {
            Some(initial)
        };
        let mut parser = Parser::default();
        let mut held = Vec::new();
        let stop = loop {
            let read = tokio::select! {
                r=timeout(self.idle,upstream.chunk())=>r,
                _=self.drain.stop.cancelled()=>break Some("serve shutdown interrupted SSE stream"),
            };
            let bytes = match read {
                Ok(Ok(Some(bytes))) => bytes,
                Ok(Ok(None)) => break None,
                Err(_) => break Some("upstream SSE idle timeout"),
                Ok(Err(_)) => break Some("upstream SSE transport failure or deadline"),
            };
            if first {
                profile::mark("T5", self.id, self.start);
                first = false;
            }
            for mut part in bytes.chunks(FRAME_BYTES) {
                while !part.is_empty() {
                    let Some(active) = turn.as_mut() else {
                        sink.bytes(part).await;
                        break;
                    };
                    let (n, action) = parser.scan(active, part);
                    if content && let Some(us) = active.metrics.ttft_us {
                        profile::sample("T6", self.id, us.into());
                        content = false;
                    }
                    let (span, rest) = part.split_at(n);
                    part = rest;
                    match action {
                        Action::Gate => {
                            sink.bytes(&span[..n - 1]).await;
                            held.push(span[n - 1]);
                        }
                        Action::Pass if held.is_empty() => sink.bytes(span).await,
                        Action::Pass => held.extend_from_slice(span),
                        Action::Release => {
                            held.extend_from_slice(span);
                            sink.bytes(&held).await;
                            held.clear();
                        }
                        Action::Terminal | Action::Failed(_) => {
                            profile::mark("T10", self.id, self.start);
                            let why = if let Action::Failed(why) = action {
                                Some(why)
                            } else {
                                None
                            };
                            if held.is_empty() {
                                sink.bytes(&span[..n - 1]).await;
                                held.push(span[n - 1]);
                            } else {
                                held.extend_from_slice(span);
                            }
                            if !self.commit(turn.take().unwrap(), why).await {
                                return;
                            }
                            profile::mark("T11", self.id, self.start);
                            sink.bytes(&held).await;
                            held.clear();
                        }
                    }
                }
            }
        };
        if let Some(turn) = turn {
            if self
                .commit(turn, Some(stop.unwrap_or("premature SSE EOF")))
                .await
            {
                sink.bytes(&held).await;
            }
        } else if stop.is_none() {
            sink.send(None).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn full_queue_detaches_a_stalled_reader() {
        let (tx, mut rx) = mpsc::channel(QUEUE_FRAMES);
        let mut sink = ClientSink(Some(tx));
        for _ in 0..QUEUE_FRAMES {
            sink.bytes(b"frame").await;
        }
        timeout(Duration::from_secs(3), sink.bytes(b"overflow"))
            .await
            .unwrap();
        assert!(sink.0.is_none());
        for _ in 0..QUEUE_FRAMES {
            assert_eq!(rx.recv().await.unwrap().unwrap(), b"frame"[..]);
        }
        // Dropping the sender without the explicit EOF frame signals a body error.
        assert!(rx.recv().await.is_none());
    }
}
