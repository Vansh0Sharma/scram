mod mock;
mod semantic_demo;
mod tui;
use mock::{Backend, dollars, reason};
use scram::{
    database::{Database, Error},
    detector::WINDOW,
    ledger::{DOLLAR, parse_dollars},
    state::{Engine, Mode, Settings},
};
use std::{env, num::NonZeroUsize, path::PathBuf, process::ExitCode};

const HELP: &str = "Usage:
  scram --version
  scram --mock [--tui | --headless] [--db PATH] [--session ID] [--budget DOLLARS] [--strict-reserve] [--max-tool-repeats N]
  scram serve [--tui | --headless] --routes PATH --db PATH [--port N] [--budget DOLLARS] [--max-tool-repeats N]
  scram report --db PATH --session ID [--format markdown|json]
  scram inspect --db PATH --session ID [--call ID]
  scram semantic-demo --semantic-model LOCAL_DIR [--db PATH]
  scram resolve --db PATH --session ID --call ID --actual-cost DOLLARS

Tool retry option for serve (disabled by default)
  --warn-tool-retries         Warn on three related failed or empty tool invocations

Prompt options for serve (both disabled by default)
  --max-prompt-tokens N       Reject measurable prompts above N; equality fits
  --warn-context-growth       Warn after two successive increases of at least 50% and 128 tokens

Semantic options for serve and semantic-demo
  --semantic-model DIR        Enable local MiniLM warnings (see SEMANTIC.md for preparation)
  --semantic-threshold SCORE  Minimum cosine similarity, inclusive (default 0.70)
  --semantic-streak N         Consecutive matching turns (default 2, range 1..8)

Budget options for --mock and serve (caps are independent)
  --budget DOLLARS|unlimited   Lifetime session dollars (default 1.00)
  --session-token-limit N     Lifetime session input + output tokens
  --node-dollar-limit USD     Lifetime dollars for each node independently
  --node-token-limit N        Lifetime tokens for each node independently
  --minute-dollar-limit USD   Session dollars settled in the last 60 seconds
  --minute-token-limit N      Session tokens settled in the last 60 seconds

Example: cargo run -- --mock --node-dollar-limit 0.06";

