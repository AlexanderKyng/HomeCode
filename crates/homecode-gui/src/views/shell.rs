use iced::widget::{
    button, column, container, horizontal_space, mouse_area, row, text, text_input, vertical_space,
};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding};

use crate::app::{AppMsg, GuiState, Screen, heading_font, mono_font};
use crate::icons;
use crate::theme::{self, Palette};

pub(crate) fn topbar<'a>(state: &'a GuiState) -> Element<'a, AppMsg> {
    let p = state.palette();
    let brand = button(
        row![
            icons::logo(p.dark, 28.0),
            row![
                text("Home")
                    .size(26)
                    .color(p.ink)
                    .font(heading_font(iced::font::Weight::ExtraBold)),
                text("Code").size(26).color(p.ink).font(Font {
                    weight: iced::font::Weight::Medium,
                    ..Font::DEFAULT
                }),
            ]
            .spacing(0),
        ]
        .spacing(14)
        .align_y(Alignment::Center),
    )
    .padding([4, 6])
    .on_press(AppMsg::SwitchScreen(Screen::Dashboard))
    .style(move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if hovered {
                Some(p.nav_hover.into())
            } else {
                None
            },
            text_color: p.ink,
            border: Border {
                radius: 10.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    });

    let search_width = (state.window_width * 0.34).clamp(260.0, 468.0);
    let search: Element<'a, AppMsg> = if state.search_open {
        container(
            row![
                icons::icon("search", p.muted, 18.0),
                text_input("Search projects, files, or tasks...", &state.search_query)
                    .on_input(AppMsg::SearchChanged)
                    .on_submit(AppMsg::SearchSubmitted)
                    .padding([0, 0])
                    .size(16)
                    .width(Length::Fill)
                    .style(theme::search_input(p)),
                container(text("Ctrl F").size(12).color(p.muted).font(Font {
                    family: iced::font::Family::Name("Inter"),
                    weight: iced::font::Weight::Medium,
                    ..Font::DEFAULT
                }))
                .padding([6, 9])
                .style(move |_| theme::surface(
                    p.canvas,
                    Color::TRANSPARENT,
                    7.0
                )),
                button(icons::button_icon("close", p.muted, 16.0))
                    .width(28)
                    .height(28)
                    .padding(0)
                    .on_press(AppMsg::CloseSearch)
                    .style(theme::small_icon_button(p)),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .width(Length::Fixed(search_width))
        .height(Length::Fixed(42.0))
        .padding(Padding {
            top: 0.0,
            right: 14.0,
            bottom: 0.0,
            left: 18.0,
        })
        .style(move |_| theme::surface(p.search_bg, Color::TRANSPARENT, 14.0))
        .into()
    } else {
        button(icons::button_icon("search", p.icon_color, 20.0))
            .width(40)
            .height(40)
            .padding(0)
            .on_press(AppMsg::ToggleSearch)
            .style(theme::icon_button(p))
            .into()
    };

    let grid_button = button(icons::button_icon("grid", p.icon_color, 20.0))
        .width(40)
        .height(40)
        .padding(0)
        .on_press(AppMsg::ToggleRightPanel)
        .style(theme::icon_button(p));

    let plus_button = button(icons::button_icon("plus", p.icon_color, 22.0))
        .width(40)
        .height(40)
        .padding(0)
        .on_press(AppMsg::NewTask)
        .style(theme::icon_button(p));

    let mut right = row![horizontal_space(), search, grid_button, plus_button]
        .spacing(20)
        .align_y(Alignment::Center);

    let controls = row![
        window_button(state, "minimize", AppMsg::MinimizeWindow, false, p),
        window_button(
            state,
            if state.window_maximized {
                "restore"
            } else {
                "maximize"
            },
            AppMsg::ToggleMaximizeWindow,
            false,
            p,
        ),
        window_button(state, "close", AppMsg::CloseWindow, true, p),
    ]
    .spacing(0)
    .align_y(Alignment::Center);
    right = right.push(container(controls).padding(Padding {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 3.0,
    }));

    mouse_area(
        container(row![brand, right].spacing(20).align_y(Alignment::Center))
            .width(Length::Fill)
            .height(Length::Fixed(66.0))
            .padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: 20.0,
            }),
    )
    .on_press(AppMsg::DragWindow)
    .into()
}

fn window_button<'a>(
    _state: &'a GuiState,
    icon: &str,
    msg: AppMsg,
    close: bool,
    p: Palette,
) -> Element<'a, AppMsg> {
    button(icons::button_icon(icon, p.icon_color, 14.0))
        .width(46)
        .height(36)
        .padding(0)
        .on_press(msg)
        .style(move |_, status| {
            let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let (bg, fg) = if hovered && close {
                (
                    Some(Background::Color(Color::from_rgba8(
                        200,
                        59,
                        59,
                        84.0 / 255.0,
                    ))),
                    Color::from_rgb8(0xD4, 0x4C, 0x53),
                )
            } else if hovered {
                (Some(Background::Color(p.nav_hover)), p.icon_color)
            } else {
                (None, p.icon_color)
            };
            button::Style {
                background: bg,
                text_color: fg,
                border: Border::default(),
                ..Default::default()
            }
        })
        .into()
}

