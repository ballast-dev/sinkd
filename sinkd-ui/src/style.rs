//! Colors and widget styles. Everything is dark; there is no light variant.

use iced::theme::Palette;
use iced::widget::{button, container, rule, text_input};
use iced::{border, color, font, Background, Border, Color, Font, Shadow, Theme, Vector};

pub const BG: Color = color!(0x111517);
pub const PANE: Color = color!(0x0d1113);
pub const SIDEBAR: Color = color!(0x0d1113);
pub const CARD: Color = color!(0x181d20);
pub const FIELD: Color = color!(0x0d1113);
pub const LINE: Color = color!(0x5f6f73);
pub const HOVER: Color = color!(0x20272a);
pub const TEXT: Color = color!(0xe4eeeb);
pub const MUTED: Color = color!(0x9fb0b2);
pub const FAINT: Color = color!(0x84959a);
pub const ACCENT: Color = color!(0x7fe3d6);
pub const ON_ACCENT: Color = color!(0x052229);
pub const FOLDER: Color = color!(0x9fb0b2);
pub const SUCCESS: Color = color!(0x7bd08a);
pub const DANGER: Color = color!(0xf28b82);
pub const WARNING: Color = color!(0xf2c38b);

pub const BOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..Font::DEFAULT
};

pub const WORDMARK: Font = Font {
    family: font::Family::Name("moonhouse"),
    ..Font::DEFAULT
};

const RADIUS: f32 = 6.0;

pub fn theme() -> Theme {
    Theme::custom(
        "sinkd",
        Palette {
            background: BG,
            text: TEXT,
            primary: ACCENT,
            success: SUCCESS,
            warning: WARNING,
            danger: DANGER,
        },
    )
}

pub fn alpha(color: Color, a: f32) -> Color {
    Color { a, ..color }
}

fn fill(color: Color, text: Color) -> container::Style {
    container::Style {
        background: Some(color.into()),
        text_color: Some(text),
        ..container::Style::default()
    }
}

pub fn main(_: &Theme) -> container::Style {
    fill(BG, TEXT)
}

pub fn pane(active: bool) -> impl Fn(&Theme) -> container::Style {
    let tone = if active { BG } else { PANE };
    move |_| fill(tone, TEXT)
}

pub fn bar(_: &Theme) -> container::Style {
    fill(SIDEBAR, MUTED)
}

pub fn card(_: &Theme) -> container::Style {
    container::Style {
        border: Border {
            color: LINE,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..fill(CARD, TEXT)
    }
}

pub fn tip(_: &Theme) -> container::Style {
    container::Style {
        border: Border {
            color: LINE,
            width: 1.0,
            radius: RADIUS.into(),
        },
        shadow: Shadow {
            color: alpha(Color::BLACK, 0.4),
            offset: Vector::new(0.0, 2.0),
            blur_radius: 8.0,
        },
        ..fill(CARD, TEXT)
    }
}

pub fn banner(tone: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        border: Border {
            color: alpha(tone, 0.5),
            width: 1.0,
            radius: RADIUS.into(),
        },
        ..fill(alpha(tone, 0.12), TEXT)
    }
}

pub fn pill(tone: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let a = match status {
            button::Status::Hovered | button::Status::Pressed => 0.22,
            _ => 0.14,
        };
        button::Style {
            background: Some(alpha(tone, a).into()),
            text_color: TEXT,
            border: border::rounded(999),
            ..button::Style::default()
        }
    }
}

pub fn dot(tone: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        border: border::rounded(999),
        ..fill(tone, tone)
    }
}

