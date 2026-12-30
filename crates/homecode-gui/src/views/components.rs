use iced::font::Weight;
use iced::keyboard;
use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, pick_list, row, text, text_editor, text_input};
use iced::{Alignment, Border, Color, Element, Font, Length, Padding};

use crate::app::{AppMsg, GuiState, PendingPermission, PendingQuestion, QuestionView, mono_font};
use crate::icons;
use crate::markdown;
use crate::theme::{self, Palette};
use crate::views::vstart;
use crate::views::{horizontal_space, vertical_space};

pub(crate) fn status_dot(color: Color, size: f32) -> Element<'static, AppMsg> {
    container(text("").size(1))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_| container::Style {
            background: Some(color.into()),
            border: Border {
                radius: (size / 2.0).into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

pub(crate) fn meta_row<'a>(
    label: &'a str,
    value: String,
    p: Palette,
    mono: bool,
) -> Element<'a, AppMsg> {
    let value_text = text(value.clone())
        .size(if mono { 15.0 } else { 16.5 })
        .color(p.ink)
        .font(if mono {
            mono_font()
        } else {
            Font {
                weight: Weight::Semibold,
                ..Font::DEFAULT
            }
        })
        .width(Length::Fill);
    row![
        container(text(label).size(15.5).color(p.muted)).width(98),
        value_text,
    ]
    .spacing(10)
    .align_y(Alignment::Start)
    .width(Length::Fill)
    .into()
}

