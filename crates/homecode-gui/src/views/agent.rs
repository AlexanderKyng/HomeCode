use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, progress_bar, row, scrollable, text};
use iced::{Alignment, Border, Color, Element, Font, Length, Padding};

use crate::app::{
    AppMsg, ConversationTab, GuiState, SettingsTab, format_number, format_token_metric,
    format_ts_long, heading_font, mono_font,
};
use crate::icons;
use crate::theme::{self, Palette};
use crate::views::components;
use crate::views::vcenter;
use crate::views::{horizontal_space, vertical_space};

pub(crate) fn view<'a>(state: &'a GuiState) -> Element<'a, AppMsg> {
    let p = state.palette();
    let main_width = crate::views::main_content_width(state, crate::app::Screen::Agent);
    let padding_lr = if state.window_width <= 1120.0 {
        20.0
    } else if state.window_width <= 1450.0 {
        24.0
    } else {
        30.0
    };

    let title = state.active_title();
    let heading = container(
        text(title)
            .size((state.window_width * 0.0225).clamp(25.0, 36.0))
            .font(heading_font(iced::font::Weight::Black))
            .color(p.ink)
            .wrapping(Wrapping::None),
    )
    .height(Length::Fixed(47.0))
    .width(Length::Fill)
    .align_y(Alignment::Center);

    let conversation = match state.conversation_tab {
        ConversationTab::Messages => messages_panel(state, p, main_width),
        ConversationTab::Edits => edits_panel(state, p),
    };

    let toolbar = toolbar(state, p);
    let body = column![heading, toolbar, conversation]
        .spacing(0)
        .width(Length::Fill)
        .height(Length::Fill);

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: 22.0,
            right: padding_lr,
            bottom: 0.0,
            left: padding_lr,
        })
        .into()
}

fn toolbar<'a>(state: &'a GuiState, p: Palette) -> Element<'a, AppMsg> {
    let usage = state.context_usage();
    let metrics = row![
        column![
            text(format_token_metric(usage.tokens))
                .size(16.0)
                .color(p.ink)
                .font(Font {
                    family: iced::font::Family::Monospace,
                    weight: iced::font::Weight::Bold,
                    ..Font::DEFAULT
                }),
            text("Tokens").size(12.5).color(p.muted),
        ]
        .spacing(2)
        .align_x(Alignment::Center)
        .width(Length::Fixed(66.0)),
        column![
            text(state.elapsed_label())
                .size(16.0)
                .color(p.ink)
                .font(Font {
                    family: iced::font::Family::Monospace,
                    weight: iced::font::Weight::Bold,
                    ..Font::DEFAULT
                }),
            text("Elapsed").size(12.5).color(p.muted),
        ]
        .spacing(2)
        .align_x(Alignment::Center)
        .width(Length::Fixed(66.0)),
    ]
    .spacing(18)
    .align_y(Alignment::Center);

    let tabs = row![
        button(vcenter(
            row![
                icons::icon(
                    "message",
                    if state.conversation_tab == ConversationTab::Messages {
                        p.accent_ink
                    } else {
                        p.muted
                    },
                    16.0,
                ),
                text("Messages")
                    .size(15.0)
                    .color(if state.conversation_tab == ConversationTab::Messages {
                        p.accent_ink
                    } else {
                        p.muted
                    })
                    .font(Font {
                        weight: if state.conversation_tab == ConversationTab::Messages {
                            iced::font::Weight::Semibold
                        } else {
                            iced::font::Weight::Normal
                        },
                        ..Font::DEFAULT
                    }),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ))
        .height(40)
        .padding([0, 16])
        .on_press(AppMsg::SwitchConversationTab(ConversationTab::Messages))
        .style(theme::pill_button(
            p,
            state.conversation_tab == ConversationTab::Messages,
        )),
        button(vcenter(
            row![
                icons::icon(
                    "tasks",
                    if state.conversation_tab == ConversationTab::Edits {
                        p.accent_ink
                    } else {
                        p.muted
                    },
                    16.0,
                ),
                text("Edits")
                    .size(15.0)
                    .color(if state.conversation_tab == ConversationTab::Edits {
                        p.accent_ink
                    } else {
                        p.muted
                    })
                    .font(Font {
                        weight: if state.conversation_tab == ConversationTab::Edits {
                            iced::font::Weight::Semibold
                        } else {
                            iced::font::Weight::Normal
                        },
                        ..Font::DEFAULT
                    }),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ))
        .height(40)
        .padding([0, 16])
        .on_press(AppMsg::SwitchConversationTab(ConversationTab::Edits))
        .style(theme::pill_button(
            p,
            state.conversation_tab == ConversationTab::Edits,
        )),
    ]
    .spacing(7)
    .align_y(Alignment::Center);

    column![
        container(
            row![tabs, metrics]
                .align_y(Alignment::Center)
                .width(Length::Fill),
        )
        .height(Length::Fixed(52.0))
        .width(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 9.0,
            left: 0.0,
        })
        .align_y(Alignment::Center),
        container(text("").size(1))
            .width(Length::Fill)
            .height(1)
            .style(move |_| theme::plain_bg(p.border)),
    ]
    .spacing(0)
    .width(Length::Fill)
    .into()
}