pub(crate) fn left_sidebar<'a>(
    state: &'a GuiState,
    width: f32,
    base_screen: Screen,
) -> Element<'a, AppMsg> {
    let p = state.palette();
    let open = state.left_open;

    let active_tasks = state.active_runs.len();
    let task_count = state.sessions.len();

    let nav = column![
        nav_item(
            state,
            "dashboard",
            "Dashboard",
            base_screen == Screen::Dashboard,
            None,
            AppMsg::SwitchScreen(Screen::Dashboard),
            open,
            p,
        ),
        nav_item(
            state,
            "agent",
            "Agent",
            base_screen == Screen::Agent || base_screen == Screen::NewSession,
            (active_tasks > 0).then_some(active_tasks),
            AppMsg::SwitchScreen(Screen::Agent),
            open,
            p,
        ),
        nav_item(
            state,
            "tasks",
            "Tasks",
            false,
            (task_count > 0).then_some(task_count),
            AppMsg::SwitchScreen(Screen::NewSession),
            open,
            p,
        ),
        nav_item(
            state,
            "library",
            "Library",
            base_screen == Screen::Library,
            None,
            AppMsg::SwitchScreen(Screen::Library),
            open,
            p,
        ),
        nav_item(
            state,
            "settings",
            "Settings",
            state.screen == Screen::Settings,
            None,
            AppMsg::OpenSettings(crate::app::SettingsTab::General),
            open,
            p,
        ),
    ]
    .spacing(5)
    .width(Length::Fill);

    let head: Element<'a, AppMsg> = if open {
        row![
            text("WORKSPACE").size(10).color(p.muted).font(Font {
                weight: iced::font::Weight::Bold,
                ..Font::DEFAULT
            }),
            horizontal_space(),
            button(icons::button_icon("chevron-left", p.muted, 17.0))
                .width(29)
                .height(29)
                .padding(0)
                .on_press(AppMsg::ToggleLeftPanel)
                .style(theme::small_icon_button(p)),
        ]
        .align_y(Alignment::Center)
        .into()
    } else {
        row![
            horizontal_space(),
            button(icons::button_icon("chevron-right", p.muted, 17.0))
                .width(29)
                .height(29)
                .padding(0)
                .on_press(AppMsg::ToggleLeftPanel)
                .style(theme::small_icon_button(p)),
            horizontal_space(),
        ]
        .align_y(Alignment::Center)
        .into()
    };

    let mut inner = column![head]
        .spacing(10)
        .width(Length::Fill)
        .height(Length::Fill);
    inner = inner.push(nav);

    if open {
        inner = inner.push(vertical_space().height(13));
        inner = inner.push(
            container(text("").size(1))
                .width(Length::Fill)
                .height(1)
                .style(move |_| theme::plain_bg(p.border)),
        );
        inner = inner.push(
            container(
                row![
                    text("Recent Projects").size(15).color(p.ink).font(Font {
                        weight: iced::font::Weight::Semibold,
                        ..Font::DEFAULT
                    }),
                    horizontal_space(),
                    button(icons::button_icon("plus", p.muted, 16.0))
                        .width(29)
                        .height(29)
                        .padding(0)
                        .on_press(AppMsg::NewTask)
                        .style(theme::small_icon_button(p)),
                ]
                .align_y(Alignment::Center),
            )
            .padding(Padding {
                top: 16.0,
                right: 5.0,
                bottom: 9.0,
                left: 0.0,
            }),
        );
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
        let project_button = button(
            container(
                row![
                    icons::nav_projects(p, true),
                    text(project_name)
                        .size(15)
                        .color(Color::from_rgb8(0xFB, 0xFB, 0xFB)),
                ]
                .spacing(13)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .align_x(Alignment::Start),
        )
        .width(Length::Fill)
        .height(52)
        .padding([0, 13])
        .on_press(AppMsg::SwitchScreen(Screen::Agent))
        .style(theme::nav_item_button(p, true));
        inner = inner.push(project_button);
        inner = inner.push(vertical_space().height(12));
        inner = inner.push(
            container(
                column![
                    icons::icon("spark", p.blue, 22.0),
                    text("Build more\ntomorrow, today.")
                        .size(19)
                        .color(p.ink)
                        .font(Font {
                            weight: iced::font::Weight::Semibold,
                            ..Font::DEFAULT
                        }),
                    vertical_space().height(6),
                    text(format!("HomeCode v{}-dev", env!("CARGO_PKG_VERSION")))
                        .size(12)
                        .color(p.muted),
                ]
                .spacing(10)
                .width(Length::Fill),
            )
            .height(Length::Fixed(153.0))
            .padding(18)
            .width(Length::Fill)
            .style(move |_| theme::surface(p.panel, Color::TRANSPARENT, 17.0)),
        );
    }

    let sidebar = container(
        container(inner)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(if open {
                Padding {
                    top: 27.0,
                    right: 16.0,
                    bottom: 18.0,
                    left: 24.0,
                }
            } else {
                Padding {
                    top: 22.0,
                    right: 8.0,
                    bottom: 22.0,
                    left: 8.0,
                }
            }),
    )
    .width(Length::Fixed(width))
    .height(Length::Fill)
    .clip(true)
    .padding(0);

    sidebar.into()
}