fn run() -> Result<(), Error> {
    let mut args = env::args().skip(1).peekable();
    let command = match args.peek().map(String::as_str) {
        Some("report" | "inspect" | "resolve" | "serve" | "semantic-demo") => args.next().unwrap(),
        _ => "mock".into(),
    };
    let mut warn_tool_retries = false;
    let mut prompt = scram::prompt::Policy::default();
    let mut semantic_model = None;
    let mut semantic = scram::semantic::Config::default();
    let mut tuning = false;
    let mut format_json = false;
    let mut mock = false;
    let mut dashboard = false;
    let mut headless = false;
    let mut routes = None;
    let mut port = 8080u16;
    let mut path = None;
    let mut session = None;
    let mut call = None;
    let mut cost = None;
    let mut settings = Settings {
        limits: Default::default(),
        budget: DOLLAR,
        mode: Mode::Measured,
        repeats: NonZeroUsize::new(3).unwrap(),
    };
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|v| !v.is_empty() && !v.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match flag.as_str() {
            "--version" | "-V" => {
                println!("scram {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--semantic-model" if matches!(command.as_str(), "serve" | "semantic-demo") => {
                semantic_model = Some(PathBuf::from(value()?))
            }
            "--semantic-threshold" if matches!(command.as_str(), "serve" | "semantic-demo") => {
                semantic.threshold = value()?.parse()?;
                tuning = true;
            }
            "--semantic-streak" if matches!(command.as_str(), "serve" | "semantic-demo") => {
                semantic.streak = value()?.parse()?;
                tuning = true;
            }
            "--warn-tool-retries" if command == "serve" => warn_tool_retries = true,
            "--max-prompt-tokens" if command == "serve" => {
                prompt.max_tokens = Some(value()?.parse()?)
            }
            "--warn-context-growth" if command == "serve" => prompt.warn_growth = true,
            "--routes" if command == "serve" => routes = Some(value()?),
            "--port" if command == "serve" => port = value()?.parse()?,
            "--tui" if matches!(command.as_str(), "mock" | "serve") => dashboard = true,
            "--headless" if matches!(command.as_str(), "mock" | "serve") => headless = true,
            "--format" if command == "report" => {
                format_json = match value()?.as_str() {
                    "markdown" => false,
                    "json" => true,
                    _ => return Err("--format must be markdown or json".into()),
                }
            }
            "--db" => path = Some(PathBuf::from(value()?)),
            "--session" => session = Some(value()?),
            "--mock" if command == "mock" => mock = true,
            "--strict-reserve" if command == "mock" || command == "serve" => {
                settings.mode = Mode::Strict
            }
            "--budget" if command == "mock" || command == "serve" => {
                let arg = value()?;
                settings.limits.unlimited_session_dollars = arg == "unlimited";
                if settings.limits.unlimited_session_dollars {
                    settings.budget = 0;
                } else {
                    settings.budget =
                        parse_dollars(&arg).ok_or("invalid nonnegative dollar budget")?;
                }
            }
            "--node-dollar-limit" | "--minute-dollar-limit"
                if matches!(command.as_str(), "serve" | "mock") =>
            {
                let limit =
                    Some(parse_dollars(&value()?).ok_or("invalid nonnegative dollar limit")?);
                if flag == "--node-dollar-limit" {
                    settings.limits.node_dollars = limit
                } else {
                    settings.limits.minute_dollars = limit
                }
            }
            "--session-token-limit" | "--node-token-limit" | "--minute-token-limit"
                if matches!(command.as_str(), "serve" | "mock") =>
            {
                let limit = Some(
                    value()?
                        .parse::<u128>()
                        .map_err(|_| "invalid nonnegative integer token limit")?,
                );
                match flag.as_str() {
                    "--session-token-limit" => settings.limits.session_tokens = limit,
                    "--node-token-limit" => settings.limits.node_tokens = limit,
                    _ => settings.limits.minute_tokens = limit,
                }
            }
            "--max-tool-repeats" if command == "mock" || command == "serve" => {
                settings.repeats = value()?
                    .parse()
                    .map_err(|_| format!("--max-tool-repeats must be in 1..={WINDOW}"))?;
                settings.validate()?;
            }
            "--call" if command == "resolve" || command == "inspect" => {
                call = Some(value()?.parse()?)
            }
            "--actual-cost" if command == "resolve" => {
                cost = Some(parse_dollars(&value()?).ok_or("invalid nonnegative actual cost")?)
            }
            _ => return Err(format!("unexpected argument {flag} for {command}").into()),
        }
    }
    semantic.validate()?;
    if tuning && semantic_model.is_none() {
        return Err("semantic options require --semantic-model".into());
    }
    if command == "semantic-demo" {
        let model = semantic_model.ok_or("semantic-demo requires --semantic-model DIR")?;
        let db = match path {
            Some(p) => Database::open(&p)?,
            None => Database::memory()?,
        };
        let (db, worker) = enable_semantics(db, model, semantic, true)?;
        semantic_demo::run(&db, settings)?;
        drop(db);
        return worker.join().map_err(|_| "semantic worker panicked")?;
    }
    if dashboard && headless {
        return Err("--tui and --headless conflict".into());
    }
    if dashboard {
        tui::validate()?;
    }
    if command == "mock" {
        if !mock {
            return Err(HELP.into());
        }
        let session = session.as_deref().unwrap_or("demo");
        if dashboard {
            let db = if let Some(p) = &path {
                Database::open(p)?
            } else {
                Database::memory()?
            };
            db.resume(session, settings)?;
            let reader = if let Some(p) = &path {
                Database::read_only(p)?
            } else {
                db.clone()
            };
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            return std::thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    let r = mock::script(
                        Backend::Sqlite(db),
                        session,
                        settings,
                        &mut std::io::sink(),
                        Some(&stop),
                    );
                    if r.is_err() {
                        stop.store(true, std::sync::atomic::Ordering::Relaxed)
                    }
                    r
                });
                let result = tui::run(reader, session.into(), "mock", stop.clone());
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                worker.join().map_err(|_| "mock worker panicked")??;
                result
            });
        }
        let backend = if let Some(path) = path {
            let db = Database::open(&path)?;
            db.resume(session, settings)?;
            Backend::Sqlite(db)
        } else {
            Backend::Memory(Engine::configured(settings, Default::default()))
        };
        return mock::run(backend, session, settings);
    }
    let path = path.ok_or("--db is required")?;
    if command == "serve" {
        let routes_path = routes.ok_or("--routes is required")?;
        let config = std::fs::read_to_string(&routes_path)
            .map_err(|err| format!("cannot read routes file {routes_path}: {err}"))?;
        let routes = scram::proxy::config::Routes::parse(&config)?;
        let db = Database::open(&path)?;
        let db = if let Some(model) = semantic_model {
            enable_semantics(db, model, semantic, false)?.0
        } else {
            db.semantic_status("disabled")?;
            db
        };
        let runtime = tokio::runtime::Runtime::new()?;
        return runtime.block_on(async move {
            let drain = scram::proxy::Drain::default();
            let router = scram::proxy::router_with_options(
                routes,
                db.clone(),
                settings,
                std::time::Duration::from_secs(30),
                drain.clone(),
                prompt,
                warn_tool_retries,
            )?;
            let listener =
                tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            use axum::serve::ListenerExt;
            let address = listener.local_addr()?.to_string();
            let nodelay = std::env::var_os("SCRAM_BENCH_DOWNSTREAM_NAGLE").is_none();
            let listener = listener.tap_io(move |socket| {
                if let Err(e) = socket.set_nodelay(nodelay) {
                    eprintln!("setting downstream TCP_NODELAY failed: {e}");
                }
            });
            if dashboard {
                let reader = Database::read_only(&path)?;
                let (sender, receiver) = tokio::sync::oneshot::channel();
                let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let ui_stop = stop.clone();
                let server = tokio::spawn(async move {
                    let result = axum::serve(listener, router)
                        .with_graceful_shutdown(async {
                            let _ = receiver.await;
                        })
                        .await;
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    result
                });
                let result = tui::run(reader, session.unwrap_or_default(), &address, ui_stop);
                db.stop_admissions();
                let _ = sender.send(());
                drain.finish().await;
                if let Ok(finished) =
                    tokio::time::timeout(std::time::Duration::from_secs(1), server).await
                {
                    finished??;
                }
                return result;
            }
            println!("listening on http://{address}");
            axum::serve(listener, router).await?;
            Ok(())
        });
    }
    let session = session.ok_or("--session is required")?;
    if command == "report" {
        let open = scram::profile::span("open");
        let db = Database::read_only(&path)?;
        drop(open);
        let output = if format_json {
            let report = db.report(&session)?;
            let _json = scram::profile::span("json");
            let mut text = serde_json::to_string_pretty(&report)?;
            text.push('\n');
            text
        } else {
            db.markdown_report(&session)?
        };
        let _write = scram::profile::span("write");
        std::io::Write::write_all(&mut std::io::stdout().lock(), output.as_bytes())?;
        return Ok(());
    }
    if command == "inspect" {
        let db = Database::read_only(&path)?;
        if let Some(id) = call {
            println!(
                "{}",
                serde_json::to_string_pretty(&db.inspect_call(&session, id)?)?
            );
            return Ok(());
        }
        let view = db.inspect(&session)?;
        let state = view.snapshot;
        let available = view
            .settings
            .budget
            .saturating_sub(state.spent)
            .saturating_sub(state.reserved);
        println!(
            "session={session} mode={} budget={}",
            view.settings.mode.name(),
            if view.settings.limits.unlimited_session_dollars {
                "unlimited".into()
            } else {
                dollars(view.settings.budget)
            }
        );
        println!(
            "settled={} outstanding={} available={}",
            scram::ledger::exact_dollars(state.spent, state.submicro_picos),
            dollars(state.reserved),
            if view.settings.limits.unlimited_session_dollars {
                "unlimited".into()
            } else {
                if state.submicro_picos != 0 && available > 0 {
                    scram::ledger::exact_dollars(available - 1, 1_000_000 - state.submicro_picos)
                } else {
                    dollars(available)
                }
            }
        );
        println!(
            "trip={}",
            state.trip.as_ref().map(reason).as_deref().unwrap_or("none")
        );
        for metadata in db.retry_report(&session)? {
            println!("tool_retry_warning={metadata}");
        }
        for line in db.prompt_report(&session)? {
            println!("{line}");
        }
        for line in db.semantic_report(&session)? {
            println!("{line}");
        }
        for limit in &view.policy.limits {
            println!("policy {}", limit.summary());
        }
        if view.policy.unknown_token_calls > 0 {
            println!(
                "unknown_token_calls={} (applicable token limits fail closed)",
                view.policy.unknown_token_calls
            );
        }
        if let Some(mut last) = view.policy.last_refusal {
            last.retry_after_ms = None; // A previous decision is not a current retry forecast.
            println!(
                "last_refusal={} requested={}",
                last.summary(),
                last.requested
            );
        }
        println!("unresolved={}", view.unresolved.len());
        for (id, node, amount) in view.unresolved {
            let detail = view
                .reasons
                .get(&id)
                .map(|r| format!(" reason={r}"))
                .unwrap_or_default();
            println!(
                "call={id} node={node} reservation={}{detail}",
                dollars(amount)
            );
        }
    } else {
        let id = call.ok_or("--call is required")?;
        let cost = cost.ok_or("--actual-cost is required")?;
        let result = Database::existing(&path)?.resolve(&session, id, cost)?;
        println!(
            "session={session} call={id} actual_cost={} reservation={} replay={} provider_tokens=unknown",
            dollars(cost),
            dollars(result.reservation),
            result.replay
        );
        if cost > result.reservation {
            println!(
                "actual cost exceeds reservation by {}",
                dollars(cost - result.reservation)
            );
        }
    }
    Ok(())
}
fn enable_semantics(
    db: Database,
    model: PathBuf,
    config: scram::semantic::Config,
    verbose: bool,
) -> Result<(Database, scram::semantic::Worker), Error> {
    db.semantic_status("loading")?;
    let (sender, worker) = scram::semantic::start(
        db.clone(),
        config,
        move || Ok(Box::new(scram::semantic::Local::open(&model)?)),
        verbose,
    )?;
    Ok((db.with_semantics(sender), worker))
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("scram: {err}");
            ExitCode::from(2)
        }
    }
}
