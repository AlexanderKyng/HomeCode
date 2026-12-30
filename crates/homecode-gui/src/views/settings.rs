use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, pick_list, row, scrollable, text, toggler};
use iced::{Alignment, Border, Color, Element, Font, Length, Padding};

use crate::app::{AppMsg, GuiState, SettingsTab, heading_font};
use crate::icons;
use crate::theme::{self, ColorScheme, Palette};
use crate::views::vstart;
use crate::views::{horizontal_space, vertical_space};

pub(crate) fn popup<'a>(state: &'a GuiState, tab: SettingsTab) -> Element<'a, AppMsg> {
    let p = state.palette();
    let width = (state.window_width - 56.0).clamp(320.0, 780.0);
    let height = (state.window_height - 56.0).clamp(430.0, 680.0);

    let header = container(
        row![
            column![
                text("HOMECODE").size(10.0).color(p.muted).font(Font {
                    weight: iced::font::Weight::Bold,
                    ..Font::DEFAULT
                }),
                text("Settings")
                    .size(23.0)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::ExtraBold)),
            ]
            .spacing(3),
            horizontal_space(),
            button(icons::button_icon("close", p.muted, 19.0))
                .width(36)
                .height(36)
                .padding(0)
                .on_press(AppMsg::CloseSettings)
                .style(move |_, status| {
                    let hovered =
                        matches!(status, button::Status::Hovered | button::Status::Pressed);
                    button::Style {
                        background: Some(if hovered { p.nav_hover } else { p.canvas }.into()),
                        text_color: if hovered { p.ink } else { p.muted },
                        border: Border {
                            radius: 10.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                }),
        ]
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .padding(Padding {
        top: 18.0,
        right: 24.0,
        bottom: 18.0,
        left: 24.0,
    })
    .width(Length::Fill);

    let nav = column![
        settings_tab(tab, SettingsTab::General, "General", "settings", p),
        settings_tab(
            tab,
            SettingsTab::Providers,
            "Models & providers",
            "agent",
            p,
        ),
        settings_tab(tab, SettingsTab::Appearance, "Appearance", "spark", p),
        vertical_space().height(Length::Fill),
        container(
            text(format!("HomeCode v{}-dev", env!("CARGO_PKG_VERSION")))
                .size(12.0)
                .color(p.muted)
        )
        .padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 11.0,
        }),
    ]
    .spacing(5)
    .padding(Padding {
        top: 18.0,
        right: 12.0,
        bottom: 18.0,
        left: 12.0,
    })
    .width(Length::Fixed(208.0))
    .height(Length::Fill);

    let content: Element<'a, AppMsg> = match tab {
        SettingsTab::General => general_tab(state, p),
        SettingsTab::Providers => providers_tab(state, p),
        SettingsTab::Appearance => appearance_tab(state, p),
    };

    let body = row![
        container(nav)
            .width(Length::Fixed(208.0))
            .height(Length::Fill),
        container(text("").size(1))
            .width(Length::Fixed(1.0))
            .height(Length::Fill)
            .style(move |_| theme::plain_bg(p.border)),
        container(
            scrollable(
                container(content)
                    .padding(24)
                    .width(Length::Fill)
                    .height(Length::Shrink)
            )
            .height(Length::Fill)
            .width(Length::Fill)
            .style(theme::thin_scrollable(p)),
        )
        .width(Length::Fill)
        .height(Length::Fill),
    ]
    .spacing(0)
    .width(Length::Fill)
    .height(Length::Fill);

    let dialog = column![
        header,
        container(text("").size(1))
            .width(Length::Fill)
            .height(1)
            .style(move |_| theme::plain_bg(p.border)),
        body,
    ]
    .spacing(0)
    .width(Length::Fill)
    .height(Length::Fill);

    container(
        container(dialog)
            .width(Length::Fixed(width))
            .height(Length::Fixed(height))
            .style(move |_| theme::modal_surface(p))
            .clip(true),
    )
    .width(Length::Fixed(width))
    .height(Length::Fixed(height))
    .into()
}