pub fn divider(_: &Theme) -> rule::Style {
    rule::Style {
        color: LINE,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

/// A file list row. The highlight is a full-width bar, the same in every pane.
pub fn cell(selected: bool, marked: bool, hovered: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        let background = match (selected, marked, hovered) {
            (true, _, _) => Some(alpha(ACCENT, 0.18).into()),
            (false, true, _) => Some(alpha(WARNING, 0.14).into()),
            (false, false, true) => Some(HOVER.into()),
            _ => None,
        };
        container::Style {
            background,
            text_color: Some(TEXT),
            ..container::Style::default()
        }
    }
}

pub fn scrollbar(
    theme: &Theme,
    status: iced::widget::scrollable::Status,
) -> iced::widget::scrollable::Style {
    let mut style = iced::widget::scrollable::default(theme, status);
    let rail = iced::widget::scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: iced::widget::scrollable::Scroller {
            background: alpha(MUTED, 0.55).into(),
            border: border::rounded(3),
        },
    };
    style.vertical_rail = rail;
    style.horizontal_rail = rail;
    style
}

pub fn code(
    _theme: &Theme,
    _status: iced::widget::text_editor::Status,
) -> iced::widget::text_editor::Style {
    iced::widget::text_editor::Style {
        background: Color::TRANSPARENT.into(),
        border: Border::default(),
        placeholder: FAINT,
        value: TEXT,
        selection: alpha(ACCENT, 0.35),
    }
}

pub fn primary(_: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => color!(0x9aeadf),
        button::Status::Disabled => alpha(ACCENT, 0.35),
        button::Status::Active => ACCENT,
    };
    button::Style {
        background: Some(background.into()),
        text_color: ON_ACCENT,
        border: border::rounded(RADIUS),
        ..button::Style::default()
    }
}

pub fn ghost(_: &Theme, status: button::Status) -> button::Style {
    let (background, text_color, line) = match status {
        button::Status::Hovered | button::Status::Pressed => (Some(HOVER), TEXT, LINE),
        button::Status::Disabled => (None, FAINT, alpha(LINE, 0.5)),
        button::Status::Active => (None, TEXT, LINE),
    };
    button::Style {
        background: background.map(Background::Color),
        text_color,
        border: Border {
            color: line,
            width: 1.0,
            radius: RADIUS.into(),
        },
        ..button::Style::default()
    }
}

/// Borderless square button for a single icon.
pub fn icon(_: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(HOVER.into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: TEXT,
        border: border::rounded(RADIUS),
        ..button::Style::default()
    }
}

pub fn danger_icon(_: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(alpha(DANGER, 0.16).into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: DANGER,
        border: border::rounded(RADIUS),
        ..button::Style::default()
    }
}

/// Text that looks like a link, for breadcrumbs and table headers.
pub fn link(current: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let text_color = match status {
            button::Status::Hovered | button::Status::Pressed => TEXT,
            _ if current => TEXT,
            _ => MUTED,
        };
        let background = match status {
            button::Status::Hovered | button::Status::Pressed => Some(HOVER.into()),
            _ => None,
        };
        button::Style {
            background,
            text_color,
            border: border::rounded(RADIUS),
            ..button::Style::default()
        }
    }
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let line = match status {
        text_input::Status::Focused { .. } => ACCENT,
        text_input::Status::Hovered => color!(0x7d8d90),
        _ => LINE,
    };
    text_input::Style {
        background: FIELD.into(),
        border: Border {
            color: line,
            width: 1.0,
            radius: RADIUS.into(),
        },
        icon: MUTED,
        placeholder: FAINT,
        value: TEXT,
        selection: alpha(ACCENT, 0.35),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hub_page_uses_the_same_colors() {
        let css = include_str!("../../sinkd-server/web/app.css");
        for (name, value) in [
            ("--bg", "#111517"),
            ("--pane", "#0d1113"),
            ("--card", "#181d20"),
            ("--hover", "#20272a"),
            ("--text", "#e4eeeb"),
            ("--muted", "#9fb0b2"),
            ("--faint", "#84959a"),
            ("--accent", "#7fe3d6"),
            ("--on-accent", "#052229"),
            ("--success", "#7bd08a"),
            ("--warning", "#f2c38b"),
            ("--danger", "#f28b82"),
            ("--line", "#5f6f73"),
        ] {
            let needle = format!("{name}: {value}");
            assert!(css.contains(&needle), "missing {needle}");
        }
    }
}
