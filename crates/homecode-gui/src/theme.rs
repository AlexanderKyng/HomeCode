use iced::widget::{
    button, container, pick_list, progress_bar, scrollable, text_editor, text_input, toggler,
};
use iced::{Background, Border, Color, Shadow, Vector};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    #[default]
    Auto,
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
    pub search_bg: Color,
    pub button_bg: Color,
    pub count_bg: Color,
    pub count_color: Color,
    pub icon_color: Color,
    pub ring_fill: Color,
    pub ring_track: Color,
    pub dashboard_hover: Color,
    pub input_border: Color,
    pub submit_disabled: Color,
    pub new_bg: Color,
    pub new_surface: Color,
    pub new_border: Color,
    pub new_ink: Color,
    pub new_muted: Color,
    pub new_submit: Color,
    pub new_submit_disabled: Color,
    pub overlay: Color,
    pub danger_hover: Color,
    pub dark: bool,
}

impl Palette {
    pub fn for_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Auto | ColorScheme::Light => Self {
                app_bg: Color::from_rgb8(0xFA, 0xFA, 0xFA),
                main_bg: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                canvas: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                panel: Color::from_rgb8(0xF5, 0xF5, 0xF7),
                soft: Color::from_rgb8(0xF5, 0xF5, 0xF7),
                card_bg: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                nav_hover: Color::from_rgb8(0xE9, 0xE9, 0xEE),
                border: Color::from_rgb8(0xE7, 0xE9, 0xED),
                ink: Color::from_rgb8(0x17, 0x18, 0x1D),
                muted: Color::from_rgb8(0x85, 0x8B, 0x96),
                accent: Color::from_rgb8(0x2F, 0x2F, 0x2F),
                accent_ink: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                blue: Color::from_rgb8(0x00, 0x00, 0x91),
                green: Color::from_rgb8(0x1E, 0x9C, 0x64),
                amber: Color::from_rgb8(0xAD, 0x6B, 0x00),
                red: Color::from_rgb8(0xC8, 0x3B, 0x3B),
                track: Color::from_rgb8(0xE0, 0xE2, 0xE6),
                code_bg: Color::from_rgb8(0xF5, 0xF5, 0xF7),
                search_bg: Color::from_rgb8(0xF7, 0xF7, 0xF9),
                button_bg: Color::from_rgb8(0x29, 0x2B, 0x31),
                count_bg: Color::from_rgb8(0xE9, 0xEB, 0xEF),
                count_color: Color::from_rgb8(0x42, 0x47, 0x51),
                icon_color: Color::from_rgb8(0x34, 0x38, 0x40),
                ring_fill: Color::from_rgb8(0x19, 0x1A, 0x1F),
                ring_track: Color::from_rgb8(0xDF, 0xE1, 0xE5),
                dashboard_hover: Color::from_rgb8(0xFA, 0xFA, 0xFA),
                input_border: Color::from_rgb8(0xB9, 0xBD, 0xC7),
                submit_disabled: Color::from_rgb8(0xA5, 0xA7, 0xAD),
                new_bg: Color::from_rgb8(0xFF, 0xFF, 0xFF),
                new_surface: Color::from_rgb8(0xF5, 0xF5, 0xF7),
                new_border: Color::from_rgb8(0xDF, 0xE2, 0xE7),
                new_ink: Color::from_rgb8(0x17, 0x18, 0x1C),
                new_muted: Color::from_rgb8(0x85, 0x89, 0x94),
                new_submit: Color::from_rgb8(0x2F, 0x2F, 0x2F),
                new_submit_disabled: Color::from_rgb8(0xA5, 0xA7, 0xAD),
                overlay: Color::from_rgba(22.0 / 255.0, 24.0 / 255.0, 29.0 / 255.0, 0.24),
                danger_hover: Color::from_rgb8(0xC8, 0x3B, 0x3B),
                dark: false,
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
                amber: Color::from_rgb8(0xE0, 0xAD, 0x5B),
                red: Color::from_rgb8(0xF8, 0x71, 0x71),
                track: Color::from_rgb8(0x25, 0x25, 0x25),
                code_bg: Color::from_rgb8(0x25, 0x25, 0x25),
                search_bg: Color::from_rgb8(0x2B, 0x2B, 0x2B),
                button_bg: Color::from_rgb8(0x5D, 0x5D, 0x5D),
                count_bg: Color::from_rgb8(0x25, 0x25, 0x25),
                count_color: Color::from_rgb8(0xE0, 0xE0, 0xE0),
                icon_color: Color::from_rgb8(0xE2, 0xE4, 0xE9),
                ring_fill: Color::from_rgb8(0xE0, 0xE0, 0xE0),
                ring_track: Color::from_rgb8(0x25, 0x25, 0x25),
                dashboard_hover: Color::from_rgb8(0x30, 0x30, 0x30),
                input_border: Color::from_rgb8(0x5A, 0x5C, 0x63),
                submit_disabled: Color::from_rgb8(0x25, 0x25, 0x25),
                new_bg: Color::from_rgb8(0x25, 0x25, 0x25),
                new_surface: Color::from_rgb8(0x2B, 0x2B, 0x2B),
                new_border: Color::from_rgb8(0x38, 0x38, 0x38),
                new_ink: Color::from_rgb8(0xE0, 0xE0, 0xE0),
                new_muted: Color::from_rgb8(0xA6, 0xAB, 0xB4),
                new_submit: Color::from_rgb8(0x5D, 0x5D, 0x5D),
                new_submit_disabled: Color::from_rgb8(0x25, 0x25, 0x25),
                overlay: Color::from_rgba(0.0, 0.0, 0.0, 0.42),
                danger_hover: Color::from_rgb8(0xC8, 0x3B, 0x3B),
                dark: true,
            },
        }
    }
}

