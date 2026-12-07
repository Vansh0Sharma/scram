use crate::mock::dollars;
use crossterm::{
    cursor::{Hide, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::Line,
    widgets::{Block, Gauge, Paragraph, Row, Table, TableState, Wrap},
};
use scram::{
    dashboard::{Dashboard, label, trip_text},
    database::{Database, Error},
};
use std::{
    io::{self, IsTerminal},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub fn validate() -> Result<(), Error> {
    if !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || std::env::var("TERM").as_deref() == Ok("dumb")
        || !terminal::size().is_ok_and(|(w, h)| w > 0 && h > 0)
    {
        return Err(
            "--tui requires an interactive terminal on stdin and stdout with a usable size".into(),
        );
    }
    Ok(())
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), Show);
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}
struct Signals(Vec<signal_hook::SigId>);
impl Drop for Signals {
    fn drop(&mut self) {
        for id in self.0.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

#[derive(Default)]
struct Navigation {
    feed: bool,
    metrics: bool,
    row: usize,
    back: usize,
}
impl Navigation {
    fn move_by(&mut self, delta: isize, v: &Dashboard) {
        if self.feed {
            self.back = self
                .back
                .saturating_add_signed(-delta)
                .min(v.feed.len().saturating_sub(1));
        } else {
            self.row = self
                .row
                .saturating_add_signed(delta)
                .min(v.nodes.len().saturating_sub(1));
        }
    }
    fn session(&mut self, v: &Dashboard, delta: isize) -> String {
        self.row = 0;
        self.back = 0;
        let Some(i) = v.sessions.iter().position(|id| *id == v.selected) else {
            return String::new();
        };
        v.sessions[(i as isize + delta).rem_euclid(v.sessions.len() as isize) as usize].clone()
    }
}
fn count(v: Option<u128>) -> String {
    v.map(|v| v.to_string()).unwrap_or_else(|| "-".into())
}
fn number(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into())
}
fn draw(f: &mut Frame, v: &Dashboard, n: &Navigation, endpoint: &str) {
    let area = f.area();
    let narrow = area.width < 80;
    let footer = if narrow {
        "←/→ session  Tab focus  ↑/↓  ?  r  q"
    } else {
        "←/→ session   Tab nodes/feed   ↑/↓ scroll   ? metrics   r refresh   q quit"
    };
    let [title, totals, gauge, status, body, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(if narrow { 2 } else { 1 }),
        Constraint::Length(1),
        Constraint::Length((if narrow { 2 } else { 1 }) + u16::from(!v.policy.limits.is_empty())),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let name = if v.settings.is_some() {
        label(&v.selected)
    } else {
        "waiting for a session".into()
    };
    f.render_widget(
        Paragraph::new(format!(" SCRAM   {name}   {endpoint}"))
            .bold()
            .cyan(),
        title,
    );
    f.render_widget(Paragraph::new(footer).dark_gray(), keys);
    let Some(s) = v.settings else { return };
    let money = format!(
        "Spent {} / {}   Reserved {}",
        scram::ledger::exact_dollars(v.spent, v.submicro_picos),
        if s.limits.unlimited_session_dollars {
            "unlimited".into()
        } else {
            dollars(s.budget)
        },
        dollars(v.reserved)
    );
    f.render_widget(Paragraph::new(money).wrap(Wrap { trim: false }), totals);
    let ratio = if s.limits.unlimited_session_dollars {
        0.0
    } else if s.budget == 0 {
        1.0
    } else {
        ((v.spent as f64 + f64::from(v.submicro_picos) / 1_000_000.) / s.budget as f64).min(1.0)
    };
    let tripped = v.trip.is_some()
        || !s.limits.unlimited_session_dollars
            && s.mode == scram::state::Mode::Measured
            && v.spent >= s.budget;
    let color = if tripped {
        Color::LightRed
    } else {
        Color::Cyan
    };
    f.render_widget(
        Gauge::default()
            .ratio(ratio)
            .label(s.mode.name())
            .gauge_style(Style::default().fg(color)),
        gauge,
    );
    let breaker = v.trip.as_ref().map(trip_text).unwrap_or_else(|| {
        if tripped {
            "TRIPPED budget reached".into()
        } else {
            "Breaker ready".into()
        }
    });
    let breaker = if !v.policy.limits.is_empty() {
        let status = v
            .policy
            .limits
            .iter()
            .find(|s| s.blocked && s.scope != scram::policy::Scope::Node)
            .or_else(|| v.policy.limits.iter().find(|s| s.blocked));
        let suffix = status
            .map(|d| d.summary())
            .unwrap_or_else(|| "Optional limits available".into());
        let headline =
            if v.trip.is_none() && status.is_some_and(|s| s.scope != scram::policy::Scope::Node) {
                "Session admission blocked".into()
            } else {
                breaker
            };
        let headline = if !tripped && status.is_some_and(|s| s.scope == scram::policy::Scope::Node)
        {
            "Session open • node limit".to_owned()
        } else {
            headline
        };
        format!("{headline}\n{suffix}")
    } else {
        breaker
    };
    f.render_widget(
        Paragraph::new(breaker).fg(color).wrap(Wrap { trim: false }),
        status,
    );
    if n.metrics {
        let definitions = "Calls count every admission. Input and output sum known settled tokens. Cost includes operator resolutions.

Avg and nearest-rank P95 use the 128 most recently admitted settled HTTP calls with durations per node. TTFT averages available first-delta times in that window.

Out/s total divides stream output tokens by summed request-start-to-completion seconds for timed streams in the window. A dash means no sample.";
        f.render_widget(
            Paragraph::new(definitions)
                .wrap(Wrap { trim: true })
                .block(Block::bordered().title(" Metrics • ? to close ")),
            body,
        );
        return;
    }
    let [nodes, feed] = Layout::vertical([
        Constraint::Length(if narrow {
            5
        } else {
            (v.nodes.len() + 3).clamp(3, 8) as u16
        }),
        Constraint::Min(1),
    ])
    .areas(body);
    let block = Block::bordered().title(if n.feed { " Nodes " } else { " Nodes • " });
    if narrow {
        let detail=v.nodes.iter().nth(n.row).map(|(name,stats)|{
            let (avg,p95)=stats.latency().unzip();
            format!("{}  {} calls  {}\nin/out {}/{}  avg/p95 ms {}/{}\nTTFT ms {}  output/s (total) {}",label(name),stats.calls,scram::ledger::exact_dollars(stats.cost,stats.submicro_picos),count(stats.input),count(stats.output),number(avg.map(|v|v/1000.)),number(p95.map(|v|v as f64/1000.)),number(stats.ttft().map(|v|v/1000.)),number(stats.rate()))
        }).unwrap_or_default();
        f.render_widget(Paragraph::new(detail).block(block), nodes);
    } else {
        let rows = v.nodes.iter().map(|(name, stats)| {
            let (avg, p95) = stats.latency().unzip();
            Row::new([
                label(name),
                stats.calls.to_string(),
                count(stats.input),
                count(stats.output),
                scram::ledger::exact_dollars(stats.cost, stats.submicro_picos),
                number(avg.map(|v| v / 1000.)),
                number(p95.map(|v| v as f64 / 1000.)),
                number(stats.ttft().map(|v| v / 1000.)),
                number(stats.rate()),
            ])
        });
        let table = Table::new(
            rows,
            [
                Constraint::Min(8),
                Constraint::Length(5),
                Constraint::Length(6),
                Constraint::Length(6),
                Constraint::Length(10),
                Constraint::Length(7),
                Constraint::Length(7),
                Constraint::Length(7),
                Constraint::Length(12),
            ],
        )
        .header(
            Row::new([
                "Node",
                "Calls",
                "Input",
                "Output",
                "Cost",
                "Avg ms",
                "P95 ms",
                "TTFT ms",
                "Out/s total",
            ])
            .bold(),
        )
        .row_highlight_style(Style::default().fg(Color::LightCyan))
        .block(block);
        f.render_stateful_widget(
            table,
            nodes,
            &mut TableState::default().with_selected(Some(n.row)),
        );
    }
    render_feed(f, v, n, feed);
}
fn render_feed(f: &mut Frame, v: &Dashboard, n: &Navigation, area: Rect) {
    let end = v.feed.len().saturating_sub(n.back);
    let start = end.saturating_sub(area.height.saturating_sub(2) as usize);
    let lines: Vec<_> = v.feed[start..end]
        .iter()
        .map(|(_, s)| Line::from(s.as_str()))
        .collect();
    f.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(if n.feed {
            " Events • "
        } else {
            " Events "
        })),
        area,
    );
}
pub fn run(
    db: Database,
    mut selected: String,
    endpoint: &str,
    stop: Arc<AtomicBool>,
) -> Result<(), Error> {
    validate()?;
    let mut signals = Signals(Vec::new());
    #[cfg(unix)]
    for sig in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ] {
        signals
            .0
            .push(signal_hook::flag::register(sig, stop.clone())?);
    }
    let _restore = Screen;
    terminal::enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut v = Dashboard::default();
    let mut nav = Navigation::default();
    let mut force = true;
    let mut refresh = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if force || Instant::now() >= refresh {
            v = db.dashboard(v, selected.clone(), force)?;
            selected = v.selected.clone();
            nav.row = nav.row.min(v.nodes.len().saturating_sub(1));
            refresh = Instant::now() + Duration::from_millis(250);
            force = false;
        }
        term.draw(|f| draw(f, &v, &nav, endpoint))?;
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Char('?') => nav.metrics = !nav.metrics,
                KeyCode::Char('r') => force = true,
                KeyCode::Tab | KeyCode::BackTab => nav.feed = !nav.feed,
                KeyCode::Up => nav.move_by(-1, &v),
                KeyCode::Down => nav.move_by(1, &v),
                KeyCode::Left | KeyCode::Right => {
                    selected = nav.session(&v, if key.code == KeyCode::Left { -1 } else { 1 });
                    force = true;
                }
                _ => (),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use scram::{
        ledger::Quote,
        state::{Mode, Settings},
    };
    fn view() -> Dashboard {
        let db = Database::memory().unwrap();
        db.resume(
            "alpha",
            Settings {
                limits: Default::default(),
                budget: 100,
                mode: Mode::Measured,
                repeats: 3.try_into().unwrap(),
            },
        )
        .unwrap();
        let q = Quote {
            input: 10,
            max_output: 10,
            input_rate: 5,
            output_rate: 10,
        };
        let id = db.admit("alpha", "researcher", q).unwrap().unwrap();
        db.settle("alpha", id, 10, None).unwrap();
        db.resume(
            "beta",
            Settings {
                limits: Default::default(),
                budget: 100,
                mode: Mode::Measured,
                repeats: 3.try_into().unwrap(),
            },
        )
        .unwrap();
        db.dashboard(Dashboard::default(), "alpha".into(), false)
            .unwrap()
    }
    fn screen(v: &Dashboard, w: u16, h: u16) -> String {
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, v, &Navigation::default(), "mock"))
            .unwrap();
        term.backend()
            .buffer()
            .content
            .chunks(usize::from(w))
            .map(|r| r.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }
    #[test]
    fn over_budget_remains_visible_with_a_full_gauge() {
        let s = screen(&view(), 100, 20);
        assert!(s.contains("Spent $0.000150 / $0.000100"));
        assert!(s.contains("TRIPPED budget reached"));
    }
    #[test]
    fn node_cap_leaves_the_session_visibly_open() {
        let db = Database::memory().unwrap();
        let mut settings = view().settings.unwrap();
        settings.limits.node_tokens = Some(5);
        db.resume("s", settings).unwrap();
        let q = Quote {
            input: 3,
            max_output: 2,
            input_rate: 1,
            output_rate: 1,
        };
        let id = db.admit("s", "researcher", q).unwrap().unwrap();
        db.settle("s", id, 2, None).unwrap();
        let frame = screen(
            &db.dashboard(Dashboard::default(), "s".into(), false)
                .unwrap(),
            90,
            20,
        );
        assert!(frame.contains("Session open • node limit"));
        assert!(frame.contains("node=researcher tokens 5/5 held=0 blocked"));
    }
    #[test]
    fn compact_layout_includes_missing_latency_and_focus_navigation() {
        let v = view();
        let s = screen(&v, 52, 18);
        assert!(s.contains("researcher  1 calls"));
        assert!(s.contains("avg/p95 ms -/-"));
        assert!(s.contains("TTFT ms -"));
        assert!(!screen(&v, 12, 4).is_empty());
        let mut nav = Navigation::default();
        assert_eq!(nav.session(&v, 1), "beta");
        nav.feed = true;
        nav.move_by(-1, &v);
        assert_eq!(nav.back, 1);
        assert_eq!(nav.row, 0);
        nav.move_by(1, &v);
        assert_eq!(nav.back, 0);
    }
}