fn messages_panel<'a>(state: &'a GuiState, p: Palette, main_width: f32) -> Element<'a, AppMsg> {
    let max_bubble = (main_width * 0.38).clamp(280.0, 600.0);
    let mut feed = column![].spacing(0).width(Length::Fill).padding(Padding {
        top: 73.0,
        right: 0.0,
        bottom: 85.0,
        left: 0.0,
    });
    for message in &state.messages {
        feed = feed.push(components::message_view(state, message, p, max_bubble));
    }

    let thumb_visible = state
        .scrollbar_visible_until
        .is_some_and(|until| until > std::time::Instant::now());
    let scroll = scrollable(container(feed).width(Length::Fill).height(Length::Shrink))
        .id(state.feed_scroll_id.clone())
        .on_scroll(|viewport| AppMsg::FeedScrolled(viewport.relative_offset().y))
        .height(Length::Fill)
        .width(Length::Fill)
        .style(theme::scrollable_style(p, thumb_visible));

    let composer_width = (main_width - 60.0).clamp(240.0, 845.0);
    let mut bottom = column![]
        .spacing(10)
        .align_x(Alignment::Center)
        .width(Length::Fill);

    if let Some(permission) = state
        .pending_permissions
        .iter()
        .find(|perm| state.active_session_id.as_deref() == Some(perm.session_id.as_str()))
    {
        bottom = bottom.push(components::permission_dock(
            state,
            permission,
            composer_width,
        ));
    }
    if let Some(question) = state
        .pending_questions
        .iter()
        .find(|q| state.active_session_id.as_deref() == Some(q.session_id.as_str()))
    {
        bottom = bottom.push(components::question_dock(state, question, composer_width));
    }
    if state.error_banner.is_some() {
        bottom = bottom.push(components::error_banner(state, p, composer_width));
    }
    bottom = bottom.push(components::agent_composer(state, composer_width));

    let bottom_layer = container(bottom)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::End)
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 13.0,
            left: 0.0,
        });

    let mut layers: Vec<Element<'a, AppMsg>> = vec![
        container(scroll)
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
        bottom_layer.into(),
    ];

    if !state.follow_bottom && !state.messages.is_empty() {
        let jump = button(vcenter(
            row![
                icons::icon("chevron-down", Color::WHITE, 16.0),
                text("Jump to latest")
                    .size(13.0)
                    .color(Color::WHITE)
                    .font(Font {
                        weight: iced::font::Weight::Medium,
                        ..Font::DEFAULT
                    }),
            ]
            .spacing(7)
            .align_y(Alignment::Center),
        ))
        .height(38)
        .padding([0, 15])
        .on_press(AppMsg::JumpToLatest)
        .style(move |_, status| {
            let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(
                    if hovered {
                        Color::from_rgb8(0x29, 0x29, 0x29)
                    } else {
                        Color::from_rgb8(0x11, 0x11, 0x11)
                    }
                    .into(),
                ),
                text_color: Color::WHITE,
                border: Border {
                    radius: 18.0.into(),
                    ..Default::default()
                },
                snap: false,
                shadow: iced::Shadow {
                    color: Color::from_rgba(0.0, 0.0, 0.0, 0.18),
                    offset: iced::Vector::new(0.0, 5.0),
                    blur_radius: 16.0,
                },
            }
        });
        layers.push(
            container(jump)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::End)
                .padding(Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: 83.0,
                    left: 0.0,
                })
                .into(),
        );
    }

    let mut stack = iced::widget::Stack::new();
    for layer in layers {
        stack = stack.push(layer);
    }
    stack.height(Length::Fill).width(Length::Fill).into()
}