fn settings_tab<'a>(
    current: SettingsTab,
    tab: SettingsTab,
    label: &'a str,
    icon: &'a str,
    p: Palette,
) -> Element<'a, AppMsg> {
    let selected = current == tab;
    let icon_color = if selected { p.accent_ink } else { p.muted };
    button(vstart(
        row![
            icons::icon(icon, icon_color, 17.0),
            text(label)
                .size(13.0)
                .wrapping(Wrapping::None)
                .color(if selected { p.accent_ink } else { p.muted })
                .font(Font {
                    weight: if selected {
                        iced::font::Weight::Semibold
                    } else {
                        iced::font::Weight::Medium
                    },
                    ..Font::DEFAULT
                }),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    ))
    .width(Length::Fill)
    .height(Length::Fixed(40.0))
    .padding([0, 9])
    .on_press(AppMsg::SetSettingsTab(tab))
    .style(move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if selected {
                Some(p.accent.into())
            } else if hovered {
                Some(p.nav_hover.into())
            } else {
                None
            },
            text_color: if selected {
                p.accent_ink
            } else if hovered {
                p.ink
            } else {
                p.muted
            },
            border: Border {
                radius: 9.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
    .into()
}

fn group_heading<'a>(title: &'a str, description: String, p: Palette) -> Element<'a, AppMsg> {
    column![
        text(title)
            .size(19.0)
            .color(p.ink)
            .font(heading_font(iced::font::Weight::Bold)),
        text(description).size(13.5).color(p.muted),
    ]
    .spacing(5)
    .padding(Padding {
        top: 0.0,
        right: 0.0,
        bottom: 18.0,
        left: 0.0,
    })
    .into()
}

fn with_top_line<'a>(content: Element<'a, AppMsg>, p: Palette) -> Element<'a, AppMsg> {
    column![
        container(text("").size(1))
            .width(Length::Fill)
            .height(Length::Fixed(1.0))
            .style(move |_| theme::plain_bg(p.border)),
        content,
    ]
    .spacing(0)
    .width(Length::Fill)
    .into()
}

fn toggle_row<'a>(
    title: &'a str,
    description: &'a str,
    checked: bool,
    msg: AppMsg,
    p: Palette,
) -> Element<'a, AppMsg> {
    with_top_line(
        container(
            row![
                column![
                    text(title).size(14.5).color(p.ink).font(Font {
                        weight: iced::font::Weight::Semibold,
                        ..Font::DEFAULT
                    }),
                    text(description).size(12.5).color(p.muted),
                ]
                .spacing(4)
                .width(Length::Fill),
                toggler(checked)
                    .size(21.0)
                    .on_toggle(move |_| msg.clone())
                    .style(theme::toggler_style(p)),
            ]
            .spacing(16)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .height(Length::Fixed(67.0))
        .padding([0, 0])
        .align_y(Alignment::Center)
        .into(),
        p,
    )
}

fn general_tab<'a>(state: &'a GuiState, p: Palette) -> Element<'a, AppMsg> {
    column![
        group_heading(
            "Agent workspace",
            "Choose how HomeCode behaves while you work.".to_string(),
            p,
        ),
        toggle_row(
            "New layout and designs",
            "Use the updated HomeCode workspace throughout the app.",
            state.persisted.new_layout_designs,
            AppMsg::ToggleNewLayout,
            p,
        ),
        toggle_row(
            "Save automatically",
            "Keep editor changes synchronized as you work.",
            state.persisted.auto_save,
            AppMsg::ToggleAutoSave,
            p,
        ),
        toggle_row(
            "Show task progress",
            "Display run progress while the agent is working.",
            state.persisted.show_task_progress,
            AppMsg::ToggleTaskProgress,
            p,
        ),
        toggle_row(
            "Show reasoning summaries",
            "Include model reasoning summaries in conversations when available.",
            state.persisted.show_reasoning_summaries,
            AppMsg::ToggleReasoningSummaries,
            p,
        ),
        toggle_row(
            "Check for updates at startup",
            "Check for a newer HomeCode build when the app opens.",
            state.persisted.check_updates,
            AppMsg::ToggleCheckUpdates,
            p,
        ),
    ]
    .spacing(0)
    .width(Length::Fill)
    .into()
}

