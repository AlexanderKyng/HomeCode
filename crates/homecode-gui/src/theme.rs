use iced::widget::{button, container, text_editor, text_input};
use iced::{Border, Color, Shadow, Vector};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub app_bg: Color,
    pub main_bg: Color,
    pub canvas: Color,
    pub panel: Color,
    pub soft: Color,
    pub card_bg: Color,
    pub nav_hover: Color,
    pub border: Color,
    pub ink: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_ink: Color,
    pub blue: Color,
    pub green: Color,
    pub amber: Color,
    pub red: Color,
    pub track: Color,
    pub code_bg: Color,
}

impl Palette {
    pub fn for_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Light => Self {
                app_bg: Color::from_rgb8(0xF5, 0xF5, 0xF7),
                main_bg: Color::from_rgb8(0xFA, 0xFA, 0xFB),
                canvas: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                panel: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                soft: Color::from_rgb8(0xF2, 0xF3, 0xF6),
                card_bg: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                nav_hover: Color::from_rgb8(0xE9, 0xE9, 0xEE),
                border: Color::from_rgb8(0xE7, 0xE9, 0xED),
                ink: Color::from_rgb8(0x17, 0x18, 0x1D),
                muted: Color::from_rgb8(0x74, 0x7A, 0x85),
                accent: Color::from_rgb8(0x29, 0x2B, 0x31),
                accent_ink: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                blue: Color::from_rgb8(0x00, 0x00, 0x91),
                green: Color::from_rgb8(0x1E, 0x9C, 0x64),
                amber: Color::from_rgb8(0xC7, 0x7D, 0x0A),
                red: Color::from_rgb8(0xC6, 0x28, 0x28),
                track: Color::from_rgb8(0xE0, 0xE2, 0xE6),
                code_bg: Color::from_rgb8(0xF4, 0xF5, 0xF8),
            },
            ColorScheme::Dark => Self {
                app_bg: Color::from_rgb8(0x2B, 0x2B, 0x2B),
                main_bg: Color::from_rgb8(0x1E, 0x1E, 0x1F),
                canvas: Color::from_rgb8(0x25, 0x25, 0x25),
                panel: Color::from_rgb8(0x2B, 0x2B, 0x2B),
                soft: Color::from_rgb8(0x2B, 0x2B, 0x2B),
                card_bg: Color::from_rgb8(0x25, 0x25, 0x25),
                nav_hover: Color::from_rgb8(0x36, 0x36, 0x36),
                border: Color::from_rgb8(0x38, 0x38, 0x38),
                ink: Color::from_rgb8(0xE0, 0xE0, 0xE0),
                muted: Color::from_rgb8(0xA6, 0xAB, 0xB4),
                accent: Color::from_rgb8(0x5D, 0x5D, 0x5D),
                accent_ink: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                blue: Color::from_rgb8(0x6D, 0x93, 0xEC),
                green: Color::from_rgb8(0x34, 0xD3, 0x99),
                amber: Color::from_rgb8(0xF5, 0x9E, 0x0B),
                red: Color::from_rgb8(0xF8, 0x71, 0x71),
                track: Color::from_rgb8(0x35, 0x35, 0x38),
                code_bg: Color::from_rgb8(0x18, 0x18, 0x1B),
            },
        }
    }
}

pub fn surface(bg: Color, border: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(bg.into()),
        border: Border {
            color: border,
            width: 1.0,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

pub fn card_shadow(bg: Color, border: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(bg.into()),
        border: Border {
            color: border,
            width: 1.0,
            radius: radius.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.06),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        },
        ..Default::default()
    }
}

pub fn plain_bg(bg: Color) -> container::Style {
    container::Style {
        background: Some(bg.into()),
        ..Default::default()
    }
}

pub fn pill_button(
    p: Palette,
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if active {
                    p.nav_hover
                } else if hovered {
                    p.soft
                } else {
                    Color::TRANSPARENT
                }
                .into(),
            ),
            text_color: if active { p.ink } else { p.muted },
            border: Border {
                color: if active { p.border } else { Color::TRANSPARENT },
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn primary_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let disabled = matches!(status, button::Status::Disabled);
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if disabled {
                    p.track
                } else if hovered {
                    Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.88)
                } else {
                    p.accent
                }
                .into(),
            ),
            text_color: if disabled { p.muted } else { p.accent_ink },
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn subtle_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(if hovered { p.nav_hover } else { p.soft }.into()),
            text_color: p.ink,
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn action_chip(
    bg: Color,
    fg: Color,
    border: Color,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if hovered {
                    Color::from_rgba(bg.r, bg.g, bg.b, 0.82)
                } else {
                    bg
                }
                .into(),
            ),
            text_color: fg,
            border: Border {
                color: border,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn composer_input(
    p: Palette,
) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style {
    move |_, _| text_input::Style {
        background: p.card_bg.into(),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 10.0.into(),
        },
        icon: p.muted,
        placeholder: p.muted,
        value: p.ink,
        selection: Color::from_rgba(p.blue.r, p.blue.g, p.blue.b, 0.25),
    }
}

pub fn composer_editor(
    p: Palette,
) -> impl Fn(&iced::Theme, text_editor::Status) -> text_editor::Style {
    move |_, status| {
        let focused = matches!(status, text_editor::Status::Focused);
        text_editor::Style {
            background: p.card_bg.into(),
            border: Border {
                color: if focused {
                    p.border
                } else {
                    Color::TRANSPARENT
                },
                width: if focused { 1.0 } else { 0.0 },
                radius: 10.0.into(),
            },
            icon: p.muted,
            placeholder: p.muted,
            value: p.ink,
            selection: Color::from_rgba(p.blue.r, p.blue.g, p.blue.b, 0.25),
        }
    }
}

pub fn search_input(p: Palette) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused);
        text_input::Style {
            background: p.soft.into(),
            border: Border {
                color: if focused { p.blue } else { p.border },
                width: 1.0,
                radius: 8.0.into(),
            },
            icon: p.muted,
            placeholder: p.muted,
            value: p.ink,
            selection: Color::from_rgba(p.blue.r, p.blue.g, p.blue.b, 0.25),
        }
    }
}
