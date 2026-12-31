use std::sync::OnceLock;

use iced::widget::{container, image, svg};
use iced::{Alignment, Color, Element, Length};

use crate::theme::Palette;

const LOGO_MARK_PNG: &[u8] = include_bytes!("../../../assets/home-logo-small.png");
const LOGO_MARK_WHITE_PNG: &[u8] = include_bytes!("../../../assets/home-logo-small_white.png");
const WORDMARK_SVG: &[u8] = include_bytes!("../../../assets/wordmark.svg");

const NAV_DASHBOARD: &[u8] = include_bytes!("../../../assets/navigation/dashboard.png");
const NAV_DASHBOARD_DARK: &[u8] = include_bytes!("../../../assets/navigation/dashboard_dark.png");
const NAV_DASHBOARD_WHITE: &[u8] = include_bytes!("../../../assets/navigation/dashboard_white.png");
const NAV_AGENT: &[u8] = include_bytes!("../../../assets/navigation/agent.png");
const NAV_AGENT_DARK: &[u8] = include_bytes!("../../../assets/navigation/agent_dark.png");
const NAV_AGENT_WHITE: &[u8] = include_bytes!("../../../assets/navigation/agent_white.png");
const NAV_TASKS: &[u8] = include_bytes!("../../../assets/navigation/tasks.png");
const NAV_TASKS_DARK: &[u8] = include_bytes!("../../../assets/navigation/tasks_dark.png");
const NAV_TASKS_WHITE: &[u8] = include_bytes!("../../../assets/navigation/tasks_white.png");
const NAV_LIBRARY: &[u8] = include_bytes!("../../../assets/navigation/library.png");
const NAV_LIBRARY_DARK: &[u8] = include_bytes!("../../../assets/navigation/library_dark.png");
const NAV_LIBRARY_WHITE: &[u8] = include_bytes!("../../../assets/navigation/library_white.png");
const NAV_PROJECTS: &[u8] = include_bytes!("../../../assets/navigation/projects.png");
const NAV_PROJECTS_DARK: &[u8] = include_bytes!("../../../assets/navigation/projects_dark.png");
const NAV_PROJECTS_WHITE: &[u8] = include_bytes!("../../../assets/navigation/projects_white.png");

static LOGO_HANDLE: OnceLock<image::Handle> = OnceLock::new();
static LOGO_WHITE_HANDLE: OnceLock<image::Handle> = OnceLock::new();
static NAV_HANDLES: [OnceLock<image::Handle>; 15] = [const { OnceLock::new() }; 15];

fn cached(slot: &'static OnceLock<image::Handle>, bytes: &'static [u8]) -> image::Handle {
    slot.get_or_init(|| image::Handle::from_bytes(bytes))
        .clone()
}

pub fn logo_handle() -> image::Handle {
    cached(&LOGO_HANDLE, LOGO_MARK_PNG)
}

pub fn logo_white_handle() -> image::Handle {
    cached(&LOGO_WHITE_HANDLE, LOGO_MARK_WHITE_PNG)
}

pub fn logo<'a, M: 'a>(dark: bool, size: f32) -> Element<'a, M> {
    let handle = if dark {
        logo_white_handle()
    } else {
        logo_handle()
    };
    image(handle).width(size).height(size).into()
}

pub fn wordmark<'a, M: 'a>(color: Color, width: f32) -> Element<'a, M> {
    let height = width * 129.001 / 720.002;
    svg::Svg::new(svg::Handle::from_memory(WORDMARK_SVG))
        .width(Length::Fixed(width))
        .height(Length::Fixed(height))
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

fn nav_icon<'a, M: 'a>(kind: &str, p: Palette, selected: bool, size: f32) -> Element<'a, M> {
    let (index, light, dark, white) = match kind {
        "dashboard" => (0, NAV_DASHBOARD, NAV_DASHBOARD_DARK, NAV_DASHBOARD_WHITE),
        "agent" => (1, NAV_AGENT, NAV_AGENT_DARK, NAV_AGENT_WHITE),
        "tasks" => (2, NAV_TASKS, NAV_TASKS_DARK, NAV_TASKS_WHITE),
        "library" => (3, NAV_LIBRARY, NAV_LIBRARY_DARK, NAV_LIBRARY_WHITE),
        _ => (4, NAV_PROJECTS, NAV_PROJECTS_DARK, NAV_PROJECTS_WHITE),
    };
    let bytes = if selected {
        white
    } else if p.dark {
        dark
    } else {
        light
    };
    image(cached(&NAV_HANDLES[index], bytes))
        .width(size)
        .height(size)
        .into()
}

