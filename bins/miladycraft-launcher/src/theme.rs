use std::f32::consts::PI;

use iced::gradient::{ColorStop, Linear};
use iced::widget::{Space, button, container, progress_bar, text, text_input};
use iced::{Background, Border, Color, Element, Font, Gradient, Length, Radians, Theme};

/// Embedded official Remilia Mincho display typeface (SIL OFL 1.1).
pub const EMBEDDED_REMILIA_MINCHO_OTF: &[u8] =
    include_bytes!("../../../assets/fonts/RemiliaMincho-Regular.otf");

/// Display / strip brand / primary CTA font (`Remilia Mincho`).
pub const FONT_MINCHO: Font = Font::with_name("Remilia Mincho");

// === RemiliaNET flush desktop tokens (zero shadows, crisp 1px borders, 4px grid) ===
pub const BG_BODY: Color = Color::from_rgb(0.910, 0.910, 0.910); // #E8E8E8
pub const BG_SURFACE_1: Color = Color::from_rgb(1.000, 1.000, 1.000); // #FFFFFF
pub const BG_SURFACE_2: Color = Color::from_rgb(0.961, 0.961, 0.961); // #F5F5F5
pub const BG_SURFACE_3: Color = Color::from_rgb(0.878, 0.878, 0.878); // #E0E0E0
pub const BG_RAIL: Color = Color::from_rgb(0.855, 0.855, 0.863); // #DADADC
pub const BG_TERMINAL: Color = Color::from_rgb(0.082, 0.094, 0.129); // #151821

pub const BORDER_LIGHT: Color = Color::from_rgb(0.816, 0.816, 0.824); // #D0D0D2
pub const BORDER_CONTROL: Color = Color::from_rgb(0.698, 0.698, 0.710); // #B2B2B5
pub const BORDER_CHROME: Color = Color::from_rgb(0.592, 0.592, 0.592); // #979797

pub const INK_STRONG: Color = Color::from_rgb(0.118, 0.133, 0.180); // #1E222E
pub const INK_PRIMARY: Color = Color::from_rgb(0.200, 0.200, 0.200); // #333333
pub const INK_SECONDARY: Color = Color::from_rgb(0.365, 0.388, 0.439); // #5D6370
pub const INK_MUTED: Color = Color::from_rgb(0.478, 0.498, 0.541); // #7A7F8A
pub const INK_ON_ACCENT: Color = Color::WHITE;
pub const INK_SILVER_BTN: Color = Color::from_rgb(0.122, 0.165, 0.173); // #1F2A2C

pub const REMILIA_NAVY: Color = Color::from_rgb(0.110, 0.153, 0.533); // #1C2788
pub const REMILIA_PINK: Color = Color::from_rgb(1.000, 0.251, 0.506); // #FF4081
pub const STATUS_SUCCESS: Color = Color::from_rgb(0.184, 0.541, 0.298); // #2F8A4C
pub const STATUS_DANGER: Color = Color::from_rgb(0.776, 0.176, 0.333); // #C62D55
pub const STATUS_WARNING: Color = Color::from_rgb(0.718, 0.475, 0.122); // #B7791F

// Terminal dark-well log colors
pub const LOG_INFO: Color = Color::from_rgb(0.84, 0.87, 0.93);
pub const LOG_MUTED: Color = Color::from_rgb(0.54, 0.59, 0.69);
pub const LOG_WARN: Color = Color::from_rgb(0.98, 0.76, 0.32);
pub const LOG_ERROR: Color = Color::from_rgb(0.98, 0.42, 0.48);

// Exact house PictoChat bar gradient: #F0F0F0 (top) -> #B1AFAF (bottom)
fn pictochat_bar_gradient() -> Background {
    Background::Gradient(Gradient::Linear(Linear::new(Radians(PI)).add_stops([
        ColorStop {
            offset: 0.0,
            color: Color::from_rgb(0.941, 0.941, 0.941), // #F0F0F0
        },
        ColorStop {
            offset: 1.0,
            color: Color::from_rgb(0.694, 0.686, 0.686), // #B1AFAF
        },
    ])))
}

