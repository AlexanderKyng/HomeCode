use iced::widget::{column, container};
use iced::{Alignment, Element, Length, Padding};

use crate::app::{AppMsg, GuiState};
use crate::icons;
use crate::views::components;
use crate::views::vertical_space;

pub(crate) fn view<'a>(state: &'a GuiState) -> Element<'a, AppMsg> {
    let p = state.palette();
    let content_width = (crate::views::main_content_width(state, crate::app::Screen::NewSession)
        - 48.0)
        .clamp(300.0, 720.0);
    let available_height = (state.window_height - 66.0 - 10.0).max(400.0);
    let top_pad = (available_height * 0.25375).max(32.0);

    let mut content = column![
        icons::wordmark(p.new_ink, content_width),
        vertical_space().height(32),
        container(components::new_session_composer(state, p))
            .width(Length::Fill)
            .padding(0),
    ]
    .spacing(0)
    .width(Length::Fixed(content_width))
    .align_x(Alignment::Center);

    if let Some(err) = &state.error_banner {
        let _ = err;
        content = content.push(vertical_space().height(12));
        content = content.push(components::error_banner(state, p, content_width));
    }

    let body = column![
        vertical_space().height(top_pad),
        container(content)
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .padding(0),
    ]
    .spacing(0)
    .width(Length::Fill)
    .height(Length::Fill);

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: 24.0,
            bottom: 0.0,
            left: 24.0,
        })
        .style(move |_| crate::theme::plain_bg(p.new_bg))
        .into()
}