fn edits_panel<'a>(state: &'a GuiState, p: Palette) -> Element<'a, AppMsg> {
    let files = state.file_changes();
    let mut list = column![].spacing(0).width(Length::Fill);

    for file in files {
        let path = file.path.clone();
        let show_diff = file.patch.is_some() && !state.collapsed_diffs.contains(&file.path);
        let status_color = match file.status.as_str() {
            "A" => p.green,
            "D" => p.red,
            _ => p.blue,
        };
        let row_button = button(
            row![
                text(file.status.clone())
                    .size(14.0)
                    .color(status_color)
                    .font(Font {
                        weight: iced::font::Weight::Semibold,
                        ..Font::DEFAULT
                    })
                    .width(Length::Fixed(18.0)),
                text(file.path.clone())
                    .size(14.0)
                    .font(mono_font())
                    .color(p.muted)
                    .width(Length::Fill)
                    .wrapping(Wrapping::None),
                text(format!("+{} −{}", file.additions, file.deletions))
                    .size(12.0)
                    .font(mono_font())
                    .color(p.muted),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .padding([0, 2])
        .on_press_maybe(
            file.patch
                .as_ref()
                .is_some()
                .then_some(AppMsg::ToggleEditDiff(path)),
        )
        .style(theme::transparent_button(p));

        let mut item = column![
            container(row_button)
                .width(Length::Fill)
                .height(Length::Fixed(42.0))
                .align_y(Alignment::Center)
                .padding(0),
            container(text("").size(1))
                .width(Length::Fill)
                .height(1)
                .style(move |_| theme::plain_bg(p.border)),
        ]
        .spacing(0)
        .width(Length::Fill);

        if show_diff && let Some(patch) = &file.patch {
            item = item.push(
                container(components::render_unified_diff(patch, p, 300))
                    .padding([8, 0])
                    .width(Length::Fill),
            );
        }
        list = list.push(item);
    }

    let mut feed = column![
        text("Files changed")
            .size(18.0)
            .color(p.ink)
            .font(heading_font(iced::font::Weight::Bold)),
        text(format!(
            "{} files changed in this task",
            state.file_changes().len()
        ))
        .size(14.0)
        .color(p.muted),
        vertical_space().height(10),
        list,
    ]
    .spacing(0)
    .padding(Padding {
        top: 18.0,
        right: 12.0,
        bottom: 85.0,
        left: 12.0,
    })
    .width(Length::Fill);

    if state.file_changes().is_empty() {
        feed = feed.push(
            container(
                text("No files changed in this task yet.")
                    .size(14.5)
                    .color(p.muted),
            )
            .padding([18, 2]),
        );
    }

    scrollable(container(feed).width(Length::Fill).height(Length::Shrink))
        .height(Length::Fill)
        .width(Length::Fill)
        .style(theme::thin_scrollable(p))
        .into()
}

pub(crate) fn task_context<'a>(state: &'a GuiState, width: f32) -> Element<'a, AppMsg> {
    let p = state.palette();
    let active = state.active_session();
    let usage = state.context_usage();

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

    let busy = state.is_sending()
        || matches!(
            state.session_status,
            homecode_core::ir::SessionStatus::Busy | homecode_core::ir::SessionStatus::Retry { .. }
        );
    let status_label = if busy {
        if matches!(
            state.session_status,
            homecode_core::ir::SessionStatus::Retry { .. }
        ) {
            "Retrying"
        } else {
            "Running"
        }
    } else if state
        .messages
        .iter()
        .rev()
        .any(|m| m.role == homecode_core::ir::MessageRole::Assistant)
    {
        "Idle"
    } else {
        "New"
    };

    let created = active
        .map(|s| format_ts_long(s.time_created))
        .unwrap_or_else(|| "—".to_string());
    let task_title = state.active_title();
    let branch = state
        .branch
        .clone()
        .or_else(|| state.engine.as_ref().and_then(|e| e.project.vcs.clone()))
        .unwrap_or_else(|| "—".to_string());
    let working_dir = state.options.workspace_dir.display().to_string();

    let status_row: Element<'a, AppMsg> = row![
        if busy {
            Element::from(components::status_dot(p.green, 11.0))
        } else {
            Element::from(horizontal_space().width(0))
        },
        text(status_label.to_string())
            .size(14.0)
            .color(p.ink)
            .font(Font {
                weight: iced::font::Weight::Medium,
                ..Font::DEFAULT
            }),
    ]
    .spacing(9)
    .align_y(Alignment::Center)
    .into();

    let metadata = column![
        components::meta_row("Project", project_name, p, false),
        components::meta_row("Task", task_title, p, false),
        components::meta_row("Created", created, p, false),
        meta_custom("Status", status_row, p),
        components::meta_row("Branch", branch, p, true),
        components::meta_row("Working Dir", working_dir, p, true),
    ]
    .spacing(13)
    .padding(Padding {
        top: 0.0,
        right: 10.0,
        bottom: 0.0,
        left: 18.0,
    })
    .width(Length::Fill);

    let model_label = if usage.model_label.is_empty() {
        if state.selected_model == "default" {
            "Default model".to_string()
        } else {
            state.selected_model.clone()
        }
    } else {
        usage.model_label.clone()
    };
    let provider_label = if usage.provider_label.is_empty() {
        "Configured provider".to_string()
    } else {
        usage.provider_label.clone()
    };

    let model_section = container(
        column![
            row![
                text("Model & Provider")
                    .size(18.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::Bold)),
                horizontal_space(),
                button(text("Change").size(15.0).color(p.ink))
                    .padding([6, 14])
                    .on_press(AppMsg::OpenSettings(SettingsTab::Providers))
                    .style(move |_, status| {
                        let hovered =
                            matches!(status, button::Status::Hovered | button::Status::Pressed);
                        button::Style {
                            background: Some(if hovered { p.nav_hover } else { p.canvas }.into()),
                            text_color: p.ink,
                            border: Border {
                                radius: 9.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }
                    }),
            ]
            .align_y(Alignment::Center),
            row![
                container(
                    container(text("").size(1))
                        .width(Length::Fixed(6.0))
                        .height(Length::Fixed(6.0))
                        .align_x(Alignment::Center)
                        .align_y(Alignment::Center)
                        .style(move |_| container::Style {
                            background: Some(p.ink.into()),
                            border: Border {
                                radius: 999.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }),
                )
                .width(Length::Fixed(15.0))
                .height(Length::Fixed(15.0))
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(move |_| container::Style {
                    border: Border {
                        color: p.ink,
                        width: 1.8,
                        radius: 999.0.into(),
                    },
                    ..Default::default()
                }),
                text(model_label)
                    .size(20.0)
                    .color(p.ink)
                    .font(Font {
                        weight: iced::font::Weight::Bold,
                        ..Font::DEFAULT
                    })
                    .wrapping(Wrapping::None)
                    .width(Length::Fill),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            container(text(provider_label).size(16.0).color(p.muted)).padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: 19.0,
            }),
        ]
        .spacing(10)
        .width(Length::Fill),
    )
    .padding(Padding {
        top: 0.0,
        right: 19.0,
        bottom: 0.0,
        left: 19.0,
    })
    .width(Length::Fill);

    let done_count = state
        .todos
        .iter()
        .filter(|t| t.status == homecode_core::ir::TodoStatus::Completed)
        .count();
    let mut todos = column![].spacing(9).width(Length::Fill);
    for todo in &state.todos {
        let (icon, color, weight) = match todo.status {
            homecode_core::ir::TodoStatus::Completed => (
                icons::icon("check", p.green, 13.0),
                p.muted,
                iced::font::Weight::Normal,
            ),
            homecode_core::ir::TodoStatus::InProgress => (
                container(text("").size(1))
                    .width(13)
                    .height(13)
                    .style(move |_| container::Style {
                        background: Some(p.blue.into()),
                        border: Border {
                            radius: 999.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    })
                    .into(),
                p.ink,
                iced::font::Weight::Semibold,
            ),
            homecode_core::ir::TodoStatus::Cancelled => (
                icons::icon("close", p.red, 12.0),
                p.muted,
                iced::font::Weight::Normal,
            ),
            homecode_core::ir::TodoStatus::Pending => (
                container(text("").size(1))
                    .width(14)
                    .height(14)
                    .style(move |_| container::Style {
                        border: Border {
                            color: p.border,
                            width: 1.5,
                            radius: 999.0.into(),
                        },
                        ..Default::default()
                    })
                    .into(),
                p.muted,
                iced::font::Weight::Normal,
            ),
        };
        todos = todos.push(
            row![
                container(icon)
                    .width(14)
                    .height(15)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
                text(todo.content.clone())
                    .size(13.0)
                    .color(color)
                    .font(Font {
                        weight,
                        ..Font::DEFAULT
                    })
                    .width(Length::Fill)
                    .wrapping(Wrapping::WordOrGlyph),
            ]
            .spacing(11)
            .align_y(Alignment::Center),
        );
    }
    let todo_section = container(
        column![
            row![
                text("Run TODO")
                    .size(18.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::Bold)),
                horizontal_space(),
                text(format!("{} / {}", done_count, state.todos.len()))
                    .size(15.0)
                    .color(p.blue)
                    .font(Font {
                        weight: iced::font::Weight::Semibold,
                        ..Font::DEFAULT
                    }),
            ]
            .align_y(Alignment::Center),
            todos,
        ]
        .spacing(13)
        .width(Length::Fill),
    )
    .padding(Padding {
        top: 0.0,
        right: 19.0,
        bottom: 0.0,
        left: 19.0,
    });

    let files = state.file_changes();
    let modified = files.iter().filter(|f| f.status == "M").count();
    let created_count = files.iter().filter(|f| f.status == "A").count();
    let deleted = files.iter().filter(|f| f.status == "D").count();
    let mut file_rows = column![].spacing(0).width(Length::Fill);
    for file in &files {
        let status_color = match file.status.as_str() {
            "A" => p.green,
            "D" => p.red,
            _ => p.blue,
        };
        file_rows = file_rows.push(
            container(
                row![
                    text(file.status.clone())
                        .size(13.5)
                        .color(status_color)
                        .font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..Font::DEFAULT
                        })
                        .width(Length::Fixed(13.0)),
                    text(file.path.clone())
                        .size(13.5)
                        .font(mono_font())
                        .color(p.muted)
                        .width(Length::Fill)
                        .wrapping(Wrapping::None),
                    text(format!("+{} −{}", file.additions, file.deletions))
                        .size(11.5)
                        .font(mono_font())
                        .color(p.muted),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .height(Length::Fixed(34.0))
            .align_y(Alignment::Center),
        );
    }
    let files_section = container(
        column![
            row![
                text("Files changed")
                    .size(18.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::Bold)),
                horizontal_space(),
                text(files.len().to_string()).size(14.0).color(p.muted),
            ]
            .align_y(Alignment::Center),
            row![
                text(format!("{modified} modified"))
                    .size(12.0)
                    .color(p.muted),
                text(format!("{created_count} created"))
                    .size(12.0)
                    .color(p.muted),
                text(format!("{deleted} deleted")).size(14.5).color(p.muted),
            ]
            .spacing(12),
            file_rows,
        ]
        .spacing(13)
        .width(Length::Fill),
    )
    .padding(Padding {
        top: 0.0,
        right: 19.0,
        bottom: 0.0,
        left: 19.0,
    });

    let percent_label = format!("{:.0}%", usage.percent);
    let usage_section = container(
        column![
            row![
                text("Context Usage")
                    .size(18.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::Bold)),
                horizontal_space(),
                text(percent_label).size(13.0).color(p.ink).font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..Font::DEFAULT
                }),
            ]
            .align_y(Alignment::Center),
            progress_bar(0.0..=100.0, usage.percent)
                .girth(10)
                .style(theme::progress_bar_style(p)),
            row![
                text(format!("{} tokens", format_number(usage.tokens)))
                    .size(14.5)
                    .color(p.muted),
                horizontal_space(),
                text(format!("{} max", format_number(usage.limit)))
                    .size(14.5)
                    .color(p.muted),
            ]
            .width(Length::Fill),
        ]
        .spacing(12)
        .width(Length::Fill),
    )
    .padding(18)
    .width(Length::Fill);

    let content = column![
        row![
            text("Task Context")
                .size(22.0)
                .color(p.ink)
                .font(heading_font(iced::font::Weight::ExtraBold)),
            horizontal_space(),
            button(icons::button_icon("chevron-right", p.muted, 17.0))
                .width(29)
                .height(29)
                .padding(0)
                .on_press(AppMsg::ToggleRightPanel)
                .style(theme::small_icon_button(p)),
        ]
        .align_y(Alignment::Center),
        vertical_space().height(31),
        metadata,
        vertical_space().height(49),
        model_section,
        vertical_space().height(49),
        todo_section,
        vertical_space().height(49),
        files_section,
        vertical_space().height(30),
        container(text("").size(1))
            .width(Length::Fill)
            .height(1)
            .style(move |_| theme::plain_bg(p.border)),
        usage_section,
    ]
    .spacing(0)
    .width(Length::Fill)
    .padding(Padding {
        top: 27.0,
        right: 18.0,
        bottom: 25.0,
        left: 10.0,
    });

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
    .padding(Padding {
        top: 10.0,
        right: 4.0,
        bottom: 14.0,
        left: 0.0,
    })
    .into()
}

fn meta_custom<'a>(label: &'a str, value: Element<'a, AppMsg>, p: Palette) -> Element<'a, AppMsg> {
    row![
        container(text(label).size(15.5).color(p.muted)).width(98),
        value,
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .into()
}

#[allow(dead_code)]
fn _keep_imports() {
    let _ = format_ts_long(0);
    let _ = theme::plain_bg(Color::WHITE);
}