pub(crate) fn question_dock<'a>(
    state: &'a GuiState,
    question: &'a PendingQuestion,
    width: f32,
) -> Element<'a, AppMsg> {
    let p = state.palette();
    let defs = question.parsed();
    let total = defs.len().max(1);
    let tab = question.current_tab().min(total - 1);
    let def = defs.get(tab).cloned().unwrap_or(QuestionView {
        question: "Input requested by agent".to_string(),
        header: String::new(),
        context: String::new(),
        options: Vec::new(),
        multiple: false,
        allow_custom: true,
    });
    let request_id = question.id.clone();
    let current_answers = question.answer_for(tab).to_vec();
    let custom_on = question.custom_enabled(tab);
    let custom_value = question.custom_value(tab).to_string();

    let header = row![
        icons::icon("question", p.blue, 18.0),
        column![
            if def.header.is_empty() {
                text("Question").size(13.0).color(p.blue).font(Font {
                    weight: Weight::Semibold,
                    ..Font::DEFAULT
                })
            } else {
                text(def.header.clone())
                    .size(12.0)
                    .color(p.blue)
                    .font(Font {
                        weight: Weight::Semibold,
                        ..Font::DEFAULT
                    })
            },
            text(format!("Question {} of {}", tab + 1, total))
                .size(12.5)
                .color(p.muted),
        ]
        .spacing(1)
        .width(Length::Fill),
        button(icons::button_icon("close", p.muted, 16.0))
            .width(28)
            .height(28)
            .padding(0)
            .on_press(AppMsg::QuestionReject {
                request_id: request_id.clone(),
            })
            .style(theme::small_icon_button(p)),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let mut content = column![header, text(def.question.clone()).size(16.5).color(p.ink)]
        .spacing(8)
        .width(Length::Fill);
    if !def.context.is_empty() {
        content = content.push(text(def.context.clone()).size(14.0).color(p.muted));
    }

    let mut options = column![].spacing(6).width(Length::Fill);
    for option in &def.options {
        let picked = current_answers.iter().any(|item| item == &option.label);
        let option_label = option.label.clone();
        let index = tab;
        let rid = request_id.clone();
        let mark: Element<'_, AppMsg> = if def.multiple {
            container(if picked {
                icons::icon("check", p.accent_ink, 12.0)
            } else {
                Element::from(horizontal_space().width(0))
            })
            .width(16)
            .height(16)
            .align_y(Alignment::Center)
            .align_x(Alignment::Center)
            .style(move |_| container::Style {
                background: Some(if picked { p.blue } else { p.canvas }.into()),
                border: Border {
                    color: if picked { p.blue } else { p.border },
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            })
            .into()
        } else if picked {
            icons::icon("dot", p.blue, 16.0)
        } else {
            icons::icon("circle", p.muted, 16.0)
        };
        let label_col = column![
            row![
                text(option.label.clone())
                    .size(14.5)
                    .color(if picked { p.accent_ink } else { p.ink })
                    .font(Font {
                        weight: Weight::Medium,
                        ..Font::DEFAULT
                    }),
                if option.recommended {
                    Element::from(
                        container(text("Recommended").size(11.0).color(if picked {
                            p.accent
                        } else {
                            p.accent_ink
                        }))
                        .padding([2, 6])
                        .style(move |_| {
                            theme::surface(
                                if picked { p.accent_ink } else { p.accent },
                                Color::TRANSPARENT,
                                999.0,
                            )
                        }),
                    )
                } else {
                    Element::from(horizontal_space().width(0))
                },
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            if option.description.is_empty() {
                Element::from(horizontal_space().width(0))
            } else {
                text(option.description.clone())
                    .size(11.5)
                    .color(p.muted)
                    .into()
            },
        ]
        .spacing(2)
        .width(Length::Fill);
        let option_button = button(
            row![mark, label_col]
                .spacing(10)
                .align_y(Alignment::Start)
                .width(Length::Fill),
        )
        .width(Length::Fill)
        .padding([9, 11])
        .on_press(AppMsg::QuestionSelectOption {
            request_id: rid,
            question_index: index,
            label: option_label,
        })
        .style(move |_, status| {
            let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(
                    if picked {
                        p.soft
                    } else if hovered {
                        p.nav_hover
                    } else {
                        p.canvas
                    }
                    .into(),
                ),
                text_color: p.ink,
                border: Border {
                    color: if picked { p.blue } else { p.border },
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..Default::default()
            }
        });
        options = options.push(option_button);
    }

    if def.allow_custom {
        let rid_toggle = request_id.clone();
        let custom_label = row![
            if def.multiple {
                container(if custom_on {
                    icons::icon("check", p.accent_ink, 12.0)
                } else {
                    Element::from(horizontal_space().width(0))
                })
                .width(16)
                .height(16)
                .align_y(Alignment::Center)
                .align_x(Alignment::Center)
                .style(move |_| container::Style {
                    background: Some(if custom_on { p.blue } else { p.canvas }.into()),
                    border: Border {
                        color: if custom_on { p.blue } else { p.border },
                        width: 1.0,
                        radius: 4.0.into(),
                    },
                    ..Default::default()
                })
                .into()
            } else {
                icons::icon("circle", if custom_on { p.blue } else { p.muted }, 16.0)
            },
            text("Type your own answer")
                .size(14.5)
                .color(p.ink)
                .font(Font {
                    weight: Weight::Medium,
                    ..Font::DEFAULT
                }),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let custom_button = button(custom_label)
            .width(Length::Fill)
            .padding([9, 11])
            .on_press(AppMsg::QuestionCustomToggled {
                request_id: rid_toggle,
                question_index: tab,
            })
            .style(move |_, status| {
                let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
                button::Style {
                    background: Some(
                        if custom_on {
                            p.soft
                        } else if hovered {
                            p.nav_hover
                        } else {
                            p.canvas
                        }
                        .into(),
                    ),
                    text_color: p.ink,
                    border: Border {
                        color: if custom_on { p.blue } else { p.border },
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                    ..Default::default()
                }
            });
        options = options.push(custom_button);
        if custom_on {
            let rid = request_id.clone();
            options = options.push(
                text_input("Type your own answer...", &custom_value)
                    .on_input(move |value| AppMsg::QuestionCustomChanged {
                        request_id: rid.clone(),
                        question_index: tab,
                        value,
                    })
                    .padding([8, 10])
                    .size(14.0)
                    .width(Length::Fill)
                    .style(theme::field_input(p)),
            );
        }
    }
    content = content.push(options);

    let answered = question.answered(tab);
    let last = tab + 1 >= total;
    let footer: Element<'a, AppMsg> = if last {
        let rid = request_id.clone();
        row![
            button(text("Dismiss").size(13.5).color(p.red))
                .padding([7, 13])
                .on_press(AppMsg::QuestionReject {
                    request_id: request_id.clone(),
                })
                .style(theme::subtle_button(p)),
            horizontal_space(),
            button(text("Submit answers").size(13.5).color(p.accent_ink))
                .padding([7, 14])
                .on_press(AppMsg::QuestionSubmit { request_id: rid })
                .style(theme::primary_button(p)),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
    } else {
        let next = tab + 1;
        let rid = request_id.clone();
        row![
            button(text("Dismiss").size(13.5).color(p.red))
                .padding([7, 13])
                .on_press(AppMsg::QuestionReject {
                    request_id: request_id.clone(),
                })
                .style(theme::subtle_button(p)),
            horizontal_space(),
            button(text("Next →").size(13.5).color(p.accent_ink))
                .padding([7, 14])
                .on_press(AppMsg::QuestionTabChanged {
                    request_id: rid,
                    tab: next,
                })
                .style(theme::primary_button(p)),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
    };
    let _ = answered;
    content = content.push(vertical_space().height(2));
    content = content.push(footer);

    container(
        container(content)
            .padding(14)
            .width(Length::Fixed(width))
            .style(move |_| theme::card_shadow(p.card_bg, p.border, 14.0)),
    )
    .width(Length::Fixed(width))
    .into()
}

pub(crate) fn permission_dock<'a>(
    state: &'a GuiState,
    permission: &'a PendingPermission,
    width: f32,
) -> Element<'a, AppMsg> {
    let p = state.palette();
    let mut body = column![
        row![
            icons::icon("shield", p.amber, 18.0),
            text(format!("Permission required: {}", permission.permission))
                .size(15.5)
                .color(p.ink)
                .font(Font {
                    weight: Weight::Semibold,
                    ..Font::DEFAULT
                }),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        text(permission.patterns.join(", "))
            .size(12.5)
            .color(p.muted),
    ]
    .spacing(8)
    .width(Length::Fill);

    if let Some(command) = permission.metadata.get("command").and_then(|v| v.as_str()) {
        body = body.push(
            container(
                text(format!("$ {command}"))
                    .size(13.0)
                    .font(mono_font())
                    .color(p.ink),
            )
            .padding([7, 10])
            .width(Length::Fill)
            .style(move |_| theme::surface(p.code_bg, p.border, 8.0)),
        );
    } else if let Some(diff) = permission.metadata.get("diff").and_then(|v| v.as_str())
        && !diff.trim().is_empty()
    {
        let preview: String = diff.lines().take(16).collect::<Vec<_>>().join("\n");
        body = body.push(render_unified_diff(&preview, p, 16));
    } else if let Some(reason) = permission.metadata.get("reason").and_then(|v| v.as_str()) {
        body = body.push(text(reason).size(13.5).color(p.amber));
    }

    let once_id = permission.id.clone();
    let always_id = permission.id.clone();
    let reject_id = permission.id.clone();
    body = body.push(
        row![
            button(text("Allow once").size(13.5).color(p.accent_ink))
                .padding([6, 12])
                .on_press(AppMsg::ReplyPermission {
                    request_id: once_id,
                    reply: "once",
                })
                .style(theme::primary_button(p)),
            button(text("Always allow").size(13.5))
                .padding([6, 12])
                .on_press(AppMsg::ReplyPermission {
                    request_id: always_id,
                    reply: "always",
                })
                .style(theme::subtle_button(p)),
            button(text("Reject").size(13.5).color(p.red))
                .padding([6, 12])
                .on_press(AppMsg::ReplyPermission {
                    request_id: reject_id,
                    reply: "reject",
                })
                .style(theme::action_chip(p.soft, p.red, p.red)),
        ]
        .spacing(8),
    );

    container(
        container(body)
            .padding(14)
            .width(Length::Fixed(width))
            .style(move |_| theme::card_shadow(p.card_bg, p.amber, 14.0)),
    )
    .width(Length::Fixed(width))
    .into()
}

pub(crate) fn agent_composer<'a>(state: &'a GuiState, width: f32) -> Element<'a, AppMsg> {
    let p = state.palette();
    let line_count = state.composer_content.line_count().clamp(1, 5);
    let editor_height = (line_count as f32 * 22.0 + 8.0).clamp(30.0, 120.0);
    let total_height = (editor_height + 14.0).max(62.0);
    let editor = text_editor(&state.composer_content)
        .placeholder("Message HomeCode or ask a question...")
        .on_action(AppMsg::ComposerAction)
        .key_binding(|key_press| {
            if !matches!(key_press.status, text_editor::Status::Focused { .. }) {
                return None;
            }
            if matches!(
                key_press.key.as_ref(),
                keyboard::Key::Named(keyboard::key::Named::Enter)
            ) && !key_press.modifiers.shift()
            {
                return Some(text_editor::Binding::Custom(AppMsg::SubmitPrompt));
            }
            text_editor::Binding::from_key_press(key_press)
        })
        .padding(Padding {
            top: 4.0,
            right: 0.0,
            bottom: 4.0,
            left: 0.0,
        })
        .size(16.0)
        .wrapping(Wrapping::WordOrGlyph)
        .height(Length::Fixed(editor_height))
        .style(theme::composer_editor(p));

    let sending = state.is_sending();
    let cancelling = state.is_cancelling();
    let can_send = state.can_submit_prompt();
    let action_button = if sending {
        button(icons::button_icon("stop", Color::WHITE, 18.0))
            .width(44)
            .height(44)
            .padding(0)
            .on_press_maybe((!cancelling).then_some(AppMsg::CancelRun))
            .style(theme::send_button(p))
    } else {
        button(icons::button_icon("send", Color::WHITE, 18.0))
            .width(44)
            .height(44)
            .padding(0)
            .on_press_maybe(can_send.then_some(AppMsg::SubmitPrompt))
            .style(theme::send_button(p))
    };

    container(
        row![icons::icon("spark", p.ink, 20.0), editor, action_button,]
            .spacing(13)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(width))
    .height(Length::Fixed(total_height))
    .padding(Padding {
        top: 7.0,
        right: 9.0,
        bottom: 7.0,
        left: 16.0,
    })
    .align_y(Alignment::Center)
    .style(move |_| theme::composer_surface(p))
    .into()
}

pub(crate) fn new_session_composer<'a>(state: &'a GuiState, p: Palette) -> Element<'a, AppMsg> {
    let line_count = state.composer_content.line_count().clamp(2, 6);
    let editor_height = (line_count as f32 * 22.0 + 22.0).clamp(64.0, 150.0);
    let editor = text_editor(&state.composer_content)
        .placeholder("Message HomeCode...")
        .on_action(AppMsg::ComposerAction)
        .key_binding(|key_press| {
            if !matches!(key_press.status, text_editor::Status::Focused { .. }) {
                return None;
            }
            if matches!(
                key_press.key.as_ref(),
                keyboard::Key::Named(keyboard::key::Named::Enter)
            ) && !key_press.modifiers.shift()
            {
                return Some(text_editor::Binding::Custom(AppMsg::SubmitPrompt));
            }
            text_editor::Binding::from_key_press(key_press)
        })
        .padding(Padding {
            top: 17.0,
            right: 18.0,
            bottom: 10.0,
            left: 18.0,
        })
        .size(15.5)
        .font(Font::with_name("Google Sans Flex"))
        .wrapping(Wrapping::WordOrGlyph)
        .height(Length::Fixed(editor_height))
        .style(theme::composer_editor_new(p));

    let agent_picker = pick_list(
        state.available_agents.as_slice(),
        Some(&state.selected_agent),
        AppMsg::SelectAgent,
    )
    .text_size(13.0)
    .padding([6, 9])
    .width(Length::Fixed(118.0))
    .style(theme::pick_list_style(p))
    .menu_style(theme::pick_list_menu_style(p));

    let model_picker = pick_list(
        state.available_models.as_slice(),
        Some(&state.selected_model),
        AppMsg::SelectModel,
    )
    .text_size(13.0)
    .padding([6, 9])
    .width(Length::Fixed(224.0))
    .style(theme::pick_list_style(p))
    .menu_style(theme::pick_list_menu_style(p));

    let can_send = state.can_submit_prompt();
    let sending = state.is_sending();
    let send_button = button(icons::button_icon("send", Color::WHITE, 18.0))
        .width(34)
        .height(34)
        .padding(0)
        .on_press_maybe(if sending {
            Some(AppMsg::CancelRun)
        } else {
            can_send.then_some(AppMsg::SubmitPrompt)
        })
        .style(theme::new_session_send_button(p));

    let footer = container(
        row![
            agent_picker,
            model_picker,
            text("Enter to send · Shift+Enter newline")
                .size(12.0)
                .color(p.new_muted),
            horizontal_space(),
            send_button,
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .height(Length::Fixed(48.0))
    .width(Length::Fill)
    .padding(Padding {
        top: 0.0,
        right: 10.0,
        bottom: 0.0,
        left: 10.0,
    })
    .align_y(Alignment::Center);

    container(column![editor, footer].spacing(0).width(Length::Fill))
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(p.new_surface.into()),
            border: Border {
                color: p.new_border,
                width: 1.0,
                radius: 18.0.into(),
            },
            shadow: iced::Shadow {
                color: Color::from_rgba8(22, 27, 35, 8.0 / 255.0),
                offset: iced::Vector::new(0.0, 1.0),
                blur_radius: 2.0,
            },
            ..Default::default()
        })
        .into()
}