fn providers_tab<'a>(state: &'a GuiState, p: Palette) -> Element<'a, AppMsg> {
    let usage = state.context_usage();
    let current_model = if usage.model_label.is_empty() {
        state.selected_model.clone()
    } else {
        usage.model_label.clone()
    };
    let current_provider = if usage.provider_label.is_empty() {
        state.selected_agent.clone()
    } else {
        usage.provider_label.clone()
    };

    let model_picker = pick_list(
        state.available_models.as_slice(),
        Some(&state.selected_model),
        AppMsg::SelectModel,
    )
    .text_size(13.5)
    .padding([6, 10])
    .style(theme::pick_list_style(p))
    .menu_style(theme::pick_list_menu_style(p));
    let agent_picker = pick_list(
        state.available_agents.as_slice(),
        Some(&state.selected_agent),
        AppMsg::SelectAgent,
    )
    .text_size(13.5)
    .padding([6, 10])
    .style(theme::pick_list_style(p))
    .menu_style(theme::pick_list_menu_style(p));

    let mut col = column![
        group_heading(
            "Models & providers",
            format!("Current model: {current_model} · {current_provider}"),
            p,
        ),
        with_top_line(
            container(
                row![
                    column![
                        text("Active model").size(14.5).color(p.ink).font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..Font::DEFAULT
                        }),
                        text("Model used for the next prompt and session")
                            .size(11.0)
                            .color(p.muted),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    model_picker,
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            )
            .height(Length::Fixed(67.0))
            .align_y(Alignment::Center)
            .into(),
            p,
        ),
        with_top_line(
            container(
                row![
                    column![
                        text("Active agent").size(14.5).color(p.ink).font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..Font::DEFAULT
                        }),
                        text("Agent profile used for the next prompt")
                            .size(11.0)
                            .color(p.muted),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    agent_picker,
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            )
            .height(Length::Fixed(67.0))
            .align_y(Alignment::Center)
            .into(),
            p,
        ),
        container(
            row![
                text("Providers").size(14.5).color(p.ink).font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..Font::DEFAULT
                }),
                horizontal_space(),
                button(
                    text(if state.discovering_models {
                        "Probing..."
                    } else {
                        "Refresh models"
                    })
                    .size(12.5)
                )
                .padding([6, 11])
                .on_press(AppMsg::RefreshModels)
                .style(theme::subtle_button(p)),
            ]
            .align_y(Alignment::Center),
        )
        .padding(Padding {
            top: 12.0,
            right: 0.0,
            bottom: 12.0,
            left: 0.0,
        }),
    ]
    .spacing(0)
    .width(Length::Fill);

    if let Some(engine) = &state.engine {
        if engine.config.provider.is_empty() {
            col = col.push(
                text("No providers are configured yet.")
                    .size(11.0)
                    .color(p.muted),
            );
        } else {
            for (pid, pcfg) in &engine.config.provider {
                let name = pcfg.name.clone().unwrap_or_else(|| pid.clone());
                let count = pcfg.models.len();
                col = col.push(with_top_line(
                    container(
                        row![
                            container(icons::icon("agent", Color::WHITE, 16.0))
                                .width(30)
                                .height(30)
                                .align_x(Alignment::Center)
                                .align_y(Alignment::Center)
                                .style(move |_| theme::surface(
                                    p.button_bg,
                                    Color::TRANSPARENT,
                                    8.0
                                )),
                            column![
                                text(name).size(14.0).color(p.ink).font(Font {
                                    weight: iced::font::Weight::Semibold,
                                    ..Font::DEFAULT
                                }),
                                text(format!("{count} models available"))
                                    .size(12.5)
                                    .color(p.muted),
                            ]
                            .spacing(2),
                        ]
                        .spacing(11)
                        .align_y(Alignment::Center),
                    )
                    .height(Length::Fixed(54.0))
                    .align_y(Alignment::Center)
                    .into(),
                    p,
                ));
            }
        }
    }

    col = col.push(
        container(
            text("Provider credentials and model selection are managed by the active HomeCode engine.")
                .size(13.5)
                .color(p.muted),
        )
        .padding(12)
        .width(Length::Fill)
        .style(move |_| theme::surface(p.canvas, Color::TRANSPARENT, 10.0)),
    );

    col.into()
}

