use std::io;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures::StreamExt;
use homecode_core::agent::parse_model_ref;
use homecode_core::bus::BusEvent;
use homecode_core::ir::{Part, SessionStatus, ToolStateKind};
use homecode_core::permission::Reply;
use homecode_session::SessionEngine;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

enum EntryKind {
    User,
    Assistant,
    Reasoning,
    Tool,
    System,
}

struct FeedEntry {
    id: Option<String>,
    kind: EntryKind,
    text: String,
}

struct PendingPermission {
    id: String,
    permission: String,
    patterns: Vec<String>,
}

pub async fn run_tui(
    engine: Arc<SessionEngine>,
    initial_session_id: Option<String>,
    initial_prompt: Option<String>,
) -> Result<(), String> {
    let mut session = match initial_session_id {
        Some(sid) => engine
            .store
            .get_session(&sid)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Session '{sid}' not found"))?,
        None => engine.create_session(None, None, None, None)?,
    };

    enable_raw_mode().map_err(|e| e.to_string())?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).map_err(|e| e.to_string())?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(|e| e.to_string())?;

    let res = event_loop(&mut terminal, engine, &mut session.id, initial_prompt).await;

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();

    res
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    engine: Arc<SessionEngine>,
    session_id: &mut String,
    initial_prompt: Option<String>,
) -> Result<(), String> {
    let mut entries: Vec<FeedEntry> = Vec::new();
    let mut input = String::new();
    let mut busy = false;
    let mut scroll_offset: u16 = 0;
    let mut auto_scroll = true;
    let mut pending_perm: Option<PendingPermission> = None;
    let mut pending_question: Option<(String, String, String)> = None;
    let mut current_agent = engine.agents.default_agent(&engine.config).to_string();
    let mut current_model = engine
        .default_model_for_agent(&current_agent)
        .map(|m| format!("{}/{}", m.provider_id, m.model_id))
        .unwrap_or_else(|| "llama/default".to_string());

    if let Ok(existing) = engine.get_or_load_messages(session_id) {
        for m in existing {
            let is_user = matches!(m.role, homecode_core::ir::MessageRole::User);
            for p in m.parts {
                match p {
                    Part::Text {
                        id,
                        text,
                        synthetic: false,
                        ..
                    } => {
                        entries.push(FeedEntry {
                            id: Some(id),
                            kind: if is_user {
                                EntryKind::User
                            } else {
                                EntryKind::Assistant
                            },
                            text,
                        });
                    }
                    Part::Reasoning { id, text, .. } if !text.is_empty() => {
                        entries.push(FeedEntry {
                            id: Some(id),
                            kind: EntryKind::Reasoning,
                            text,
                        });
                    }
                    Part::Tool {
                        id, tool, state, ..
                    } => {
                        let icon = match state.status {
                            ToolStateKind::Completed => "✓",
                            ToolStateKind::Error => "✗",
                            _ => "…",
                        };
                        let label = state.title.unwrap_or(tool);
                        entries.push(FeedEntry {
                            id: Some(id),
                            kind: EntryKind::Tool,
                            text: format!("{icon} {label}"),
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(p) = initial_prompt
        && !p.trim().is_empty()
    {
        entries.push(FeedEntry {
            id: None,
            kind: EntryKind::User,
            text: p.clone(),
        });
        let eng = Arc::clone(&engine);
        let sid = session_id.clone();
        let ag = current_agent.clone();
        busy = true;
        tokio::spawn(async move {
            let _ = eng.prompt(&sid, &p, Some(&ag), None).await;
        });
    }

    let mut bus_rx = engine.bus.subscribe();
    let mut term_events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(50));

    loop {
        let hg_tag = if engine.companions.homegrep.is_available() {
            "HomeGrep:ON"
        } else {
            "HomeGrep:off"
        };
        let hm_tag = if engine.companions.homemem.is_available() {
            "HomeMem:ON"
        } else {
            "HomeMem:off"
        };

        terminal
            .draw(|f| {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(1),
                        Constraint::Min(5),
                        Constraint::Length(3),
                    ])
                    .split(f.area());

                let status_txt = if busy { "● working" } else { "○ idle" };
                let header = Line::from(vec![
                    Span::styled(
                        " HomeCode ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!(
                        " {} | {current_agent} | {current_model} | {hg_tag} | {hm_tag} | {status_txt}",
                        engine.workspace_dir.display()
                    )),
                ]);
                f.render_widget(Paragraph::new(header), chunks[0]);

                let mut lines: Vec<Line> = Vec::new();
                for e in &entries {
                    let (prefix, style) = match e.kind {
                        EntryKind::User => (
                            "> ",
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        ),
                        EntryKind::Assistant => ("", Style::default().fg(Color::White)),
                        EntryKind::Reasoning => (
                            "  thought: ",
                            Style::default()
                                .fg(Color::DarkGray)
                                .add_modifier(Modifier::ITALIC),
                        ),
                        EntryKind::Tool => ("  ", Style::default().fg(Color::Yellow)),
                        EntryKind::System => ("! ", Style::default().fg(Color::Cyan)),
                    };
                    for (i, line_str) in e.text.lines().enumerate() {
                        let p = if i == 0 { prefix } else { "  " };
                        lines.push(Line::from(vec![Span::styled(
                            format!("{p}{line_str}"),
                            style,
                        )]));
                    }
                    lines.push(Line::from(""));
                }

                let feed_height = chunks[1].height.saturating_sub(2);
                let total_lines = lines.len() as u16;
                if auto_scroll {
                    scroll_offset = total_lines.saturating_sub(feed_height);
                }

                let feed = Paragraph::new(lines)
                    .block(Block::default().borders(Borders::ALL).title(" Conversation "))
                    .wrap(Wrap { trim: false })
                    .scroll((scroll_offset, 0));
                f.render_widget(feed, chunks[1]);

                let input_box = Paragraph::new(input.as_str())
                    .block(Block::default().borders(Borders::ALL).title(
                        " Prompt (Enter=send, /new, /agent, /model provider/model@max, /quit, Ctrl+C=cancel) ",
                    ))
                    .wrap(Wrap { trim: false });
                f.render_widget(input_box, chunks[2]);

                if let Some(perm) = &pending_perm {
                    let area = centered_rect(70, 30, f.area());
                    f.render_widget(Clear, area);
                    let modal = Paragraph::new(format!(
                        "Permission required: {}\nPatterns: {}\n\n[y] Allow once   [a] Always allow   [n] Reject",
                        perm.permission,
                        perm.patterns.join(", ")
                    ))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(" Permission Request "),
                    )
                    .wrap(Wrap { trim: false });
                    f.render_widget(modal, area);
                } else if let Some((_, prompt_q, q_buf)) = &pending_question {
                    let area = centered_rect(70, 32, f.area());
                    f.render_widget(Clear, area);
                    let modal = Paragraph::new(format!(
                        "{prompt_q}\n\nAnswer: {q_buf}_\n\n[Enter] Submit   [Esc] Cancel"
                    ))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(" Question "),
                    )
                    .wrap(Wrap { trim: false });
                    f.render_widget(modal, area);
                }
            })
            .map_err(|e| e.to_string())?;

        tokio::select! {
            _ = tick.tick() => {}
            ev = bus_rx.recv() => {
                match ev {
                    Ok(BusEvent::SessionStatus { session_id: sid, status }) if sid == *session_id => {
                        busy = matches!(status, SessionStatus::Busy);
                    }
                    Ok(BusEvent::SessionError { session_id: sid, error }) if sid == *session_id => {
                        busy = false;
                        entries.push(FeedEntry { id: None, kind: EntryKind::System, text: format!("Error: {error}") });
                    }
                    Ok(BusEvent::PartUpdated { part }) => {
                        match *part {
                            Part::Text { id, session_id: sid, text, synthetic: false, .. } if sid == *session_id => {
                                if let Some(existing) = entries.iter_mut().find(|e| e.id.as_deref() == Some(&id)) {
                                    existing.text = text;
                                } else {
                                    entries.push(FeedEntry { id: Some(id), kind: EntryKind::Assistant, text });
                                }
                            }
                            Part::Reasoning { id, session_id: sid, text, .. } if sid == *session_id => {
                                if let Some(existing) = entries.iter_mut().find(|e| e.id.as_deref() == Some(&id)) {
                                    existing.text = text;
                                } else {
                                    entries.push(FeedEntry { id: Some(id), kind: EntryKind::Reasoning, text });
                                }
                            }
                            Part::Tool { id, session_id: sid, tool, state, .. } if sid == *session_id => {
                                let icon = match state.status {
                                    ToolStateKind::Completed => "✓",
                                    ToolStateKind::Error => "✗",
                                    _ => "⠋",
                                };
                                let label = state.title.unwrap_or(tool);
                                let line = format!("{icon} {label}");
                                if let Some(existing) = entries.iter_mut().find(|e| e.id.as_deref() == Some(&id)) {
                                    existing.text = line;
                                } else {
                                    entries.push(FeedEntry { id: Some(id), kind: EntryKind::Tool, text: line });
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(BusEvent::PartDelta { session_id: sid, part_id, delta, .. }) if sid == *session_id => {
                        if let Some(existing) = entries.iter_mut().find(|e| e.id.as_deref() == Some(&part_id)) {
                            existing.text.push_str(&delta);
                        }
                    }
                    Ok(BusEvent::PermissionAsked { id, session_id: sid, permission, patterns, .. }) if sid == *session_id => {
                        pending_perm = Some(PendingPermission { id, permission, patterns });
                    }
                    Ok(BusEvent::QuestionAsked { id, session_id: sid, questions }) if sid == *session_id => {
                        let qtext = questions
                            .as_array()
                            .and_then(|arr| arr.first())
                            .and_then(|item| item.get("question").and_then(|v| v.as_str()))
                            .unwrap_or("Input requested:")
                            .to_string();
                        pending_question = Some((id, qtext, String::new()));
                    }
                    _ => {}
                }
            }
            maybe_key = term_events.next() => {
                let Some(Ok(Event::Key(key))) = maybe_key else { continue; };
                if key.kind != KeyEventKind::Press {
                    continue;
                }

                if let Some(perm) = pending_perm.as_ref() {
                    match key.code {
                        KeyCode::Char('y') => {
                            engine.reply_permission(&perm.id, Reply::Once, None);
                            pending_perm = None;
                        }
                        KeyCode::Char('a') => {
                            engine.reply_permission(&perm.id, Reply::Always, None);
                            pending_perm = None;
                        }
                        KeyCode::Char('n') | KeyCode::Esc => {
                            engine.reply_permission(&perm.id, Reply::Reject, None);
                            pending_perm = None;
                        }
                        _ => {}
                    }
                    continue;
                }

                if let Some((ref qid, _, ref mut q_buf)) = pending_question {
                    match key.code {
                        KeyCode::Enter => {
                            let ans = q_buf.trim().to_string();
                            let id_done = qid.clone();
                            pending_question = None;
                            engine.questions.resolve(&id_done, serde_json::json!([[ans]]));
                        }
                        KeyCode::Esc => {
                            let id_done = qid.clone();
                            pending_question = None;
                            engine.questions.resolve(&id_done, serde_json::json!([["No"]]));
                        }
                        KeyCode::Backspace => {
                            q_buf.pop();
                        }
                        KeyCode::Char(c) => {
                            q_buf.push(c);
                        }
                        _ => {}
                    }
                    continue;
                }

                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    if busy {
                        engine.cancel(session_id);
                        entries.push(FeedEntry { id: None, kind: EntryKind::System, text: "Cancelled active run.".into() });
                    } else {
                        break;
                    }
                    continue;
                }

                match key.code {
                    KeyCode::PageUp => {
                        auto_scroll = false;
                        scroll_offset = scroll_offset.saturating_sub(10);
                    }
                    KeyCode::PageDown => {
                        scroll_offset = scroll_offset.saturating_add(10);
                    }
                    KeyCode::End => {
                        auto_scroll = true;
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Enter => {
                        let submitted = std::mem::take(&mut input);
                        let trimmed = submitted.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed == "/quit" || trimmed == "/exit" {
                            break;
                        }
                        if trimmed == "/clear" {
                            entries.clear();
                            continue;
                        }
                        if trimmed == "/new" {
                            if let Ok(next) = engine.create_session(None, Some(current_agent.clone()), parse_model_ref(&current_model), None) {
                                *session_id = next.id;
                                entries.clear();
                                entries.push(FeedEntry { id: None, kind: EntryKind::System, text: format!("Started new session {}", session_id) });
                            }
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("/agent ") {
                            current_agent = rest.trim().to_string();
                            entries.push(FeedEntry { id: None, kind: EntryKind::System, text: format!("Switched agent to {current_agent}") });
                            continue;
                        }
                        if let Some(rest) = trimmed.strip_prefix("/model ") {
                            current_model = rest.trim().to_string();
                            entries.push(FeedEntry { id: None, kind: EntryKind::System, text: format!("Switched model to {current_model}") });
                            continue;
                        }

                        if !busy {
                            auto_scroll = true;
                            entries.push(FeedEntry { id: None, kind: EntryKind::User, text: trimmed.to_string() });
                            let eng = Arc::clone(&engine);
                            let sid = session_id.clone();
                            let prompt_str = trimmed.to_string();
                            let ag = current_agent.clone();
                            let mod_ref = parse_model_ref(&current_model);
                            busy = true;
                            tokio::spawn(async move {
                                let _ = eng.prompt(&sid, &prompt_str, Some(&ag), mod_ref).await;
                            });
                        }
                    }
                    KeyCode::Char(c) => {
                        input.push(c);
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

fn centered_rect(
    percent_x: u16,
    percent_y: u16,
    r: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}