pub fn window_surface(p: Palette, radius: f32) -> container::Style {
    container::Style {
        background: Some(p.app_bg.into()),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

pub fn scrim_rounded(p: Palette, radius: f32) -> container::Style {
    container::Style {
        background: Some(p.overlay.into()),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: radius.into(),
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

pub fn main_surface(p: Palette) -> container::Style {
    container::Style {
        background: Some(p.main_bg.into()),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 20.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba8(24, 27, 35, if p.dark { 28.0 / 255.0 } else { 20.0 / 255.0 }),
            offset: Vector::new(0.0, 8.0),
            blur_radius: 28.0,
        },
        ..Default::default()
    }
}

pub fn composer_surface(p: Palette) -> container::Style {
    container::Style {
        background: Some(p.panel.into()),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 17.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba8(24, 27, 35, if p.dark { 80.0 / 255.0 } else { 32.0 / 255.0 }),
            offset: Vector::new(0.0, 8.0),
            blur_radius: 26.0,
        },
        ..Default::default()
    }
}

pub fn modal_surface(p: Palette) -> container::Style {
    container::Style {
        background: Some(p.panel.into()),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 18.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.24),
            offset: Vector::new(0.0, 24.0),
            blur_radius: 80.0,
        },
        ..Default::default()
    }
}

