pub(crate) mod agent;
pub(crate) mod components;
pub(crate) mod dashboard;
pub(crate) mod library;
pub(crate) mod new_session;
pub(crate) mod settings;
pub(crate) mod shell;

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length, Padding};

use crate::app::{AppMsg, GuiState, Screen, SettingsTab};
use crate::theme;

pub(crate) fn root(state: &GuiState) -> Element<'_, AppMsg> {
    let p = state.palette();
    if let Some(err) = &state.init_error {
        return container(
            column![
                text("HomeCode failed to initialize").size(22).color(p.red),
                text(err).size(14).color(p.ink),
            ]
            .spacing(10),
        )
        .center(Length::Fill)
        .style(move |_| theme::plain_bg(p.app_bg))
        .into();
    }

    let base_screen = if state.screen == Screen::Settings {
        Screen::Dashboard
    } else {
        state.screen
    };
    let left_width = left_width(state);
    let right_width = right_width(state, base_screen);

    let topbar = shell::topbar(state);
    let mut body = row![].spacing(0).height(Length::Fill).width(Length::Fill);
    body = body.push(shell::left_sidebar(state, left_width, base_screen));

    let center: Element<'_, AppMsg> = match base_screen {
        Screen::NewSession => new_session::view(state),
        Screen::Dashboard => dashboard::view(state, state.window_width - left_width - 16.0),
        Screen::Agent => agent::view(state),
        Screen::Library => library::view(state),
        Screen::Settings => dashboard::view(state, state.window_width - left_width - 16.0),
    };
    let main_margin = Padding {
        top: 2.0,
        right: 8.0,
        bottom: 10.0,
        left: 0.0,
    };
    let center_box = container(
        container(center)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| {
                if base_screen == Screen::NewSession {
                    theme::surface(p.new_bg, p.border, 20.0)
                } else if base_screen == Screen::Library {
                    theme::surface(p.main_bg, p.border, 20.0)
                } else {
                    theme::main_surface(p)
                }
            }),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(main_margin);
    body = body.push(center_box);

    if base_screen == Screen::Agent && state.right_open {
        body = body.push(agent::task_context(state, right_width));
    } else if base_screen == Screen::Dashboard {
        body = body.push(dashboard::status_panel(state, right_width));
    }

    let mut layout = column![topbar]
        .spacing(0)
        .height(Length::Fill)
        .width(Length::Fill);
    if let Some(notice) = shell::background_notice(state, base_screen) {
        layout = layout.push(notice);
    }
    layout = layout.push(body);
    let mut content: Element<'_, AppMsg> = layout.into();

    if state.settings_open || state.screen == Screen::Settings {
        let tab = if state.screen == Screen::Settings {
            SettingsTab::General
        } else {
            state.settings_tab
        };
        content = iced::widget::stack![
            content,
            container(settings::popup(state, tab))
                .width(Length::Fill)
                .height(Length::Fill)
                .center(Length::Fill)
                .style(move |_| theme::scrim_rounded(p, 14.0)),
        ]
        .into();
    }

    let surface: Element<'_, AppMsg> = container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| theme::window_surface(p, 14.0))
        .into();

    iced::widget::stack![surface, resize_handles()].into()
}

fn resize_handle(
    direction: iced::window::Direction,
    width: Length,
    height: Length,
) -> Element<'static, AppMsg> {
    iced::widget::mouse_area(iced::widget::Space::new().width(width).height(height))
        .on_press(AppMsg::ResizeWindow(direction))
        .into()
}

fn resize_handles() -> Element<'static, AppMsg> {
    use iced::window::Direction;
    const EDGE: f32 = 8.0;
    const CORNER: f32 = 14.0;

    let top = row![
        resize_handle(
            Direction::NorthWest,
            Length::Fixed(CORNER),
            Length::Fixed(EDGE)
        ),
        resize_handle(Direction::North, Length::Fill, Length::Fixed(EDGE)),
        resize_handle(
            Direction::NorthEast,
            Length::Fixed(CORNER),
            Length::Fixed(EDGE)
        ),
    ]
    .height(Length::Fixed(EDGE));

    let middle = row![
        resize_handle(Direction::West, Length::Fixed(EDGE), Length::Fill),
        iced::widget::Space::new()
            .width(Length::Fill)
            .height(Length::Fill),
        resize_handle(Direction::East, Length::Fixed(EDGE), Length::Fill),
    ]
    .height(Length::Fill);

    let bottom = row![
        resize_handle(
            Direction::SouthWest,
            Length::Fixed(CORNER),
            Length::Fixed(EDGE)
        ),
        resize_handle(Direction::South, Length::Fill, Length::Fixed(EDGE)),
        resize_handle(
            Direction::SouthEast,
            Length::Fixed(CORNER),
            Length::Fixed(EDGE)
        ),
    ]
    .height(Length::Fixed(EDGE));

    column![top, middle, bottom]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

pub(crate) fn left_width(state: &GuiState) -> f32 {
    if !state.left_open {
        64.0
    } else if state.window_width <= 1120.0 {
        240.0
    } else {
        280.0
    }
}

pub(crate) fn right_width(state: &GuiState, _screen: Screen) -> f32 {
    if !state.right_open {
        0.0
    } else if state.window_width <= 1450.0 {
        367.0
    } else {
        417.0
    }
}

pub(crate) fn main_content_width(state: &GuiState, screen: Screen) -> f32 {
    let left = left_width(state);
    let right = if screen == Screen::Agent || screen == Screen::Dashboard {
        right_width(state, screen)
    } else {
        0.0
    };
    (state.window_width - left - right - 16.0).max(320.0)
}

pub(crate) fn vcenter<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .into()
}

pub(crate) fn vstart<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Start)
        .align_y(Alignment::Center)
        .into()
}

pub(crate) fn horizontal_space() -> iced::widget::Space {
    iced::widget::space::horizontal()
}

pub(crate) fn vertical_space() -> iced::widget::Space {
    iced::widget::space::vertical()
}