fn cobalt_gradient(hover: bool) -> Background {
    let (hi, top, mid, bot) = if hover {
        (
            Color::from_rgb(0.620, 0.655, 0.945), // subtle gloss highlight
            Color::from_rgb(0.392, 0.443, 0.902), // #6471E6
            Color::from_rgb(0.208, 0.247, 0.612), // #353F9C
            Color::from_rgb(0.169, 0.204, 0.518), // #2B3484
        )
    } else {
        (
            Color::from_rgb(0.557, 0.592, 0.902), // #8E97E6 top inset gloss stand-in
            Color::from_rgb(0.231, 0.286, 0.780), // #3B49C7
            Color::from_rgb(0.153, 0.188, 0.514), // #273083
            Color::from_rgb(0.129, 0.161, 0.424), // #21296C
        )
    };
    Background::Gradient(Gradient::Linear(Linear::new(Radians(PI)).add_stops([
        ColorStop {
            offset: 0.0,
            color: hi,
        },
        ColorStop {
            offset: 0.05,
            color: top,
        },
        ColorStop {
            offset: 0.50,
            color: mid,
        },
        ColorStop {
            offset: 1.0,
            color: bot,
        },
    ])))
}

// Exact house silver button gradient: #F0F0F0 -> #C9C9C9 -> #7C7A7A
fn silver_gradient(hover: bool) -> Background {
    let (top, mid, bot) = if hover {
        (
            Color::from_rgb(0.941, 0.941, 0.941), // #F0F0F0
            Color::from_rgb(0.831, 0.827, 0.827), // #D4D3D3
            Color::from_rgb(0.584, 0.576, 0.576), // #959393
        )
    } else {
        (
            Color::from_rgb(0.941, 0.941, 0.941), // #F0F0F0
            Color::from_rgb(0.788, 0.788, 0.788), // #C9C9C9
            Color::from_rgb(0.486, 0.478, 0.478), // #7C7A7A
        )
    };
    Background::Gradient(Gradient::Linear(Linear::new(Radians(PI)).add_stops([
        ColorStop {
            offset: 0.0,
            color: top,
        },
        ColorStop {
            offset: 0.50,
            color: mid,
        },
        ColorStop {
            offset: 1.0,
            color: bot,
        },
    ])))
}

pub fn app_theme() -> Theme {
    Theme::custom(
        "RemiliaNET".to_owned(),
        iced::theme::Palette {
            background: BG_BODY,
            text: INK_PRIMARY,
            primary: REMILIA_NAVY,
            success: STATUS_SUCCESS,
            warning: STATUS_WARNING,
            danger: STATUS_DANGER,
        },
    )
}

/// Outer 1 px window chrome frame for the frameless desktop client.
pub fn window_frame_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_BODY)),
        border: Border {
            color: Color::from_rgb(0.46, 0.46, 0.48), // #75757A crisp chrome edge
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(INK_PRIMARY),
        ..Default::default()
    }
}

/// Flat `#E8E8E8` client body (flush inside OS window, radius 0).
pub fn body_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_BODY)),
        text_color: Some(INK_PRIMARY),
        ..Default::default()
    }
}

/// 30 px brushed-silver PictoChat top strip (paired with a 2 px `#979797` rule below).
pub fn strip_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(pictochat_bar_gradient()),
        text_color: Some(INK_STRONG),
        ..Default::default()
    }
}

/// 23 px brushed-silver PictoChat bottom status bar (paired with a 1 px `#979797` rule above).
pub fn statusbar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(pictochat_bar_gradient()),
        text_color: Some(INK_PRIMARY),
        ..Default::default()
    }
}

/// Solid 1 px or 2 px chrome divider rule (`#979797` or `#D0D0D2`).
pub fn rule_style(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Background::Color(color)),
        ..Default::default()
    }
}