pub fn transparent_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if hovered {
                Some(p.nav_hover.into())
            } else {
                None
            },
            text_color: p.ink,
            border: Border {
                radius: 8.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn icon_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if hovered {
                Some(p.nav_hover.into())
            } else {
                None
            },
            text_color: p.icon_color,
            border: Border {
                radius: 10.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn small_icon_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if hovered {
                Some(p.nav_hover.into())
            } else {
                None
            },
            text_color: p.muted,
            border: Border {
                radius: 8.0.into(),
                ..Default::default()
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
        let disabled = matches!(status, button::Status::Disabled);
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if disabled {
                    p.soft
                } else if hovered {
                    p.nav_hover
                } else {
                    p.soft
                }
                .into(),
            ),
            text_color: if disabled { p.muted } else { p.ink },
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 9.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn pill_button(
    p: Palette,
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if active {
                Some(p.accent.into())
            } else if hovered {
                Some(p.nav_hover.into())
            } else {
                None
            },
            text_color: if active {
                p.accent_ink
            } else if hovered {
                p.ink
            } else {
                p.muted
            },
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 12.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn nav_item_button(
    p: Palette,
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if active {
                Some(p.accent.into())
            } else if hovered {
                Some(p.nav_hover.into())
            } else {
                None
            },
            text_color: if active {
                Color::from_rgb8(0xFB, 0xFB, 0xFB)
            } else {
                p.ink
            },
            border: Border {
                radius: 13.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn dashboard_row_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(if hovered { p.dashboard_hover } else { p.canvas }.into()),
            text_color: p.ink,
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 12.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn section_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(if hovered { p.nav_hover } else { p.panel }.into()),
            text_color: p.ink,
            border: Border {
                radius: 8.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn send_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let disabled = matches!(status, button::Status::Disabled);
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if hovered && !disabled {
                    Color::from_rgba(
                        p.button_bg.r + 0.08,
                        p.button_bg.g + 0.08,
                        p.button_bg.b + 0.08,
                        1.0,
                    )
                } else {
                    p.button_bg
                }
                .into(),
            ),
            text_color: Color::WHITE,
            border: Border {
                radius: 12.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn new_session_send_button(
    p: Palette,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let disabled = matches!(status, button::Status::Disabled);
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                if disabled {
                    p.new_submit_disabled
                } else if hovered {
                    Color::from_rgba(
                        p.new_submit.r + 0.08,
                        p.new_submit.g + 0.08,
                        p.new_submit.b + 0.08,
                        1.0,
                    )
                } else {
                    p.new_submit
                }
                .into(),
            ),
            text_color: Color::WHITE,
            border: Border {
                radius: 10.0.into(),
                ..Default::default()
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
                radius: 9.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn composer_editor(
    p: Palette,
) -> impl Fn(&iced::Theme, text_editor::Status) -> text_editor::Style {
    move |_, _| text_editor::Style {
        background: Color::TRANSPARENT.into(),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 10.0.into(),
        },
        placeholder: p.muted,
        value: p.ink,
        selection: Color::from_rgba(p.blue.r, p.blue.g, p.blue.b, 0.25),
    }
}

pub fn composer_editor_new(
    p: Palette,
) -> impl Fn(&iced::Theme, text_editor::Status) -> text_editor::Style {
    move |_, _| text_editor::Style {
        background: Color::TRANSPARENT.into(),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 0.0.into(),
        },
        placeholder: p.new_muted,
        value: p.new_ink,
        selection: Color::from_rgba(p.blue.r, p.blue.g, p.blue.b, 0.25),
    }
}

pub fn search_input(p: Palette) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused { .. });
        text_input::Style {
            background: Color::TRANSPARENT.into(),
            border: Border {
                color: if focused { p.blue } else { Color::TRANSPARENT },
                width: 0.0,
                radius: 0.0.into(),
            },
            icon: p.muted,
            placeholder: p.muted,
            value: p.ink,
            selection: Color::from_rgba(p.blue.r, p.blue.g, p.blue.b, 0.25),
        }
    }
}

pub fn field_input(p: Palette) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused { .. });
        text_input::Style {
            background: p.canvas.into(),
            border: Border {
                color: if focused { p.input_border } else { p.border },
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

pub fn pick_list_style(p: Palette) -> impl Fn(&iced::Theme, pick_list::Status) -> pick_list::Style {
    move |_, status| {
        let (opened, hovered) = match status {
            pick_list::Status::Opened { .. } => (true, true),
            pick_list::Status::Hovered => (false, true),
            pick_list::Status::Active => (false, false),
        };
        let bg = if opened || hovered {
            Color::from_rgba(
                (p.accent.r + 0.1).min(1.0),
                (p.accent.g + 0.1).min(1.0),
                (p.accent.b + 0.1).min(1.0),
                1.0,
            )
        } else {
            p.accent
        };
        pick_list::Style {
            text_color: p.accent_ink,
            placeholder_color: Color::from_rgba(
                p.accent_ink.r,
                p.accent_ink.g,
                p.accent_ink.b,
                0.72,
            ),
            handle_color: p.accent_ink,
            background: bg.into(),
            border: Border {
                color: p.accent,
                width: 1.0,
                radius: 8.0.into(),
            },
        }
    }
}

pub fn pick_list_menu_style(
    p: Palette,
) -> impl Fn(&iced::Theme) -> iced::widget::overlay::menu::Style {
    move |_| iced::widget::overlay::menu::Style {
        background: p.canvas.into(),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 8.0.into(),
        },
        text_color: p.ink,
        selected_text_color: p.accent_ink,
        selected_background: p.accent.into(),
        shadow: iced::Shadow::default(),
    }
}

pub fn toggler_style(p: Palette) -> impl Fn(&iced::Theme, toggler::Status) -> toggler::Style {
    move |_, status| {
        let (is_toggled, hovered) = match status {
            toggler::Status::Active { is_toggled } => (is_toggled, false),
            toggler::Status::Hovered { is_toggled } => (is_toggled, true),
            toggler::Status::Disabled { is_toggled } => (is_toggled, false),
        };
        toggler::Style {
            background: if is_toggled { p.accent } else { p.canvas }.into(),
            background_border_width: 1.0,
            background_border_color: if is_toggled { p.accent } else { p.border },
            foreground: if hovered {
                Color::from_rgb8(0xF2, 0xF2, 0xF2)
            } else {
                Color::WHITE
            }
            .into(),
            foreground_border_width: 0.0,
            foreground_border_color: Color::TRANSPARENT,
            text_color: None,
            border_radius: None,
            padding_ratio: 0.2,
        }
    }
}

pub fn progress_bar_style(p: Palette) -> impl Fn(&iced::Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: p.ring_track.into(),
        bar: p.ring_fill.into(),
        border: Border {
            radius: 999.0.into(),
            ..Default::default()
        },
    }
}

pub fn scrollable_style(
    p: Palette,
    thumb_visible: bool,
) -> impl Fn(&iced::Theme, scrollable::Status) -> scrollable::Style {
    move |_, _| scrollable::Style {
        container: container::Style::default(),
        vertical_rail: scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller {
                background: if thumb_visible {
                    Color::from_rgba8(142, 148, 159, 97.0 / 255.0)
                } else {
                    Color::TRANSPARENT
                }
                .into(),
                border: Border {
                    radius: 999.0.into(),
                    ..Default::default()
                },
            },
        },
        horizontal_rail: scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller {
                background: Color::TRANSPARENT.into(),
                border: Border::default(),
            },
        },
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: Color::TRANSPARENT.into(),
            border: Border::default(),
            shadow: iced::Shadow::default(),
            icon: p.muted,
        },
    }
}

pub fn thin_scrollable(
    p: Palette,
) -> impl Fn(&iced::Theme, scrollable::Status) -> scrollable::Style {
    scrollable_style(p, true)
}

pub fn text_button(p: Palette) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: None,
            text_color: if hovered { p.ink } else { p.muted },
            border: Border::default(),
            ..Default::default()
        }
    }
}

pub fn dark_backdrop() -> impl Fn(&iced::Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Color::from_rgba(22.0 / 255.0, 24.0 / 255.0, 29.0 / 255.0, 0.24).into()),
        ..Default::default()
    }
}

pub fn scrim(p: Palette) -> container::Style {
    container::Style {
        background: Some(Background::Color(p.overlay)),
        ..Default::default()
    }
}
