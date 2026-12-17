use crate::state::{AppState, BotRow, Command, LogKind};
use crossterm::{event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers}, execute, terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen}};
use eyre::Result;
use futures_util::StreamExt;
use ratatui::{backend::CrosstermBackend, layout::{Constraint, Direction, Layout}, style::{Color, Modifier, Style}, text::{Line, Span}, widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap}, Terminal};
use std::{io::{self, Stdout}, panic, sync::OnceLock, time::Duration};
use tokio::sync::{mpsc, RwLock};
use tui_input::{backend::crossterm::EventHandler, Input};

struct TerminalGuard;
impl TerminalGuard { fn enter() -> Result<Self> { enable_raw_mode()?; execute!(io::stdout(), EnterAlternateScreen)?; Ok(Self) } }
impl Drop for TerminalGuard { fn drop(&mut self) { let _ = disable_raw_mode(); let _ = execute!(io::stdout(), LeaveAlternateScreen); } }
static PANIC_HOOK: OnceLock<()> = OnceLock::new();
fn install_panic_recovery() {
    PANIC_HOOK.get_or_init(|| {
        let prior = panic::take_hook();
        panic::set_hook(Box::new(move |info| { let _ = disable_raw_mode(); let _ = execute!(io::stdout(), LeaveAlternateScreen); prior(info); }));
    });
}

pub async fn run(state: std::sync::Arc<RwLock<AppState>>, tx: mpsc::Sender<Command>) -> Result<()> {
    install_panic_recovery();
    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut events = EventStream::new();
    let mut input = Input::default();
    let mut history: Vec<String> = Vec::new();
    let mut hist_index = 0usize;
    let mut tick = tokio::time::interval(Duration::from_millis(33));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let app = state.read().await;
                draw(&mut terminal, &app, &input)?;
                if app.quit { break; }
            }
            event = events.next() => {
                match event {
                    Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                        if key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)) {
                            let _ = tx.send(Command::Quit).await;
                            state.write().await.quit = true;
                            break;
                        }
                        match key.code {
                            KeyCode::Enter => { let raw = input.value().to_string(); if !raw.trim().is_empty() { history.push(raw.clone()); hist_index = history.len(); crate::state::submit(&tx, &state, &raw).await; } input.reset(); }
                            KeyCode::Up => { if hist_index > 0 { hist_index -= 1; input = Input::new(history[hist_index].clone()); } }
                            KeyCode::Down => { if hist_index + 1 < history.len() { hist_index += 1; input = Input::new(history[hist_index].clone()); } else { hist_index = history.len(); input.reset(); } }
                            _ => { input.handle_event(&Event::Key(key)); }
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        let mut app = state.write().await;
                        match mouse.kind {
                            crossterm::event::MouseEventKind::ScrollUp => { app.scroll = app.scroll.saturating_sub(3); app.follow = false; }
                            crossterm::event::MouseEventKind::ScrollDown => { app.scroll = app.scroll.saturating_add(3).min(app.logs.len().saturating_sub(1) as u16); app.follow = app.scroll as usize >= app.logs.len().saturating_sub(1); }
                            _ => {}
                        }
                    }
                    Some(Err(e)) => return Err(e.into()),
                    None => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn draw(terminal: &mut Terminal<CrosstermBackend<Stdout>>, app: &AppState, input: &Input) -> Result<()> {
    terminal.draw(|frame| {
        let area = frame.area();
        let vertical = Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(3), Constraint::Min(8), Constraint::Length(4)]).split(area);
        let header = Line::from(vec![Span::styled(" ⚡ RUSTSWARM // C2 ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)), Span::styled(format!(" {} ", app.address), Style::default().fg(Color::White)), Span::styled(format!(" Via:{} ", app.version), Style::default().fg(Color::Magenta)), Span::styled(format!(" TARGET:{} ", app.target.as_deref().unwrap_or("IDLE")), Style::default().fg(if app.target.is_some() { Color::Red } else { Color::Green }).add_modifier(Modifier::BOLD)), Span::styled(format!(" UP {}s ", app.started.elapsed().as_secs()), Style::default().fg(Color::DarkGray))]);
        frame.render_widget(Paragraph::new(header).block(Block::default().borders(Borders::ALL).border_type(ratatui::widgets::BorderType::Rounded).border_style(Style::default().fg(Color::Cyan))), vertical[0]);
        let columns = Layout::default().direction(Direction::Horizontal).constraints([Constraint::Percentage(30), Constraint::Percentage(70)]).split(vertical[1]);
        let rows: Vec<Row> = app.bots.iter().map(|b: &BotRow| Row::new(vec![Cell::from(b.name.as_str()), Cell::from(b.status.as_str()), Cell::from(b.hp.as_str()), Cell::from(b.ping.as_str()), Cell::from(b.coords.as_str()), Cell::from(b.action.as_str())])).collect();
        let table = Table::new(rows, [Constraint::Percentage(19), Constraint::Percentage(18), Constraint::Length(4), Constraint::Length(5), Constraint::Percentage(30), Constraint::Percentage(20)]).header(Row::new(vec!["Nick", "Status", "HP", "Ping", "XYZ", "Action"]).style(Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD))).block(Block::default().title(" SWARM // 0 ").borders(Borders::ALL).border_type(ratatui::widgets::BorderType::Rounded).border_style(Style::default().fg(Color::DarkGray)));
        frame.render_widget(table, columns[0]);
        let log_lines: Vec<Line> = app.logs.iter().map(|log| Line::from(Span::styled(&log.text, Style::default().fg(match log.kind { LogKind::System => Color::Cyan, LogKind::Chat => Color::Green, LogKind::Error => Color::Red })))).collect();
        let logs = Paragraph::new(log_lines).wrap(Wrap { trim: false }).scroll((app.scroll, 0)).block(Block::default().title(" EVENT STREAM // CHAT ").borders(Borders::ALL).border_type(ratatui::widgets::BorderType::Rounded).border_style(Style::default().fg(Color::DarkGray)));
        frame.render_widget(logs, columns[1]);
        let input_widget = Paragraph::new(Line::from(vec![Span::styled("rustswarm > ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)), Span::raw(input.value())])).block(Block::default().title(" COMMAND LINE // ↑↓ HISTORY  •  /help ").borders(Borders::ALL).border_type(ratatui::widgets::BorderType::Rounded).border_style(Style::default().fg(Color::Cyan)));
        frame.render_widget(input_widget, vertical[2]);
        frame.set_cursor_position((vertical[2].x + 13 + input.visual_cursor() as u16, vertical[2].y + 1));
    })?;
    Ok(())
}