pub fn h_rule<'a, M: 'a>(height: u32, color: Color) -> Element<'a, M> {
    container(Space::new())
        .style(rule_style(color))
        .width(Length::Fill)
        .height(height as f32)
        .into()
}

pub fn v_rule<'a, M: 'a>(width: u32, color: Color) -> Element<'a, M> {
    container(Space::new())
        .style(rule_style(color))
        .width(width as f32)
        .height(Length::Fill)
        .into()
}

/// Power Mode 200 px silver rail (radius 0).
pub fn rail_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_RAIL)),
        text_color: Some(INK_PRIMARY),
        ..Default::default()
    }
}

/// Clean white panel inside Power Mode or Options (radius 6, 1px border, zero shadow).
pub fn panel_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_SURFACE_1)),
        border: Border {
            color: BORDER_CONTROL,
            width: 1.0,
            radius: 6.0.into(),
        },
        text_color: Some(INK_PRIMARY),
        ..Default::default()
    }
}

/// Segmented control track (radius 4, 1px border).
pub fn segmented_track_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_SURFACE_3)),
        border: Border {
            color: BORDER_CONTROL,
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

/// Recessed dark terminal well for Minecraft logs (radius 4, 1px border).
pub fn console_box_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_TERMINAL)),
        border: Border {
            color: BORDER_CHROME,
            width: 1.0,
            radius: 4.0.into(),
        },
        text_color: Some(LOG_INFO),
        ..Default::default()
    }
}

/// Crisp 20 px RemiliaNET tag chip (radius 4, 1px border — used sparingly, e.g. `DEV`).
pub fn chip<'a, M: 'a>(label: &str, tint: Color) -> Element<'a, M> {
    container(text(label.to_owned()).size(10).color(tint))
        .style(move |_t: &Theme| container::Style {
            background: Some(Background::Color(Color { a: 0.14, ..tint })),
            border: Border {
                color: Color { a: 0.50, ..tint },
                width: 1.0,
                radius: 4.0.into(),
            },
            text_color: Some(tint),
            ..Default::default()
        })
        .padding([2, 6])
        .into()
}