#[allow(clippy::too_many_arguments)]
fn nav_item<'a>(
    state: &'a GuiState,
    icon: &'static str,
    label: &'static str,
    selected: bool,
    count: Option<usize>,
    msg: AppMsg,
    open: bool,
    p: Palette,
) -> Element<'a, AppMsg> {
    let icon_el: Element<'a, AppMsg> = match icon {
        "dashboard" => icons::nav_dashboard(p, selected),
        "agent" => icons::nav_agent(p, selected),
        "tasks" => icons::nav_tasks(p, selected),
        "library" => icons::nav_library(p, selected),
        "settings" => Element::from(
            container(icons::icon("settings", Color::WHITE, 16.0))
                .width(22)
                .height(22)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(move |_: &iced::Theme| {
                    theme::surface(Color::from_rgb8(0x77, 0x7E, 0x8A), Color::TRANSPARENT, 5.0)
                }),
        ),
        _ => icons::icon("circle", p.muted, 20.0),
    };
    let _ = state;
    if !open {
        return button(
            container(icon_el)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
        )
        .width(46)
        .height(52)
        .padding(0)
        .on_press(msg)
        .style(theme::nav_item_button(p, selected))
        .into();
    }

    let icon_wrap = container(icon_el)
        .width(40)
        .height(48)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center);
    let mut content = row![
        icon_wrap,
        text(label).size(16).color(if selected {
            Color::from_rgb8(0xFB, 0xFB, 0xFB)
        } else {
            p.ink
        })
    ]
    .spacing(13)
    .align_y(Alignment::Center);
    if let Some(count) = count {
        content = content.push(horizontal_space());
        content = content.push(
            container(
                text(count.to_string())
                    .size(12)
                    .color(p.count_color)
                    .font(Font {
                        weight: iced::font::Weight::Semibold,
                        ..Font::DEFAULT
                    }),
            )
            .width(25)
            .height(25)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(move |_| theme::surface(p.count_bg, Color::TRANSPARENT, 999.0)),
        );
    }
    button(
        container(content)
            .width(Length::Fill)
            .align_x(Alignment::Start),
    )
    .width(Length::Fill)
    .height(52)
    .padding([0, 13])
    .on_press(msg)
    .style(theme::nav_item_button(p, selected))
    .into()
}

#[allow(dead_code)]
fn _mono() -> Font {
    mono_font()
}

pub(crate) fn background_notice<'a>(
    state: &'a GuiState,
    base_screen: Screen,
) -> Option<Element<'a, AppMsg>> {
    let p = state.palette();
    let active_id = state.active_session_id.as_deref();

    let find_question = state
        .pending_questions
        .iter()
        .find(|q| !(base_screen == Screen::Agent && active_id == Some(q.session_id.as_str())));
    if let Some(question) = find_question {
        let sid = question.session_id.clone();
        let title = state
            .sessions
            .iter()
            .find(|s| s.id == sid)
            .map(|s| s.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "background session".to_string());
        return Some(
            container(
                row![
                    icons::icon("question", p.blue, 16.0),
                    text(format!("Question waiting in {title}"))
                        .size(12.5)
                        .color(p.ink)
                        .width(Length::Fill),
                    button(text("Open session →").size(12.0).color(p.accent_ink))
                        .padding([5, 11])
                        .on_press(AppMsg::SelectSession(sid))
                        .style(theme::primary_button(p)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding([8, 14])
            .width(Length::Fill)
            .style(move |_| theme::surface(p.card_bg, p.blue, 10.0))
            .into(),
        );
    }

    let find_permission = state.pending_permissions.iter().find(|perm| {
        !(base_screen == Screen::Agent && active_id == Some(perm.session_id.as_str()))
    });
    if let Some(permission) = find_permission {
        let sid = permission.session_id.clone();
        let title = state
            .sessions
            .iter()
            .find(|s| s.id == sid)
            .map(|s| s.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "background session".to_string());
        return Some(
            container(
                row![
                    icons::icon("shield", p.amber, 16.0),
                    text(format!(
                        "Permission required in {title}: {} ({})",
                        permission.permission,
                        permission.patterns.join(", ")
                    ))
                    .size(12.5)
                    .color(p.ink)
                    .width(Length::Fill),
                    button(text("Open session →").size(12.0).color(p.accent_ink))
                        .padding([5, 11])
                        .on_press(AppMsg::SelectSession(sid))
                        .style(theme::primary_button(p)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding([8, 14])
            .width(Length::Fill)
            .style(move |_| theme::surface(p.card_bg, p.amber, 10.0))
            .into(),
        );
    }
    None
}
