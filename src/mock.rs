use scram::detector::Tool;
use scram::ledger::Quote;
pub use scram::ledger::dollars;
use scram::state::{Engine, Mode, Reason, Settings};
use serde_json::json;

pub fn reason(r: &Reason) -> String {
    match r {
        Reason::Limit(hit) => hit.summary(),
        Reason::Budget => "budget reached".into(),
        Reason::Reservation { open, requested } => format!(
            "reservation exceeds remaining budget (open={} requested={})",
            dollars(*open),
            dollars(*requested)
        ),
        Reason::ToolLoop { node, turns } => {
            format!("repeated tool call node={node} matching_turns={turns:?}")
        }
    }
}

pub enum Backend {
    Memory(Engine),
    Sqlite(scram::database::Database),
}

pub fn run(
    engine: Backend,
    session: &str,
    settings: Settings,
) -> Result<(), scram::database::Error> {
    script(engine, session, settings, &mut std::io::stdout(), None)
}
pub fn script(
    engine: Backend,
    session: &str,
    settings: Settings,
    out: &mut dyn std::io::Write,
    paced: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), scram::database::Error> {
    let mode = settings.mode;
    let mode_name = mode.name();
    writeln!(
        out,
        "session={session} mode={mode_name} budget={}",
        if settings.limits.unlimited_session_dollars {
            "unlimited".into()
        } else {
            dollars(settings.budget)
        }
    )?;
    // input tokens, enforceable output limit, simulated actual output, tool result
    let turns = [
        ("planner", 100, 50, 25, "handoff"),
        ("researcher", 200, 100, 50, "search_docs"),
        ("researcher", 200, 100, 50, "search_docs"),
        ("researcher", 200, 100, 50, "search_docs"),
        ("planner", 100, 50, 25, "finish"),
    ];
    for (node, input, max_output, actual, action) in turns {
        if let Some(stop) = paced {
            for _ in 0..10 {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(65));
            }
        }
        let quote = Quote {
            input,
            max_output,
            input_rate: 100,
            output_rate: 200,
        };
        let admission = match &engine {
            Backend::Memory(e) => e.admit(session, node, quote),
            Backend::Sqlite(db) => db.admit(session, node, quote)?,
        };
        let id = match admission {
            Ok(id) => id,
            Err(block) => {
                writeln!(
                    out,
                    "next admission=blocked session={} node={node} spent={} reason={}",
                    block.session,
                    dollars(block.spent),
                    reason(&block.reason)
                )?;
                if matches!(&block.reason,Reason::Limit(hit) if hit.scope==scram::policy::Scope::Node)
                {
                    continue;
                }
                break;
            }
        };
        if matches!(mode, Mode::Strict) {
            let state = match &engine {
                Backend::Memory(e) => e.snapshot(session).expect("admitted session"),
                Backend::Sqlite(db) => db.inspect(session)?.snapshot,
            };
            writeln!(
                out,
                "admit turn={id} max_output={max_output} reserved={}",
                dollars(state.reserved)
            )?;
        }
        let tool = match action {
            "handoff" => Some(Tool {
                name: action.into(),
                args: json!({"to": "researcher"}),
            }),
            "search_docs" => Some(Tool {
                name: action.into(),
                args: json!({"query": "circuit breakers"}),
            }),
            _ => None,
        };
        let result = match &engine {
            Backend::Memory(e) => e
                .settle(id, actual, tool)
                .map_err(|err| format!("settlement: {err:?}"))?,
            Backend::Sqlite(db) => db.settle(session, id, actual, tool)?,
        };
        writeln!(
            out,
            "turn={id} node={node} action={action} input={input} output={actual} spent={}",
            dollars(result.spent)
        )?;
        if let Some(trip) = result.trip {
            writeln!(out, "trip session={session} reason={}", reason(&trip))?;
        }
    }
    Ok(())
}
