use iced::widget::{column, container, row, scrollable, text};
use iced::{Alignment, Color, Element, Font, Length, Padding};

use crate::app::{AppMsg, GuiState, heading_font, mono_font};
use crate::icons;
use crate::theme;
use crate::views::horizontal_space;

pub(crate) fn view<'a>(state: &'a GuiState) -> Element<'a, AppMsg> {
    let p = state.palette();

    let mut col = column![
        column![
            text("Library")
                .size(32.0)
                .color(p.ink)
                .font(heading_font(iced::font::Weight::Black)),
            text("Agents, skills, native tools, and detected companions")
                .size(17.0)
                .color(p.muted),
        ]
        .spacing(4),
    ]
    .spacing(18)
    .padding(Padding {
        top: 22.0,
        right: 22.0,
        bottom: 28.0,
        left: 22.0,
    })
    .width(Length::Fill);

    if let Some(engine) = &state.engine {
        let tools = engine.tools.all();
        let skills = engine.skills.list();
        let commands = engine.commands.list();
        let agents = engine.agents.list();
        let hg = engine.companions.homegrep.is_available();
        let hm = engine.companions.homemem.is_available();

        let card = |title: String,
                    subtitle: String,
                    body: String,
                    p: crate::theme::Palette|
         -> Element<'a, AppMsg> {
            container(
                column![
                    row![
                        text(title)
                            .size(17.0)
                            .color(p.ink)
                            .font(heading_font(iced::font::Weight::Bold)),
                        horizontal_space(),
                        text(subtitle).size(13.5).color(p.muted).font(mono_font()),
                    ]
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                    text(body).size(14.5).color(p.muted),
                ]
                .spacing(8)
                .width(Length::Fill),
            )
            .padding(15)
            .width(Length::Fill)
            .style(move |_| theme::surface(p.card_bg, p.border, 18.0))
            .into()
        };

        col = col.push(card(
            "Native tools".to_string(),
            tools.len().to_string(),
            tools
                .iter()
                .map(|t| t.id().to_string())
                .collect::<Vec<_>>()
                .join(" · "),
            p,
        ));
        col = col.push(card(
            "Loaded skills".to_string(),
            skills.len().to_string(),
            if skills.is_empty() {
                "No workspace skills found".to_string()
            } else {
                skills
                    .iter()
                    .map(|s| s.name.clone())
                    .collect::<Vec<_>>()
                    .join(" · ")
            },
            p,
        ));
        col = col.push(card(
            "Slash commands".to_string(),
            commands.len().to_string(),
            if commands.is_empty() {
                "Built-in engine ready".to_string()
            } else {
                commands
                    .iter()
                    .map(|c| format!("/{}", c.name))
                    .collect::<Vec<_>>()
                    .join(" · ")
            },
            p,
        ));
        col = col.push(card(
            "Agents".to_string(),
            agents.len().to_string(),
            agents
                .iter()
                .filter(|a| !a.hidden)
                .map(|a| a.name.clone())
                .collect::<Vec<_>>()
                .join(" · "),
            p,
        ));
        col = col.push(card(
            "Companions".to_string(),
            format!("{} / 2", usize::from(hg) + usize::from(hm)),
            format!(
                "HomeGrep: {} · HomeMem: {}",
                if hg { "available" } else { "not detected" },
                if hm { "available" } else { "not detected" }
            ),
            p,
        ));
    } else {
        col = col.push(
            container(
                row![
                    icons::icon("clock", p.muted, 18.0),
                    text("Loading engine capabilities...")
                        .size(13.0)
                        .color(p.muted),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding(15)
            .width(Length::Fill)
            .style(move |_| theme::surface(p.card_bg, p.border, 18.0)),
        );
    }

    let _ = Color::WHITE;
    let _ = Font::default();
    scrollable(container(col).width(Length::Fill).height(Length::Shrink))
        .height(Length::Fill)
        .width(Length::Fill)
        .style(theme::thin_scrollable(p))
        .into()
}