/// Winamp Glossy Cobalt primary CTA (one per screen, radius 6, 1px border, zero shadow).
pub fn cobalt_cta_style(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => cobalt_gradient(true),
        button::Status::Pressed => Background::Color(Color::from_rgb(0.129, 0.161, 0.424)),
        button::Status::Disabled => Background::Color(Color::from_rgb(0.56, 0.59, 0.74)),
        button::Status::Active => cobalt_gradient(false),
    };
    button::Style {
        background: Some(bg),
        text_color: INK_ON_ACCENT,
        border: Border {
            color: Color::from_rgb(0.106, 0.137, 0.400),
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

/// House Glossy Silver button (radius 4, 1px border, `#1F2A2C` ink).
pub fn silver_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => silver_gradient(true),
        button::Status::Pressed => Background::Color(Color::from_rgb(0.65, 0.65, 0.66)),
        button::Status::Disabled => Background::Color(Color::from_rgb(0.86, 0.86, 0.87)),
        button::Status::Active => silver_gradient(false),
    };
    let ink = if matches!(status, button::Status::Disabled) {
        INK_MUTED
    } else {
        INK_SILVER_BTN
    };
    button::Style {
        background: Some(bg),
        text_color: ink,
        border: Border {
            color: Color::from_rgb(0.48, 0.48, 0.50),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

/// Brushed-silver window close button (vintage rose-silver hover tint, crisp `#1F2A2C` ink).
pub fn window_close_style(theme: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Hovered => button::Style {
            background: Some(Background::Gradient(Gradient::Linear(
                Linear::new(Radians(PI)).add_stops([
                    ColorStop {
                        offset: 0.0,
                        color: Color::from_rgb(0.980, 0.902, 0.918), // #FAE6EA
                    },
                    ColorStop {
                        offset: 0.50,
                        color: Color::from_rgb(0.902, 0.710, 0.749), // #E6B5BF
                    },
                    ColorStop {
                        offset: 1.0,
                        color: Color::from_rgb(0.741, 0.478, 0.533), // #BD7A88
                    },
                ]),
            ))),
            text_color: INK_SILVER_BTN,
            border: Border {
                color: Color::from_rgb(0.58, 0.34, 0.40),
                width: 1.0,
                radius: 4.0.into(),
            },
            ..Default::default()
        },
        button::Status::Pressed => button::Style {
            background: Some(Background::Color(Color::from_rgb(0.851, 0.604, 0.655))),
            text_color: INK_SILVER_BTN,
            border: Border {
                color: Color::from_rgb(0.52, 0.28, 0.34),
                width: 1.0,
                radius: 4.0.into(),
            },
            ..Default::default()
        },
        _ => silver_button_style(theme, status),
    }
}

/// Quiet destructive confirmation button (crimson outline/fill only on explicit confirm step).
pub fn danger_confirm_style(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.84, 0.22, 0.37),
        button::Status::Pressed => Color::from_rgb(0.62, 0.13, 0.25),
        button::Status::Disabled => Color::from_rgb(0.78, 0.58, 0.62),
        button::Status::Active => STATUS_DANGER,
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: INK_ON_ACCENT,
        border: Border {
            color: Color::from_rgb(0.55, 0.10, 0.21),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

/// Segmented / tab button (radius 4, 1px border).
pub fn tab_button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme: &Theme, status: button::Status| {
        if active {
            button::Style {
                background: Some(Background::Color(BG_SURFACE_1)),
                text_color: REMILIA_NAVY,
                border: Border {
                    color: REMILIA_NAVY,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            }
        } else {
            let bg = match status {
                button::Status::Hovered => Color::from_rgb(0.93, 0.93, 0.94),
                _ => Color::TRANSPARENT,
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: INK_SECONDARY,
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            }
        }
    }
}

/// Power Mode rail nav item (radius 4, 1px border).
pub fn nav_button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme: &Theme, status: button::Status| {
        if active {
            button::Style {
                background: Some(Background::Color(BG_SURFACE_1)),
                text_color: REMILIA_NAVY,
                border: Border {
                    color: REMILIA_NAVY,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            }
        } else {
            let bg = match status {
                button::Status::Hovered => Color::from_rgb(0.92, 0.92, 0.93),
                _ => Color::TRANSPARENT,
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: INK_PRIMARY,
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            }
        }
    }
}

/// Recessed input well (radius 4, 1px border).
pub fn input_style(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let (bg, border_color) = match status {
        text_input::Status::Focused { .. } => (BG_SURFACE_1, REMILIA_NAVY),
        text_input::Status::Hovered => (BG_SURFACE_1, BORDER_CHROME),
        _ => (BG_SURFACE_2, BORDER_CONTROL),
    };
    text_input::Style {
        background: Background::Color(bg),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 4.0.into(),
        },
        icon: INK_MUTED,
        placeholder: INK_MUTED,
        value: INK_STRONG,
        selection: Color::from_rgba(0.110, 0.153, 0.533, 0.22),
    }
}

/// Cobalt progress bar inside silver well (radius 4, 1px border).
pub fn progress_style(_theme: &Theme) -> progress_bar::Style {
    progress_bar::Style {
        background: Background::Color(BG_SURFACE_3),
        bar: cobalt_gradient(false),
        border: Border {
            color: BORDER_CHROME,
            width: 1.0,
            radius: 4.0.into(),
        },
    }
}

/// Formats the current local timestamp identically to RemiliaNET's PictoChat status bar
/// (`07 DEC 26 5:52PM` — no leading zero on hour).
pub fn format_remilianet_clock() -> String {
    let now = chrono::Local::now();
    let hour24 = now.format("%H").to_string().parse::<u32>().unwrap_or(12);
    let (hour12, ap) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        h => (h - 12, "PM"),
    };
    format!(
        "{} {hour12}:{}{ap}",
        now.format("%d %b %y").to_string().to_ascii_uppercase(),
        now.format("%M"),
    )
}
