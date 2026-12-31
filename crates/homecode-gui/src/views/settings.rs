use iced::widget::image::FilterMethod;
use iced::widget::text::Wrapping;
use iced::widget::{
    button, column, container, image, pick_list, row, scrollable, text, text_input, toggler,
};
use iced::{Alignment, Border, Color, Element, Font, Length, Padding};

use crate::app::{AppMsg, GuiState, MobileField, SettingsTab, heading_font};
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
        settings_tab(tab, SettingsTab::Mobile, "Mobile devices", "smartphone", p),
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
        SettingsTab::Mobile => mobile_tab(state, p),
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

fn mobile_field_row<'a>(
    label: &'a str,
    description: &'a str,
    placeholder: &'a str,
    value: &'a str,
    field: MobileField,
    password: bool,
    p: Palette,
) -> Element<'a, AppMsg> {
    let input = text_input(placeholder, value)
        .on_input(move |v| AppMsg::MobileInput(field, v))
        .padding([7, 10])
        .size(12.5)
        .secure(password)
        .style(theme::field_input(p));
    with_top_line(
        container(
            row![
                column![
                    text(label).size(14.0).color(p.ink).font(Font {
                        weight: iced::font::Weight::Semibold,
                        ..Font::DEFAULT
                    }),
                    text(description).size(11.5).color(p.muted),
                ]
                .spacing(3)
                .width(Length::FillPortion(3)),
                container(input).width(Length::FillPortion(4)),
            ]
            .spacing(16)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .padding(Padding {
            top: 9.0,
            right: 0.0,
            bottom: 9.0,
            left: 0.0,
        })
        .align_y(Alignment::Center)
        .into(),
        p,
    )
}