pub(crate) fn message_view<'a>(
    state: &'a GuiState,
    message: &'a homecode_core::ir::Message,
    p: Palette,
    max_bubble: f32,
) -> Element<'a, AppMsg> {
    use homecode_core::ir::{MessageRole, Part};

    if message.role == MessageRole::User {
        let content = message
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Text {
                    text,
                    synthetic,
                    ignored,
                    ..
                } if !*synthetic && !*ignored => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if content.trim().is_empty() {
            return horizontal_space().height(0).into();
        }
        let bubble = container(text(content).size(16.0).color(p.ink))
            .max_width(max_bubble)
            .padding(Padding {
                top: 11.0,
                right: 15.0,
                bottom: 13.0,
                left: 15.0,
            })
            .style(move |_| theme::surface(p.soft, Color::TRANSPARENT, 17.0));
        return container(bubble)
            .width(Length::Fill)
            .align_x(Alignment::End)
            .padding(Padding {
                top: 0.0,
                right: 8.0,
                bottom: 19.0,
                left: 0.0,
            })
            .into();
    }

    let mut inner = column![].spacing(10).width(Length::Fill);
    let mut has_content = false;
    for part in &message.parts {
        match part {
            Part::Reasoning {
                id, text: thought, ..
            } => {
                if !state.persisted.show_reasoning_summaries || thought.trim().is_empty() {
                    continue;
                }
                has_content = true;
                inner = inner.push(reasoning_card(state, id, thought, p));
            }
            Part::Text {
                text: content,
                ignored,
                ..
            } => {
                if !*ignored && !content.trim().is_empty() {
                    has_content = true;
                    inner = inner.push(markdown::render_markdown(content, p));
                }
            }
            Part::Tool {
                id,
                tool,
                state: tool_state,
                ..
            } => {
                has_content = true;
                inner = inner.push(tool_card(state, id, tool, tool_state, p));
            }
            Part::Patch { files, .. } => {
                if !files.is_empty() {
                    has_content = true;
                    inner = inner.push(
                        text(format!("Patch applied: {}", files.join(", ")))
                            .size(13.5)
                            .color(p.green),
                    );
                }
            }
            Part::Subtask {
                agent, description, ..
            } => {
                has_content = true;
                inner = inner.push(
                    container(
                        text(format!("Subtask @{agent}: {description}"))
                            .size(14.0)
                            .color(p.blue),
                    )
                    .padding([8, 11])
                    .width(Length::Fill)
                    .style(move |_| theme::surface(p.soft, p.border, 10.0)),
                );
            }
            Part::Compaction { auto, .. } => {
                has_content = true;
                inner = inner.push(
                    text(if *auto {
                        "— Auto context compaction —"
                    } else {
                        "— Context compacted —"
                    })
                    .size(13.0)
                    .color(p.muted),
                );
            }
            Part::File { filename, mime, .. } => {
                let name = filename.as_deref().unwrap_or("attachment");
                has_content = true;
                inner = inner.push(
                    text(format!("Attachment: {name} ({mime})"))
                        .size(13.5)
                        .color(p.muted),
                );
            }
            Part::StepFinish { .. } | Part::StepStart { .. } => {}
        }
    }
    if let Some(error) = &message.error {
        has_content = true;
        inner = inner.push(text(error).size(14.5).color(p.red));
    }
    if !has_content {
        return horizontal_space().height(0).into();
    }
    container(inner)
        .width(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 18.0,
            left: 0.0,
        })
        .into()
}