fn appearance_tab<'a>(state: &'a GuiState, p: Palette) -> Element<'a, AppMsg> {
    const UI_OPTIONS: &[&str] = &["Google Sans Flex", "System Sans"];
    const CODE_OPTIONS: &[&str] = &["System Mono", "Google Sans Code"];
    let ui_selected = if state.persisted.ui_font == "System Sans" {
        "System Sans"
    } else {
        "Google Sans Flex"
    };
    let code_selected = if state.persisted.code_font == "Google Sans Code" {
        "Google Sans Code"
    } else {
        "System Mono"
    };

    const THEME_OPTIONS: &[&str] = &["Auto", "Light", "Dark"];
    let theme_selected = match state.scheme {
        ColorScheme::Auto => "Auto",
        ColorScheme::Light => "Light",
        ColorScheme::Dark => "Dark",
    };
    let theme_row = container(
        row![
            column![
                text("Color theme").size(14.5).color(p.ink).font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..Font::DEFAULT
                }),
                text("Follow the system appearance or choose Light or Dark.")
                    .size(12.5)
                    .color(p.muted),
            ]
            .spacing(4)
            .width(Length::Fill),
            pick_list(THEME_OPTIONS, Some(theme_selected), |value: &str| {
                AppMsg::SetScheme(match value {
                    "Light" => ColorScheme::Light,
                    "Dark" => ColorScheme::Dark,
                    _ => ColorScheme::Auto,
                })
            })
            .text_size(13.5)
            .padding([6, 10])
            .style(theme::pick_list_style(p))
            .menu_style(theme::pick_list_menu_style(p)),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .height(Length::Fixed(67.0))
    .align_y(Alignment::Center);

    let ui_row = container(
        row![
            column![
                text("Interface font").size(14.5).color(p.ink).font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..Font::DEFAULT
                }),
                text("Choose the font used for HomeCode controls and labels.")
                    .size(12.5)
                    .color(p.muted),
            ]
            .spacing(4)
            .width(Length::Fill),
            pick_list(UI_OPTIONS, Some(ui_selected), |value: &str| {
                AppMsg::SetUiFont(value.to_string())
            })
            .text_size(13.5)
            .padding([6, 10])
            .style(theme::pick_list_style(p))
            .menu_style(theme::pick_list_menu_style(p)),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .height(Length::Fixed(67.0))
    .align_y(Alignment::Center);

    let code_row = container(
        row![
            column![
                text("Code font").size(14.5).color(p.ink).font(Font {
                    weight: iced::font::Weight::Semibold,
                    ..Font::DEFAULT
                }),
                text("Choose the font used for paths and code.")
                    .size(12.5)
                    .color(p.muted),
            ]
            .spacing(4)
            .width(Length::Fill),
            pick_list(CODE_OPTIONS, Some(code_selected), |value: &str| {
                AppMsg::SetCodeFont(value.to_string())
            })
            .text_size(13.5)
            .padding([6, 10])
            .style(theme::pick_list_style(p))
            .menu_style(theme::pick_list_menu_style(p)),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .height(Length::Fixed(67.0))
    .align_y(Alignment::Center);

    column![
        group_heading(
            "Appearance",
            "Tune the reading experience for this workspace.".to_string(),
            p,
        ),
        with_top_line(theme_row.into(), p),
        with_top_line(ui_row.into(), p),
        with_top_line(code_row.into(), p),
    ]
    .spacing(0)
    .width(Length::Fill)
    .into()
}