fn mobile_diag_line<'a>(label: &'a str, value: String, p: Palette) -> Element<'a, AppMsg> {
    row![
        text(label)
            .size(12.0)
            .color(p.muted)
            .width(Length::Fixed(132.0)),
        text(value).size(12.0).color(p.ink),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

fn mobile_tab<'a>(state: &'a GuiState, p: Palette) -> Element<'a, AppMsg> {
    let status = state
        .mobile_status
        .clone()
        .unwrap_or(homecode_mobile::ConnectStatusDto {
            enabled: false,
            listening: false,
            lan_url: None,
            relay_url: None,
            relay_connected: false,
            cert_pin_sha256: None,
            active_connections: 0,
        });
    let busy = state.mobile_busy;

    let mut col = column![
        group_heading(
            "Mobile devices",
            "Pair HomeCode Android directly over LAN or through an encrypted relay. Remote access never requires a router port forward or an Android VPN.".to_string(),
            p,
        ),
        toggle_row(
            "Enable mobile connectivity",
            if status.listening {
                "Secure HTTPS/WSS listener is running and ready for paired devices."
            } else if status.enabled {
                "Enabled in settings; start or restart Core to bind the listener."
            } else {
                "Off. No network listener or relay tunnel is active."
            },
            status.enabled,
            AppMsg::MobileToggle(!status.enabled),
            p,
        ),
    ]
    .spacing(0)
    .width(Length::Fill);

    col = col.push(mobile_field_row(
        "Bind address",
        "Host:port for the TLS 1.3 mobile listener.",
        "0.0.0.0:8443",
        &state.mobile_bind_addr,
        MobileField::BindAddr,
        false,
        p,
    ));
    col = col.push(mobile_field_row(
        "Host display name",
        "Shown on Android during pairing and in diagnostics.",
        "HomeCode Desktop",
        &state.mobile_server_name,
        MobileField::ServerName,
        false,
        p,
    ));
    col = col.push(mobile_field_row(
        "Relay control URL",
        "Outbound wss:// control endpoint used by the host.",
        "wss://relay.example:8444/tunnel",
        &state.mobile_relay_control,
        MobileField::RelayControl,
        false,
        p,
    ));
    col = col.push(mobile_field_row(
        "Relay public URL",
        "Advertised to Android as https://<nodeId>.<relay-domain>:8443",
        "https://node.relay.example:8443",
        &state.mobile_relay_public,
        MobileField::RelayPublic,
        false,
        p,
    ));
    col = col.push(mobile_field_row(
        "Relay node ID",
        "Unique node label on the relay.",
        "hc_linux_01",
        &state.mobile_relay_node,
        MobileField::RelayNode,
        false,
        p,
    ));
    col = col.push(mobile_field_row(
        "Relay host secret",
        "Shared secret authenticating this host to the relay.",
        "at least 24 characters",
        &state.mobile_relay_token,
        MobileField::RelayToken,
        true,
        p,
    ));

    let buttons = container(
        row![
            button(text("Save & restart").size(12.5))
                .padding([7, 12])
                .on_press_maybe((!busy).then_some(AppMsg::MobileSaveConfig))
                .style(theme::subtle_button(p)),
            button(
                text(if busy {
                    "Working..."
                } else {
                    "Generate pairing QR"
                })
                .size(12.5)
            )
            .padding([7, 12])
            .on_press_maybe((!busy && status.enabled).then_some(AppMsg::MobileGeneratePairing))
            .style(theme::primary_button(p)),
            horizontal_space(),
            text(if status.listening {
                "Listening"
            } else {
                "Stopped"
            })
            .size(12.0)
            .color(if status.listening { p.green } else { p.muted }),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .padding(Padding {
        top: 14.0,
        right: 0.0,
        bottom: 12.0,
        left: 0.0,
    });

    col = col.push(buttons);

    if let Some(err) = &state.mobile_error {
        col = col.push(
            container(
                row![
                    text(err).size(12.5).color(p.red).width(Length::Fill),
                    button(text("Dismiss").size(11.0))
                        .padding([4, 8])
                        .on_press(AppMsg::MobileErrorDismiss)
                        .style(theme::subtle_button(p)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding(10)
            .width(Length::Fill)
            .style(move |_| theme::surface(p.canvas, p.red, 9.0)),
        );
    }

    // Pairing QR + manual URI fallback.
    if let Some(pairing) = &state.mobile_pairing {
        let remaining = (pairing.expires_at_ms - state.now_ms).max(0) / 1000;
        let uri_input = text_input("", &pairing.uri)
            .on_input(|_| AppMsg::Noop)
            .padding([7, 10])
            .size(11.0)
            .style(theme::field_input(p));
        let mut pairing_col = column![
            text("Pair HomeCode Android").size(15.0).color(p.ink).font(Font {
                weight: iced::font::Weight::Bold,
                ..Font::DEFAULT
            }),
            text(format!(
                "Scan this single-use code on Android, or paste the URI below. Expires in {remaining}s."
            ))
            .size(12.0)
            .color(p.muted),
        ]
        .spacing(7)
        .width(Length::Fill);
        if let Some(handle) = &state.mobile_qr {
            pairing_col = pairing_col.push(
                container(
                    image(handle.clone())
                        .width(240)
                        .height(240)
                        .filter_method(FilterMethod::Nearest),
                )
                .padding(8)
                .style(move |_| theme::surface(Color::WHITE, p.border, 10.0)),
            );
        }
        pairing_col = pairing_col.push(text("Manual pairing URI").size(11.5).color(p.muted));
        pairing_col = pairing_col.push(uri_input);
        col = col.push(
            container(pairing_col)
                .padding(14)
                .width(Length::Fill)
                .style(move |_| theme::surface(p.canvas, p.border, 11.0)),
        );
    }

    let cert_pin = status
        .cert_pin_sha256
        .as_deref()
        .map(|p| p.chars().take(30).collect::<String>() + "…")
        .unwrap_or_else(|| "—".to_string());
    let diag = column![
        text("Connectivity diagnostics")
            .size(15.0)
            .color(p.ink)
            .font(Font {
                weight: iced::font::Weight::Bold,
                ..Font::DEFAULT
            }),
        mobile_diag_line("Enabled", status.enabled.to_string(), p),
        mobile_diag_line(
            "Listener",
            if status.listening {
                "listening"
            } else {
                "stopped"
            }
            .to_string(),
            p
        ),
        mobile_diag_line(
            "LAN URL",
            status.lan_url.clone().unwrap_or_else(|| "—".to_string()),
            p
        ),
        mobile_diag_line(
            "Relay URL",
            status.relay_url.clone().unwrap_or_else(|| "—".to_string()),
            p
        ),
        mobile_diag_line(
            "Relay tunnel",
            if status.relay_connected {
                "connected"
            } else {
                "disconnected"
            }
            .to_string(),
            p
        ),
        mobile_diag_line(
            "Active connections",
            status.active_connections.to_string(),
            p
        ),
        mobile_diag_line("Host certificate pin", cert_pin, p),
    ]
    .spacing(6)
    .width(Length::Fill);
    col = col.push(
        container(diag)
            .padding(14)
            .width(Length::Fill)
            .style(move |_| theme::surface(p.canvas, p.border, 11.0)),
    );

    let devices = state.mobile_devices.clone();
    let device_rows: Vec<Element<'a, AppMsg>> = if devices.is_empty() {
        vec![
            text("No devices paired yet. Generate a pairing QR code to connect Android.")
                .size(12.5)
                .color(p.muted)
                .into(),
        ]
    } else {
        devices
            .iter()
            .map(|device| {
                let seen = if device.last_seen_ms > 0 {
                    let age = ((state.now_ms - device.last_seen_ms).max(0) / 1000) as u64;
                    if age < 60 {
                        format!("{age}s ago")
                    } else if age < 3600 {
                        format!("{}m ago", age / 60)
                    } else {
                        format!("{}h ago", age / 3600)
                    }
                } else {
                    "never".to_string()
                };
                let conn = device
                    .connection_type
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string());
                let action: Element<'a, AppMsg> = if device.revoked {
                    text("Revoked").size(11.5).color(p.red).into()
                } else {
                    button(text("Revoke").size(11.5))
                        .padding([5, 10])
                        .on_press(AppMsg::MobileRevoke(device.device_id.clone()))
                        .style(theme::subtle_button(p))
                        .into()
                };
                with_top_line(
                    container(
                        row![
                            column![
                                text(device.label.clone())
                                    .size(13.5)
                                    .color(p.ink)
                                    .font(Font {
                                        weight: iced::font::Weight::Semibold,
                                        ..Font::DEFAULT
                                    }),
                                text(format!(
                                    "{} · status {} · {} · last seen {}",
                                    device.device_id, device.connection_status, conn, seen
                                ))
                                .size(11.5)
                                .color(p.muted),
                                text(format!("Scopes: {}", device.scopes.join(", ")))
                                    .size(11.0)
                                    .color(p.muted),
                            ]
                            .spacing(2)
                            .width(Length::Fill),
                            action,
                        ]
                        .spacing(12)
                        .align_y(Alignment::Center),
                    )
                    .padding([8, 0])
                    .align_y(Alignment::Center)
                    .into(),
                    p,
                )
            })
            .collect()
    };
    let mut devices_col = column![text("Paired devices").size(15.0).color(p.ink).font(Font {
        weight: iced::font::Weight::Bold,
        ..Font::DEFAULT
    })]
    .spacing(2)
    .width(Length::Fill);
    for row in device_rows {
        devices_col = devices_col.push(row);
    }
    col = col.push(
        container(devices_col)
            .padding(Padding {
                top: 14.0,
                right: 14.0,
                bottom: 10.0,
                left: 14.0,
            })
            .width(Length::Fill)
            .style(move |_| theme::surface(p.canvas, p.border, 11.0)),
    );

    col.into()
}