fn reasoning_card<'a>(
    state: &'a GuiState,
    id: &'a str,
    thought: &'a str,
    p: Palette,
) -> Element<'a, AppMsg> {
    let expanded = !state.collapsed_reasoning.contains(id);
    let header = button(
        row![
            icons::icon("spark", p.muted, 14.0),
            text(if expanded {
                "Thinking"
            } else {
                "Thinking (hidden)"
            })
            .size(12.0)
            .color(p.muted)
            .font(Font {
                weight: Weight::Medium,
                ..Font::DEFAULT
            }),
            horizontal_space(),
            text(format!("{} chars", thought.len()))
                .size(12.5)
                .color(p.muted),
            icons::icon(
                if expanded {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                p.muted,
                14.0
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding([8, 11])
    .on_press(AppMsg::ToggleReasoning(id.to_string()))
    .style(theme::transparent_button(p));

    let mut col = column![header].spacing(0).width(Length::Fill);
    if expanded {
        col = col.push(
            container(text(thought).size(14.0).color(p.muted).width(Length::Fill))
                .padding([8, 11])
                .width(Length::Fill)
                .style(move |_| theme::surface(p.code_bg, p.border, 8.0)),
        );
    }
    container(col)
        .width(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: 11.0,
            bottom: 11.0,
            left: 11.0,
        })
        .into()
}

fn tool_icon_name(tool: &str) -> &'static str {
    let lower = tool.to_lowercase();
    if lower.contains("search") {
        "search-tool"
    } else if lower.contains("bash") || lower.contains("terminal") || lower.contains("command") {
        "terminal"
    } else if lower.contains("read") {
        "read"
    } else {
        "edit"
    }
}

fn tool_summary(tool: &str, state: &homecode_core::ir::ToolState) -> String {
    use homecode_core::ir::ToolStateKind;
    if matches!(
        state.status,
        ToolStateKind::Running | ToolStateKind::Completed
    ) && state
        .title
        .as_deref()
        .is_some_and(|title| !title.is_empty())
    {
        return state.title.clone().unwrap_or_default();
    }
    if let Some(path) = state
        .input
        .get("filePath")
        .or_else(|| state.input.get("path"))
        .or_else(|| state.input.get("file"))
        .and_then(|v| v.as_str())
    {
        return format!("{tool} {path}");
    }
    if let Some(command) = state.input.get("command").and_then(|v| v.as_str()) {
        return format!("Running {command}");
    }
    tool.to_string()
}

fn tool_input_display(input: &serde_json::Value) -> String {
    if let Some(value) = input.as_str() {
        return value.to_string();
    }
    serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string())
}

