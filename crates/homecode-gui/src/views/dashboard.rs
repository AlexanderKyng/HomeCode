use chrono::TimeZone;
use iced::widget::text::Wrapping;
use iced::widget::{
    button, column, container, horizontal_space, row, scrollable, text, vertical_space,
};
use iced::{Alignment, Color, Element, Font, Length, Padding};

use crate::app::{
    AppMsg, GuiState, Screen, format_number, format_ts_short, heading_font, mono_font,
};
use crate::icons;
use crate::state::collect_file_changes;
use crate::theme::{self, Palette};
use crate::views::components;
use crate::views::{vcenter, vstart};

fn card_style(p: Palette) -> container::Style {
    theme::surface(if p.dark { p.panel } else { p.card_bg }, p.border, 18.0)
}

pub(crate) fn view<'a>(state: &'a GuiState, width: f32) -> Element<'a, AppMsg> {
    let p = state.palette();
    let needle = state.search_query.trim().to_lowercase();
    let sessions: Vec<&homecode_core::ir::Session> = state
        .sessions
        .iter()
        .filter(|s| {
            needle.is_empty() || s.title.to_lowercase().contains(&needle) || s.id.contains(&needle)
        })
        .collect();
    let latest = sessions.first().copied().or_else(|| state.sessions.first());
    let project_name = state
        .engine
        .as_ref()
        .and_then(|e| e.project.name.clone())
        .or_else(|| {
            state
                .options
                .workspace_dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| "HomeCode".to_string());

    let heading = column![
        text("Dashboard")
            .size((state.window_width * 0.025).clamp(30.0, 38.0))
            .color(p.ink)
            .font(heading_font(iced::font::Weight::Black)),
        text("Workspace overview and recent activity")
            .size(17.0)
            .color(p.muted),
    ]
    .spacing(4)
    .width(Length::Fill);

    let resume = match latest {
        Some(session) => {
            let sid = session.id.clone();
            let title = if session.title.is_empty() {
                "New session".to_string()
            } else {
                session.title.clone()
            };
            let tokens = session.tokens.input
                + session.tokens.output
                + session.tokens.reasoning
                + session.tokens.cache.read
                + session.tokens.cache.write;
            let agent = session.agent.clone().unwrap_or_else(|| "build".to_string());
            container(
                column![
                    text("Resume")
                        .size(17.0)
                        .color(p.ink)
                        .font(heading_font(iced::font::Weight::Bold)),
                    row![
                        container(icons::icon("folder", p.ink, 30.0))
                            .width(60)
                            .height(60)
                            .align_x(Alignment::Center)
                            .align_y(Alignment::Center)
                            .style(move |_| {
                                theme::surface(
                                    if p.dark {
                                        p.canvas
                                    } else {
                                        Color::from_rgb8(0xF1, 0xF2, 0xF4)
                                    },
                                    Color::TRANSPARENT,
                                    12.0,
                                )
                            }),
                        column![
                            text(title)
                                .size(18.0)
                                .color(p.ink)
                                .font(heading_font(iced::font::Weight::Bold))
                                .width(Length::Fill)
                                .wrapping(Wrapping::None),
                            row![
                                text(agent).size(14.0).color(p.muted),
                                text(project_name.clone()).size(14.0).color(p.muted),
                                text(format!(
                                    "{} · {} tokens",
                                    format_ts_short(session.time_updated),
                                    format_number(tokens)
                                ))
                                .size(13.5)
                                .color(p.muted)
                                .font(mono_font()),
                            ]
                            .spacing(14)
                            .align_y(Alignment::Center),
                            text(format!(
                                "{} messages · updated {}",
                                session.id.chars().take(10).collect::<String>(),
                                format_ts_short(session.time_updated)
                            ))
                            .size(12.5)
                            .color(p.muted),
                        ]
                        .spacing(4)
                        .width(Length::Fill),
                        button(vcenter(
                            row![
                                text("Open session")
                                    .size(14.0)
                                    .color(Color::from_rgb8(0xFB, 0xFB, 0xFB)),
                                icons::icon(
                                    "arrow-right",
                                    Color::from_rgb8(0xFB, 0xFB, 0xFB),
                                    15.0
                                ),
                            ]
                            .spacing(8)
                            .align_y(Alignment::Center),
                        ))
                        .height(40)
                        .padding([0, 17])
                        .on_press(AppMsg::SelectSession(sid))
                        .style(theme::primary_button(p)),
                    ]
                    .spacing(18)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                ]
                .spacing(14)
                .width(Length::Fill),
            )
            .padding(15)
            .width(Length::Fill)
            .style(move |_| card_style(p))
        }
        None => container(
            row![
                column![
                    text("Ready")
                        .size(18.0)
                        .color(p.ink)
                        .font(heading_font(iced::font::Weight::Bold)),
                    text("Start your first session").size(18.0).color(p.ink),
                    text("Local-first AI engineering with native Rust speed")
                        .size(13.5)
                        .color(p.muted),
                ]
                .spacing(4)
                .width(Length::Fill),
                button(vcenter(
                    text("New task")
                        .size(14.0)
                        .color(Color::from_rgb8(0xFB, 0xFB, 0xFB))
                ))
                .height(40)
                .padding([0, 17])
                .on_press(AppMsg::NewTask)
                .style(theme::primary_button(p)),
            ]
            .spacing(18)
            .align_y(Alignment::Center),
        )
        .padding(15)
        .width(Length::Fill)
        .style(move |_| card_style(p)),
    };

    let mut activity = column![].spacing(7).width(Length::Fill);
    if sessions.is_empty() {
        activity = activity.push(
            container(text("No sessions yet").size(12.0).color(p.muted))
                .padding([12, 2])
                .width(Length::Fill),
        );
    } else {
        for session in sessions.iter().take(8) {
            let sid = session.id.clone();
            let title = if session.title.is_empty() {
                "Untitled session".to_string()
            } else {
                session.title.clone()
            };
            let agent = session.agent.clone().unwrap_or_else(|| "build".to_string());
            let running = state.active_runs.contains_key(&session.id);
            let status = if running { "Running" } else { "Ready" };
            let status_color = if running { p.blue } else { p.muted };
            let tokens = session.tokens.input
                + session.tokens.output
                + session.tokens.reasoning
                + session.tokens.cache.read
                + session.tokens.cache.write;
            let row_button = button(vstart(
                row![
                    container(icons::icon(
                        "agent",
                        if running { p.blue } else { p.muted },
                        22.0
                    ))
                    .width(32)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
                    column![
                        text(title)
                            .size(14.0)
                            .color(p.ink)
                            .font(Font {
                                weight: iced::font::Weight::Semibold,
                                ..Font::DEFAULT
                            })
                            .width(Length::Fill)
                            .wrapping(Wrapping::None),
                        text(agent).size(13.0).color(p.muted),
                    ]
                    .spacing(2)
                    .width(Length::FillPortion(105)),
                    column![
                        text(format!("Updated {}", format_ts_short(session.time_updated)))
                            .size(13.5)
                            .color(p.ink)
                            .font(Font {
                                weight: iced::font::Weight::Semibold,
                                ..Font::DEFAULT
                            }),
                        text(format!("{} tokens", format_number(tokens)))
                            .size(13.0)
                            .color(p.muted)
                            .font(mono_font()),
                    ]
                    .spacing(2)
                    .width(Length::FillPortion(55)),
                    row![
                        components::status_dot(status_color, 8.0),
                        text(status).size(13.5).color(status_color),
                    ]
                    .spacing(7)
                    .align_y(Alignment::Center)
                    .width(Length::Fixed(110.0)),
                    icons::icon("chevron-right", p.muted, 16.0),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            ))
            .width(Length::Fill)
            .height(Length::Fixed(58.0))
            .padding([7, 10])
            .on_press(AppMsg::SelectSession(sid))
            .style(theme::dashboard_row_button(p));
            activity = activity.push(row_button);
        }
    }

    let activity_section = column![
        row![
            row![
                text("Recent sessions")
                    .size(18.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::Bold)),
                text(sessions.len().to_string())
                    .size(11.0)
                    .color(p.muted)
                    .font(mono_font()),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            horizontal_space(),
            button(vcenter(
                row![
                    icons::icon("plus", p.ink, 14.0),
                    text("New task").size(14.0).color(p.ink),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            ))
            .height(30)
            .padding([0, 9])
            .on_press(AppMsg::NewTask)
            .style(theme::section_button(p)),
        ]
        .align_y(Alignment::Center)
        .width(Length::Fill),
        activity,
    ]
    .spacing(11)
    .width(Length::Fill);

    let project_card = button(
        column![
            row![
                container(icons::icon("folder", p.ink, 20.0))
                    .width(38)
                    .height(38)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center)
                    .style(move |_| {
                        theme::surface(
                            if p.dark {
                                p.canvas
                            } else {
                                Color::from_rgb8(0xF1, 0xF2, 0xF4)
                            },
                            Color::TRANSPARENT,
                            9.0,
                        )
                    }),
                column![
                    text(project_name.clone())
                        .size(15.0)
                        .color(p.ink)
                        .font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..Font::DEFAULT
                        }),
                    text(state.options.workspace_dir.display().to_string())
                        .size(12.0)
                        .color(p.muted)
                        .font(mono_font())
                        .width(Length::Fill)
                        .wrapping(Wrapping::None),
                ]
                .spacing(3)
                .width(Length::Fill),
                icons::icon("arrow-right", p.muted, 16.0),
            ]
            .spacing(9)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            column![
                row![
                    icons::icon("branch", p.muted, 13.0),
                    text(
                        state
                            .branch
                            .clone()
                            .unwrap_or_else(|| "no branch".to_string())
                    )
                    .size(11.0)
                    .color(p.muted),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
                row![
                    icons::icon("tasks", p.muted, 13.0),
                    text(format!("{} sessions", state.sessions.len()))
                        .size(13.0)
                        .color(p.muted),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
                row![
                    icons::icon("shield", p.muted, 13.0),
                    text(
                        state
                            .options
                            .workspace_dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("workspace")
                            .to_string(),
                    )
                    .size(11.0)
                    .color(p.muted),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            ]
            .spacing(6)
            .width(Length::Fill),
        ]
        .spacing(12)
        .width(Length::Fill),
    )
    .width(Length::Fixed(300.0))
    .height(Length::Fixed(135.0))
    .padding(12)
    .on_press(AppMsg::SwitchScreen(Screen::Agent))
    .style(theme::dashboard_row_button(p));

    let projects_section = column![
        row![
            row![
                text("Projects")
                    .size(18.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::Bold)),
                text("1".to_string())
                    .size(11.0)
                    .color(p.muted)
                    .font(mono_font()),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .width(Length::Fill),
        row![project_card, horizontal_space()].width(Length::Fill),
    ]
    .spacing(11)
    .width(Length::Fill);

    let files = if state.active_session_id.is_some() {
        state.file_changes()
    } else {
        collect_file_changes(latest, &[])
    };
    let scope = latest
        .map(|s| s.title.clone())
        .unwrap_or_else(|| "No session selected".to_string());
    let mut file_list = column![].spacing(0).width(Length::Fill);
    for file in files.iter().take(8) {
        let status_color = match file.status.as_str() {
            "A" => p.green,
            "D" => p.red,
            _ => p.blue,
        };
        let row_content = row![
            container(
                text(file.status.clone())
                    .size(11.0)
                    .color(status_color)
                    .font(Font {
                        weight: iced::font::Weight::Bold,
                        ..Font::DEFAULT
                    })
            )
            .width(Length::Fixed(14.0)),
            icons::icon("file", p.muted, 14.0),
            text(file.path.clone())
                .size(12.5)
                .font(mono_font())
                .color(p.muted)
                .width(Length::Fill)
                .wrapping(Wrapping::None),
            text(format!("+{}", file.additions))
                .size(12.0)
                .font(mono_font())
                .color(p.green),
            text(format!("−{}", file.deletions))
                .size(12.0)
                .font(mono_font())
                .color(p.red),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill);
        let row_el: Element<'a, AppMsg> = if let Some(session) = latest {
            let sid = session.id.clone();
            button(vstart(row_content))
                .width(Length::Fill)
                .height(Length::Fixed(32.0))
                .padding([3, 1])
                .on_press(AppMsg::SelectSession(sid))
                .style(theme::transparent_button(p))
                .into()
        } else {
            container(row_content)
                .height(Length::Fixed(32.0))
                .align_y(Alignment::Center)
                .into()
        };
        file_list = file_list.push(row_el);
    }
    if files.is_empty() {
        file_list = file_list
            .push(container(text("No file changes yet").size(13.0).color(p.muted)).padding([7, 1]));
    }
    let files_card = container(
        column![
            text("Files changed")
                .size(18.0)
                .color(p.ink)
                .font(heading_font(iced::font::Weight::Bold)),
            text(format!("Scope: {scope}"))
                .size(13.0)
                .color(p.muted)
                .wrapping(Wrapping::None),
            file_list,
        ]
        .spacing(9)
        .width(Length::Fill),
    )
    .padding(15)
    .width(Length::FillPortion(1))
    .style(move |_| card_style(p));

    let mut action_list = column![].spacing(0).width(Length::Fill);
    let mut tools_seen = 0usize;
    let mut action_rows = 0usize;
    for message in state.messages.iter().rev() {
        for part in message.parts.iter().rev() {
            if let homecode_core::ir::Part::Tool {
                tool,
                state: tool_state,
                ..
            } = part
            {
                if tools_seen >= 6 {
                    break;
                }
                tools_seen += 1;
                action_rows += 1;
                let time = tool_state
                    .time_start
                    .map(|ms| {
                        chrono::Local
                            .timestamp_millis_opt(ms)
                            .single()
                            .map(|dt| dt.format("%H:%M:%S").to_string())
                            .unwrap_or_else(|| "—".to_string())
                    })
                    .unwrap_or_else(|| "—".to_string());
                let input = tool_state
                    .input
                    .get("filePath")
                    .or_else(|| tool_state.input.get("path"))
                    .or_else(|| tool_state.input.get("command"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                action_list = action_list.push(
                    container(
                        row![
                            text(time).size(12.0).color(p.muted).font(mono_font()),
                            container(icons::icon("tool", Color::WHITE, 13.0))
                                .width(23)
                                .height(23)
                                .align_x(Alignment::Center)
                                .align_y(Alignment::Center)
                                .style(move |_| theme::surface(
                                    p.button_bg,
                                    Color::TRANSPARENT,
                                    6.0
                                )),
                            text(tool.clone())
                                .size(12.0)
                                .color(p.ink)
                                .font(mono_font())
                                .width(Length::Fixed(60.0))
                                .wrapping(Wrapping::None),
                            text(input)
                                .size(12.0)
                                .color(p.muted)
                                .font(mono_font())
                                .width(Length::Fill)
                                .wrapping(Wrapping::None),
                        ]
                        .spacing(7)
                        .align_y(Alignment::Center)
                        .width(Length::Fill),
                    )
                    .height(Length::Fixed(37.0))
                    .width(Length::Fill)
                    .align_y(Alignment::Center),
                );
            }
        }
        if tools_seen >= 6 {
            break;
        }
    }
    if action_rows == 0 {
        action_list = action_list.push(
            container(text("No recent tool activity").size(13.0).color(p.muted)).padding([7, 1]),
        );
    }
    let actions_card = container(
        column![
            text("Recent actions")
                .size(18.0)
                .color(p.ink)
                .font(heading_font(iced::font::Weight::Bold)),
            action_list,
        ]
        .spacing(9)
        .width(Length::Fill),
    )
    .padding(15)
    .width(Length::FillPortion(1))
    .style(move |_| card_style(p));

    let lower = row![files_card, actions_card]
        .spacing(14)
        .align_y(Alignment::Start)
        .width(Length::Fill);

    let content = column![heading, resume, activity_section, projects_section, lower]
        .spacing(18)
        .padding(Padding {
            top: 22.0,
            right: 22.0,
            bottom: 28.0,
            left: 22.0,
        })
        .width(Length::Fill);

    let _ = width;
    scrollable(
        container(content)
            .width(Length::Fill)
            .height(Length::Shrink),
    )
    .height(Length::Fill)
    .width(Length::Fill)
    .style(theme::thin_scrollable(p))
    .into()
}

pub(crate) fn status_panel<'a>(state: &'a GuiState, width: f32) -> Element<'a, AppMsg> {
    let p = state.palette();
    let usage = state.context_usage();
    let project_name = state
        .engine
        .as_ref()
        .and_then(|e| e.project.name.clone())
        .unwrap_or_else(|| "HomeCode".to_string());
    let active = state.active_session();
    let task = active
        .map(|s| s.title.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "New task".to_string());
    let created = active
        .map(|s| crate::app::format_ts_long(s.time_created))
        .unwrap_or_else(|| "—".to_string());
    let status = if state.is_sending() {
        "Running"
    } else if active.is_some() {
        "Idle"
    } else {
        "Ready"
    };
    let branch = state.branch.clone().unwrap_or_else(|| "—".to_string());
    let (hg, hm) = state
        .engine
        .as_ref()
        .map(|e| {
            (
                e.companions.homegrep.is_available(),
                e.companions.homemem.is_available(),
            )
        })
        .unwrap_or((false, false));

    let item = |label: &'a str, strong: String, small: String, p: Palette| -> Element<'a, AppMsg> {
        container(
            row![
                container(text(label).size(14.0).color(p.muted)).width(92),
                column![
                    text(strong)
                        .size(15.0)
                        .color(p.ink)
                        .font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..Font::DEFAULT
                        })
                        .width(Length::Fill)
                        .wrapping(Wrapping::None),
                    text(small).size(12.5).color(p.muted),
                ]
                .spacing(4)
                .width(Length::Fill),
            ]
            .spacing(9)
            .align_y(Alignment::Start)
            .width(Length::Fill),
        )
        .padding([13, 1])
        .width(Length::Fill)
        .into()
    };

    let files = if state.active_session_id.is_some() {
        state.file_changes()
    } else {
        collect_file_changes(active, &[])
    };
    let mut file_list = column![].spacing(0).width(Length::Fill);
    for file in files.iter().take(10) {
        file_list = file_list.push(
            container(
                row![
                    text(file.status.clone())
                        .size(13.0)
                        .color(p.blue)
                        .width(Length::Fixed(13.0)),
                    text(file.path.clone())
                        .size(12.5)
                        .font(mono_font())
                        .color(p.muted)
                        .width(Length::Fill)
                        .wrapping(Wrapping::None),
                    text(format!("+{} −{}", file.additions, file.deletions))
                        .size(12.0)
                        .font(mono_font())
                        .color(p.muted),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .height(Length::Fixed(29.0))
            .align_y(Alignment::Center),
        );
    }

    let content = column![
        container(
            row![
                text("Workspace status")
                    .size(18.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::Bold)),
                horizontal_space(),
                icons::icon("agent", p.muted, 17.0),
            ]
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 12.0,
            left: 0.0,
        }),
        item(
            "Project",
            project_name,
            state.options.workspace_dir.display().to_string(),
            p
        ),
        item("Task", task, format!("Created {created}"), p),
        item(
            "Status",
            status.to_string(),
            format!("{} active run(s)", state.active_runs.len()),
            p
        ),
        item(
            "Branch",
            branch,
            state
                .engine
                .as_ref()
                .and_then(|e| e.project.vcs.clone())
                .unwrap_or_else(|| "vcs".to_string()),
            p
        ),
        item(
            "Model",
            usage.model_label.clone(),
            usage.provider_label.clone(),
            p
        ),
        item(
            "Agent",
            state.selected_agent.clone(),
            format!("{} available", state.available_agents.len()),
            p
        ),
        item(
            "Companions",
            format!("{} / 2", usize::from(hg) + usize::from(hm)),
            if hg && hm {
                "HomeGrep + HomeMem".to_string()
            } else if hg {
                "HomeGrep active".to_string()
            } else if hm {
                "HomeMem active".to_string()
            } else {
                "Built-in exact grep".to_string()
            },
            p
        ),
        item(
            "Sessions",
            state.sessions.len().to_string(),
            format!("{} total tokens", format_number(usage.tokens)),
            p
        ),
        item(
            "Context",
            format!("{:.0}%", usage.percent),
            format!(
                "{} / {} max",
                format_number(usage.tokens),
                format_number(usage.limit)
            ),
            p
        ),
        vertical_space().height(17),
        row![
            text("Files changed")
                .size(17.0)
                .color(p.ink)
                .font(heading_font(iced::font::Weight::Bold)),
            horizontal_space(),
            text(files.len().to_string()).size(12.0).color(p.muted),
        ]
        .align_y(Alignment::Center),
        vertical_space().height(7),
        file_list,
    ]
    .spacing(0)
    .padding(Padding {
        top: 22.0,
        right: 18.0,
        bottom: 22.0,
        left: 18.0,
    })
    .width(Length::Fill);

    container(
        scrollable(
            container(content)
                .width(Length::Fill)
                .height(Length::Shrink),
        )
        .height(Length::Fill)
        .width(Length::Fill)
        .style(theme::thin_scrollable(p)),
    )
    .width(Length::Fixed(width))
    .height(Length::Fill)
    .into()
}