pub fn nav_dashboard<'a, M: 'a>(p: Palette, selected: bool) -> Element<'a, M> {
    nav_icon("dashboard", p, selected, 40.0)
}

pub fn nav_agent<'a, M: 'a>(p: Palette, selected: bool) -> Element<'a, M> {
    nav_icon("agent", p, selected, 40.0)
}

pub fn nav_tasks<'a, M: 'a>(p: Palette, selected: bool) -> Element<'a, M> {
    nav_icon("tasks", p, selected, 40.0)
}

pub fn nav_library<'a, M: 'a>(p: Palette, selected: bool) -> Element<'a, M> {
    nav_icon("library", p, selected, 40.0)
}

pub fn nav_projects<'a, M: 'a>(p: Palette, selected: bool) -> Element<'a, M> {
    nav_icon("projects", p, selected, 40.0)
}

pub fn icon<'a, M: 'a>(name: &str, color: Color, size: f32) -> Element<'a, M> {
    let body = match name {
        "home" => {
            r##"<path d="m3 10 9-7 9 7v10a1 1 0 0 1-1 1h-5v-7H9v7H4a1 1 0 0 1-1-1z" fill="#000" stroke="none"/>"##
        }
        "search" => r##"<circle cx="10.8" cy="10.8" r="6.2"/><path d="m15.5 15.5 4.2 4.2"/>"##,
        "dashboard" => {
            r##"<rect x="3" y="3" width="8" height="8" rx="2"/><rect x="13" y="3" width="8" height="5" rx="2"/><rect x="13" y="10" width="8" height="11" rx="2"/><rect x="3" y="13" width="8" height="8" rx="2"/>"##
        }
        "agent" => {
            r##"<path d="M12 3v3m0 12v3M3 12h3m12 0h3M5.6 5.6l2.1 2.1m8.6 8.6 2.1 2.1m0-12.8-2.1 2.1m-8.6 8.6-2.1 2.1"/><circle cx="12" cy="12" r="4.2"/>"##
        }
        "tasks" => r##"<path d="M8 6h12M8 12h12M8 18h12M3.5 6h.01M3.5 12h.01M3.5 18h.01"/>"##,
        "library" => {
            r##"<path d="M4 5.5A2.5 2.5 0 0 1 6.5 3H20v17H6.5A2.5 2.5 0 0 1 4 17.5z"/><path d="M4 17.5A2.5 2.5 0 0 1 6.5 15H20M8 7h8"/>"##
        }
        "folder" => {
            r##"<path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"##
        }
        "file" => r##"<path d="M6 3h8l5 5v13H6z"/><path d="M14 3v5h5M9 13h7M9 17h7"/>"##,
        "branch" => {
            r##"<circle cx="6" cy="5" r="2"/><circle cx="18" cy="19" r="2"/><circle cx="6" cy="19" r="2"/><path d="M6 7v10m12 0v-2a6 6 0 0 0-6-6H8"/>"##
        }
        "clock" => r##"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3.5 2"/>"##,
        "arrow-right" => r##"<path d="M5 12h14m-6-6 6 6-6 6"/>"##,
        "settings" => {
            r##"<circle cx="12" cy="12" r="3"/><path d="m19.4 15 .1.1 1.1.9-1.2 2.1-1.3-.5a7.5 7.5 0 0 1-1.5.9l-.2 1.4h-2.4l-.3-1.4a7.5 7.5 0 0 1-1.5-.9l-1.3.5-1.2-2.1 1.1-.9a7 7 0 0 1 0-1.8l-1.1-.9 1.2-2.1 1.3.5a7.5 7.5 0 0 1 1.5-.9l.3-1.4h2.4l.2 1.4a7.5 7.5 0 0 1 1.5.9l1.3-.5 1.2 2.1-1.1.9a7 7 0 0 1-.1 1.7Z"/>"##
        }
        "search-tool" => {
            r##"<circle cx="10" cy="10" r="5.5"/><path d="m14.2 14.2 5.3 5.3M7.5 10h5M10 7.5v5"/>"##
        }
        "terminal" => r##"<path d="m4 6 6 6-6 6m8 0h8"/>"##,
        "read" => r##"<path d="M4 4h10l5 5v11H4z"/><path d="M14 4v5h5M8 13h7M8 16h7"/>"##,
        "edit" => r##"<path d="m4 16.5-.8 4.3 4.3-.8L19 8.5 15.5 5zM13.8 6.7l3.5 3.5"/>"##,
        "grid" => {
            r##"<rect x="4" y="4" width="7" height="7" rx="1"/><rect x="13" y="4" width="7" height="7" rx="1"/><rect x="4" y="13" width="7" height="7" rx="1"/><rect x="13" y="13" width="7" height="7" rx="1"/>"##
        }
        "close" => r##"<path d="m6 6 12 12M18 6 6 18"/>"##,
        "minimize" => r##"<path d="M5 12h14"/>"##,
        "maximize" => r##"<rect x="5" y="5" width="14" height="14" rx="1"/>"##,
        "restore" => r##"<path d="M8 8V5h11v11h-3M5 8h11v11H5z"/>"##,
        "chevron-left" => r##"<path d="m15 18-6-6 6-6"/>"##,
        "chevron-right" => r##"<path d="m9 18 6-6-6-6"/>"##,
        "chevron-up" => r##"<path d="m6 14 6-6 6 6"/>"##,
        "chevron-down" => r##"<path d="m6 10 6 6 6-6"/>"##,
        "plus" => r##"<path d="M12 5v14M5 12h14"/>"##,
        "spark" => {
            r##"<path d="m12 2 2.1 7.9L22 12l-7.9 2.1L12 22l-2.1-7.9L2 12l7.9-2.1z" fill="#000" stroke="none"/>"##
        }
        "send" => r##"<path d="M12 19V5m-6 6 6-6 6 6"/>"##,
        "clear" => r##"<path d="M4 7h16M10 11v6m4-6v6M6 7l1 13h10l1-13M9 7V4h6v3"/>"##,
        "check" => r##"<path d="m5 12 4 4L19 6"/>"##,
        "circle" => r##"<circle cx="12" cy="12" r="7"/>"##,
        "stop" => {
            r##"<rect x="7" y="7" width="10" height="10" rx="2" fill="#000" stroke="none"/>"##
        }
        "message" => r##"<rect x="4" y="5" width="16" height="14" rx="3"/><path d="M4 9h16"/>"##,
        "smartphone" => {
            r##"<rect x="7" y="2.5" width="10" height="19" rx="2.2"/><path d="M11 18.5h2"/>"##
        }
        "question" => {
            r##"<circle cx="12" cy="12" r="9"/><path d="M9.5 9.5a2.5 2.5 0 1 1 4 2c-.8.6-1.5 1.1-1.5 2.5"/><circle cx="12" cy="17.5" r=".8" fill="#000" stroke="none"/>"##
        }
        "shield" => r##"<path d="M12 3 5 6v6c0 4.5 3 7.7 7 9 4-1.3 7-4.5 7-9V6z"/>"##,
        "tool" => {
            r##"<path d="M14.7 6.3a4 4 0 0 0-5 5L4 17l3 3 5.7-5.7a4 4 0 0 0 5-5l-2.3 2.3-2.7-.7-.7-2.7z"/>"##
        }
        "book" => r##"<path d="M4 5a2 2 0 0 1 2-2h13v18H6a2 2 0 0 0-2 2z"/>"##,
        "refresh" => {
            r##"<path d="M20 11a8 8 0 0 0-14.9-3M4 5v4h4M4 13a8 8 0 0 0 14.9 3M20 19v-4h-4"/>"##
        }
        "sun" => {
            r##"<circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M4.9 4.9l1.4 1.4m11.4 11.4 1.4 1.4M2 12h2m16 0h2M4.9 19.1l1.4-1.4m11.4-11.4 1.4-1.4"/>"##
        }
        "moon" => r##"<path d="M20 14.5A8.5 8.5 0 0 1 9.5 4 8.5 8.5 0 1 0 20 14.5z"/>"##,
        "external" => {
            r##"<path d="M14 5h5v5m0-5-8 8M10 5H6a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-4"/>"##
        }
        "alert" => r##"<path d="M12 4 3 20h18zM12 10v4m0 3h.01"/>"##,
        "dot" => r##"<circle cx="12" cy="12" r="4" fill="#000" stroke="none"/>"##,
        _ => r##"<circle cx="12" cy="12" r="6"/>"##,
    };
    let svg_text = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"##
    );
    svg::Svg::new(svg::Handle::from_memory(svg_text.into_bytes()))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

/// Places an icon inside a fill-sized centered container so fixed-size buttons
/// keep the glyph at its intended size instead of stretching it to the button.
pub fn button_icon<'a, M: 'a>(name: &str, color: Color, size: f32) -> Element<'a, M> {
    container(icon(name, color, size))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .into()
}