fn tool_result_display(state: &homecode_core::ir::ToolState) -> String {
    use homecode_core::ir::ToolStateKind;
    match state.status {
        ToolStateKind::Completed => state.output.clone().unwrap_or_default(),
        ToolStateKind::Error => state.error.clone().unwrap_or_default(),
        ToolStateKind::Running => "running".to_string(),
        ToolStateKind::Pending => "pending".to_string(),
    }
}

fn status_lower(status: &homecode_core::ir::ToolStateKind) -> &'static str {
    use homecode_core::ir::ToolStateKind;
    match status {
        ToolStateKind::Pending => "pending",
        ToolStateKind::Running => "running",
        ToolStateKind::Completed => "completed",
        ToolStateKind::Error => "error",
    }
}

fn tool_card<'a>(
    state: &'a GuiState,
    id: &'a str,
    tool: &'a str,
    tool_state: &'a homecode_core::ir::ToolState,
    p: Palette,
) -> Element<'a, AppMsg> {
    use homecode_core::ir::ToolStateKind;
    let expanded = state.expanded_tools.contains(id);
    let status_color = match tool_state.status {
        ToolStateKind::Completed => p.green,
        ToolStateKind::Error => p.red,
        ToolStateKind::Running => p.amber,
        ToolStateKind::Pending => p.muted,
    };
    let duration = match (tool_state.time_start, tool_state.time_end) {
        (Some(start), Some(end)) if end >= start => {
            format!("{:.2}s", (end - start) as f64 / 1000.0)
        }
        _ => String::new(),
    };
    let summary_text = tool_summary(tool, tool_state);
    let icon_square = container(icons::icon(tool_icon_name(tool), Color::WHITE, 19.0))
        .width(45)
        .height(45)
        .align_y(Alignment::Center)
        .align_x(Alignment::Center)
        .style(move |_| theme::surface(p.button_bg, Color::TRANSPARENT, 11.0));
    let summary_button = button(vstart(
        row![
            icon_square,
            text(summary_text)
                .size(16.0)
                .color(if expanded { p.ink } else { p.muted })
                .width(Length::Fill),
            icons::icon(
                if expanded {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                p.muted,
                16.0
            ),
        ]
        .spacing(13)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    ))
    .width(Length::Fill)
    .height(Length::Fixed(88.0))
    .padding(Padding {
        top: 14.0,
        right: 16.0,
        bottom: 14.0,
        left: 16.0,
    })
    .on_press(AppMsg::ToggleTool(id.to_string()))
    .style(move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: None,
            text_color: if hovered { p.ink } else { p.muted },
            border: Border::default(),
            ..Default::default()
        }
    });

    let mut col = column![summary_button].spacing(0).width(Length::Fill);
    if expanded {
        let details = column![
            column![
                text("Input").size(13.0).color(p.muted),
                text(tool_input_display(&tool_state.input))
                    .size(13.0)
                    .font(mono_font())
                    .color(p.ink)
                    .wrapping(Wrapping::WordOrGlyph),
            ]
            .spacing(4)
            .width(Length::Fill),
            column![
                text("Result")
                    .size(12.0)
                    .color(if tool_state.status == ToolStateKind::Error {
                        p.red
                    } else {
                        p.muted
                    }),
                text(tool_result_display(tool_state))
                    .size(14.5)
                    .color(if tool_state.status == ToolStateKind::Error {
                        p.red
                    } else {
                        p.ink
                    })
                    .wrapping(Wrapping::WordOrGlyph),
            ]
            .spacing(4)
            .width(Length::Fill),
            row![
                text(duration).size(13.0).color(p.muted),
                text(status_lower(&tool_state.status))
                    .size(13.0)
                    .color(status_color),
            ]
            .spacing(8)
            .width(Length::Fill),
        ]
        .spacing(10)
        .width(Length::Fill);
        col = col.push(
            container(text("").size(1))
                .width(Length::Fill)
                .height(1)
                .style(move |_| theme::plain_bg(p.border)),
        );
        col = col.push(container(details).width(Length::Fill).padding(Padding {
            top: 13.0,
            right: 18.0,
            bottom: 12.0,
            left: 74.0,
        }));
    }

    container(
        container(col)
            .width(Length::Fill)
            .style(move |_| theme::surface(p.soft, Color::TRANSPARENT, 16.0)),
    )
    .width(Length::Fill)
    .padding(Padding {
        top: 0.0,
        right: 11.0,
        bottom: 13.0,
        left: 11.0,
    })
    .into()
}

