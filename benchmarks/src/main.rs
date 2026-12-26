//! Two loopback-only processes sharing immutable wire fixtures.
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    response::Response,
    routing::{get, post},
    serve::ListenerExt,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use tokio::time::{sleep, sleep_until};

#[derive(Deserialize)]
struct Fixture {
    path: String,
    request: String,
    events: Vec<String>,
    content: Vec<usize>,
    stream: bool,
    delay: u64,
    first: u64,
    cadence: u64,
    fragment: usize,
    barrier: usize,
    status: u16,
    gate: bool,
    #[serde(default)]
    trace: bool,
    #[serde(default)]
    nodelay: bool,
}
struct Server {
    fixtures: Vec<Fixture>,
    calls: AtomicUsize,
    released: AtomicUsize,
    traces: std::sync::Mutex<Vec<Value>>,
}
// Both processes share the host CLOCK_MONOTONIC epoch. Instant itself
// deliberately does not expose an epoch for interprocess comparisons.
fn monotonic_us() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes a valid timespec to this exclusive pointer.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) },
        0
    );
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}
async fn reply(State(s): State<Arc<Server>>, body: Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap();
    let id = request["messages"][0]["content"].as_str().unwrap();
    let slot: usize = id[..4].parse().unwrap();
    let f = &s.fixtures[slot];
    let trace_id = f.trace.then(|| id[4..22].to_owned());
    let number = s.calls.fetch_add(1, SeqCst) + 1;
    let start = Instant::now();
    while s.calls.load(SeqCst) < f.barrier
        || (f.barrier > 0 && number > 1 && s.released.load(SeqCst) == 0)
    {
        if start.elapsed() > Duration::from_secs(15) {
            return Response::builder().status(503).body(Body::empty()).unwrap();
        }
        sleep(Duration::from_millis(1)).await;
    }
    if f.delay > 0 {
        sleep(Duration::from_millis(f.delay)).await;
    }
    let response = Response::builder().status(f.status);
    if !f.stream {
        return response
            .header("content-type", "application/json")
            .body(Body::from(
                f.events[0].replace("ID0000000000000000", &id[4..22]),
            ))
            .unwrap();
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    tokio::spawn(async move {
        let f = &s.fixtures[slot];
        let mut delta = 0;
        let mut emissions = Vec::new();
        for (i, event) in f.events.iter().enumerate() {
            if f.content.get(delta) == Some(&i) {
                let wait = if delta == 0 { f.first } else { f.cadence };
                if wait > 0 {
                    sleep(Duration::from_millis(wait)).await;
                }
                delta += 1;
            }
            if f.gate && delta > 0 && i > f.content[0] {
                while s.released.load(SeqCst) < number {
                    if start.elapsed() > Duration::from_secs(8) {
                        return;
                    }
                    sleep(Duration::from_millis(1)).await;
                }
            }
            if f.trace {
                emissions.push(monotonic_us());
                if i + 1 == f.events.len() {
                    s.traces
                        .lock()
                        .unwrap()
                        .push(json!({"tag":trace_id,"events_us":emissions}));
                }
            }
            for part in event.as_bytes().chunks(f.fragment.max(1)) {
                if tx
                    .send(Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
                    .await
                    .is_err()
                {
                    return;
                }
                if f.fragment < 64 {
                    tokio::task::yield_now().await;
                }
            }
        }
    });
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    response
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

async fn serve(fixtures: Vec<Fixture>) {
    let nodelay = fixtures[0].nodelay;
    let s = Arc::new(Server {
        fixtures,
        calls: 0.into(),
        released: 0.into(),
        traces: Default::default(),
    });
    let app = Router::new()
        .route("/v1/messages", post(reply))
        .route("/v1/chat/completions", post(reply))
        .route(
            "/count",
            get(async |State(s): State<Arc<Server>>| s.calls.load(SeqCst).to_string()),
        )
        .route(
            "/release",
            post(async |State(s): State<Arc<Server>>| {
                s.released.store(s.calls.load(SeqCst), SeqCst);
                "ok"
            }),
        )
        .route(
            "/traces",
            get(async |State(s): State<Arc<Server>>| {
                Json(std::mem::take(&mut *s.traces.lock().unwrap()))
            }),
        )
        .with_state(s);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    println!("{}", listener.local_addr().unwrap().port());
    let listener = listener.tap_io(move |socket| {
        if nodelay {
            socket.set_nodelay(true).unwrap();
        }
    });
    axum::serve(listener, app).await.unwrap();
}

#[derive(Deserialize, Clone)]
struct Job {
    port: u16,
    n: usize,
    concurrency: usize,
    rate: u64,
    #[serde(default)]
    warm: usize,
    offset: usize,
    pattern: String,
    seed: usize,
}
struct Load {
    job: Job,
    fixtures: Vec<Fixture>,
    client: reqwest::Client,
    next: AtomicUsize,
    start: Instant,
}
fn us(d: Duration) -> u64 {
    d.as_micros() as u64
}
impl Load {
    async fn send(&self, i: usize) -> Result<Value, reqwest::Error> {
        let j = &self.job;
        let k = i + j.offset;
        let f = &self.fixtures[k % if j.pattern == "refusals" {
            4
        } else {
            self.fixtures.len()
        }];
        let group = match j.pattern.as_str() {
            "many" | "repeat" => k % j.concurrency,
            "small" => k / 10,
            "medium" => k / 100,
            _ => 0,
        };
        let session = if j.pattern == "refusals" && k.is_multiple_of(20) {
            "blocked".to_string()
        } else {
            format!("s{group}")
        };
        let node = match j.pattern.as_str() {
            "shared" => format!("n{}", k % 5),
            "many" => format!("n{group}"),
            _ => "n0".to_string(),
        };
        let tag = format!("ID{:016x}", k ^ j.seed);
        let body = f.request.replacen("ID0000000000000000", &tag, 1);
        let req = self
            .client
            .post(format!("http://127.0.0.1:{}{}", j.port, f.path))
            .header("content-type", "application/json")
            .header("x-agent-session", &session)
            .header("x-agent-node", &node)
            .body(body);
        let due = if j.rate > 0 {
            self.start + Duration::from_secs_f64(i as f64 / j.rate as f64)
        } else {
            Instant::now()
        };
        if due > Instant::now() {
            sleep_until(due.into()).await;
        }
        let start = Instant::now();
        let epoch = f.trace.then(monotonic_us);
        let mut r = req.send().await?;
        let headers = us(start.elapsed());
        let status = r.status().as_u16();
        let call = r
            .headers()
            .get("x-scram-call-id")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let mut got = Vec::new();
        let mut first = None;
        let mut marks = vec![];
        let mut event = 0;
        let mut boundary = f.events[0].len();
        let mut terminal = None;
        while let Some(chunk) = r.chunk().await? {
            let now = us(start.elapsed());
            first.get_or_insert(now);
            got.extend_from_slice(&chunk);
            // Fixture event boundaries are valid only after full wire equality below.
            while f.stream && event < f.events.len() && got.len() >= boundary {
                if f.content.get(marks.len()) == Some(&event) {
                    marks.push(now);
                }
                event += 1;
                if let Some(next) = f.events.get(event) {
                    boundary += next.len()
                } else {
                    terminal = Some(now)
                }
            }
        }
        let done = Instant::now();
        let ok = if !f.stream {
            got == f.events[0].replace("ID0000000000000000", &tag).as_bytes()
        } else {
            got.iter()
                .copied()
                .eq(f.events.iter().flat_map(|v| v.bytes()))
        };
        let refusal = if status == 429 {
            let data: Value = serde_json::from_slice(&got).unwrap_or_default();
            Some(
                data["error"]["session"] == session
                    && data["error"]["code"] == "agent_circuit_breaker_tripped"
                    && data["error"]["reason"]["ToolLoop"]["node"] == "n0",
            )
        } else {
            None
        };
        Ok(json!({
            "epoch_us":epoch, "i":k, "session":session, "node":node, "stream":f.stream,
            "status":status, "call":call, "valid_refusal":refusal,
            "start_us":us(start-self.start), "queue_us":us(start-due),
            "latency_us":us(done-due), "service_us":us(done-start),
            "headers_us":headers, "body_us":first, "deltas_us":marks,
            "marker_us":terminal, "integrity":ok, "bytes":got.len(),
            "request_bytes":f.request.len()
        }))
    }
}
#[tokio::main(worker_threads = 2)]
async fn main() {
    let args: Vec<_> = std::env::args().collect();
    let fixtures: Vec<Fixture> = serde_json::from_slice(&std::fs::read(&args[1]).unwrap()).unwrap();
    if args.len() == 2 {
        return serve(fixtures).await;
    }
    let job: Job = serde_json::from_str(&args[2]).unwrap();
    let client = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(40))
        .build()
        .unwrap();
    let warm = job.warm;
    let mut job = job;
    let mut warmup = vec![];
    if warm > 0 {
        let mut initial = job.clone();
        initial.n = warm;
        initial.rate = 0;
        let (tape, observations, _) = run(initial, fixtures, client.clone()).await;
        warmup = observations;
        job.offset += warm;
        return output(job, tape, client, warmup).await;
    }
    output(job, fixtures, client, warmup).await;
}
async fn output(job: Job, fixtures: Vec<Fixture>, client: reqwest::Client, warmup: Vec<Value>) {
    let (_, all, elapsed) = run(job, fixtures, client).await;
    println!(
        "{}",
        json!({"elapsed_us":elapsed,"rows":all,"warmup":warmup})
    );
}
async fn run(
    job: Job,
    fixtures: Vec<Fixture>,
    client: reqwest::Client,
) -> (Vec<Fixture>, Vec<Value>, u64) {
    let load = Arc::new(Load {
        job,
        fixtures,
        client,
        next: 0.into(),
        start: Instant::now(),
    });
    let mut tasks = vec![];
    for _ in 0..load.job.concurrency {
        let l = load.clone();
        tasks.push(tokio::spawn(async move {
            let mut rows = vec![];
            loop {
                let i = l.next.fetch_add(1, SeqCst);
                if i >= l.job.n {
                    break;
                }
                rows.push(l.send(i).await.unwrap_or_else(
                    |e| json!({"i":i+l.job.offset,"status":0,"error":e.to_string()}),
                ));
            }
            rows
        }));
    }
    let mut all = vec![];
    for t in tasks {
        all.extend(t.await.unwrap());
    }
    let elapsed = us(load.start.elapsed());
    (Arc::into_inner(load).unwrap().fixtures, all, elapsed)
}