pub(crate) fn render_unified_diff<'a>(
    diff: &str,
    p: Palette,
    max_lines: usize,
) -> Element<'a, AppMsg> {
    let mut col = column![].spacing(2).width(Length::Fill);
    for (count, line) in diff.lines().enumerate() {
        if count >= max_lines {
            col = col.push(
                text(format!("... diff truncated at {max_lines} lines ..."))
                    .size(11.0)
                    .color(p.muted),
            );
            break;
        }
        let color = if line.starts_with('+') && !line.starts_with("+++") {
            p.green
        } else if line.starts_with('-') && !line.starts_with("---") {
            p.red
        } else if line.starts_with("@@") {
            p.blue
        } else {
            p.muted
        };
        col = col.push(
            text(line.to_string())
                .size(13.0)
                .font(mono_font())
                .wrapping(Wrapping::WordOrGlyph)
                .color(color),
        );
    }
    container(col)
        .padding([8, 12])
        .width(Length::Fill)
        .style(move |_| theme::surface(p.code_bg, p.border, 8.0))
        .into()
}

pub(crate) fn error_banner<'a>(state: &'a GuiState, p: Palette, width: f32) -> Element<'a, AppMsg> {
    let err = state.error_banner.clone().unwrap_or_default();
    container(
        row![
            icons::icon("alert", p.red, 16.0),
            text(err).size(13.5).color(p.red).width(Length::Fill),
            button(text("Dismiss").size(13.0))
                .padding([4, 8])
                .on_press(AppMsg::DismissError)
                .style(theme::subtle_button(p)),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .padding([8, 12])
    .width(Length::Fixed(width))
    .style(move |_| theme::surface(p.card_bg, p.red, 10.0))
    .into()
}
