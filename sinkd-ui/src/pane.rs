//! Shared row, header, scrollbar, and toolbar pieces for the three panes.

use iced::widget::{
    button, center, column, container, hover, mouse_area, row, rule, scrollable, stack, text, Space,
};
use iced::{mouse, Alignment, Color, Element, Length};

use crate::icon::{icon, Icon};
use crate::{style, Message};

pub const ROW_H: f32 = 28.0;
pub const HEADER_H: f32 = 32.0;
pub const ICON: f32 = 16.0;
pub const TEXT: u32 = 13;
pub const PAD_X: f32 = 8.0;
pub const SIZE_WIDTH: f32 = 96.0;
pub const MODIFIED_WIDTH: f32 = 168.0;
pub const TOOL: f32 = 30.0;

pub fn id_parent() -> iced::widget::Id {
    iced::widget::Id::new("pane-parent")
}

pub fn id_middle() -> iced::widget::Id {
    iced::widget::Id::new("pane-middle")
}

pub fn header<'a>(
    left: impl Into<Element<'a, Message>>,
    right: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    column![
        container(
            row![left.into(), Space::new().width(Length::Fill), right.into()]
                .spacing(8)
                .align_y(Alignment::Center),
        )
        .height(HEADER_H)
        .padding([0.0, PAD_X])
        .align_y(Alignment::Center),
        rule::horizontal(1).style(style::divider),
    ]
    .into()
}

pub struct RowSpec {
    pub name: String,
    pub dir: bool,
    pub share: bool,
    pub size: Option<String>,
    pub modified: Option<String>,
    pub selected: bool,
    pub marked: bool,
    pub tone: Color,
    pub on_press: Message,
    pub on_open: Message,
    pub on_menu: Option<Message>,
}

pub fn file_row(spec: RowSpec) -> Element<'static, Message> {
    let RowSpec {
        name,
        dir,
        share,
        size,
        modified,
        selected,
        marked,
        tone,
        on_press,
        on_open,
        on_menu,
    } = spec;
    let (glyph, tint) = if dir {
        (Icon::Folder, style::FOLDER)
    } else {
        (Icon::File, style::MUTED)
    };
    let view = move |hovered: bool| -> Element<'static, Message> {
        let mut name_row: iced::widget::Row<'static, Message> = row![
            icon(glyph, ICON, if selected { style::ACCENT } else { tint }),
            text(name.clone()).size(TEXT).wrapping(text::Wrapping::None),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if share {
            name_row = name_row.push(icon(Icon::Share, 12.0, style::MUTED));
        }
        let name_plate = container(name_row)
            .padding([0, 4])
            .style(plate(selected, marked, hovered, tone));
        let body: Element<'static, Message> = if size.is_some() || modified.is_some() {
            let details = row![
                Space::new().width(Length::Fill),
                container(
                    text(size.clone().unwrap_or_default())
                        .size(TEXT)
                        .color(style::MUTED)
                )
                .width(SIZE_WIDTH)
                .align_x(iced::alignment::Horizontal::Right),
                container(
                    text(modified.clone().unwrap_or_default())
                        .size(TEXT)
                        .color(style::MUTED)
                )
                .width(MODIFIED_WIDTH),
            ]
            .align_y(Alignment::Center);
            stack![details, name_plate].width(Length::Fill).into()
        } else {
            name_plate.into()
        };
        container(body)
            .padding([0.0, PAD_X])
            .height(ROW_H)
            .width(Length::Fill)
            .align_y(Alignment::Center)
            .style(style::cell(selected, marked, hovered))
            .into()
    };
    let mut area = mouse_area(hover(view(false), view(true)))
        .on_press(on_press)
        .on_double_click(on_open)
        .interaction(mouse::Interaction::Pointer);
    if let Some(menu) = on_menu {
        area = area.on_right_press(menu);
    }
    area.into()
}

fn plate(
    selected: bool,
    marked: bool,
    hovered: bool,
    tone: Color,
) -> impl Fn(&iced::Theme) -> container::Style {
    let bg = if selected {
        mix(style::ACCENT, tone, 0.18)
    } else if marked {
        mix(style::WARNING, tone, 0.14)
    } else if hovered {
        style::HOVER
    } else {
        tone
    };
    move |_| container::Style {
        background: Some(bg.into()),
        ..container::Style::default()
    }
}

fn mix(fg: Color, bg: Color, amount: f32) -> Color {
    Color {
        r: fg.r * amount + bg.r * (1.0 - amount),
        g: fg.g * amount + bg.g * (1.0 - amount),
        b: fg.b * amount + bg.b * (1.0 - amount),
        a: 1.0,
    }
}

pub fn note(label: &str) -> Element<'_, Message> {
    center(text(label).size(TEXT).color(style::FAINT)).into()
}

pub fn note_action<'a>(label: &'a str, action: &'a str, message: Message) -> Element<'a, Message> {
    center(
        column![
            text(label).size(TEXT).color(style::FAINT),
            button(text(action).size(TEXT))
                .padding([4, 12])
                .style(style::ghost)
                .on_press(message),
        ]
        .spacing(8)
        .align_x(Alignment::Center),
    )
    .into()
}

pub fn listing<'a>(
    id: iced::widget::Id,
    body: impl Into<Element<'a, Message>>,
    on_scroll: impl Fn(scrollable::Viewport) -> Message + 'a,
) -> Element<'a, Message> {
    let bar = scrollable::Scrollbar::new()
        .width(6)
        .scroller_width(6)
        .margin(2);
    scrollable(body)
        .id(id)
        .direction(scrollable::Direction::Vertical(bar))
        .on_scroll(on_scroll)
        .style(style::scrollbar)
        .height(Length::Fill)
        .into()
}

/// Same thin scrollbar, for pages that do not track the offset.
pub fn scroll<'a>(body: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    let bar = scrollable::Scrollbar::new()
        .width(6)
        .scroller_width(6)
        .margin(2);
    scrollable(body)
        .direction(scrollable::Direction::Vertical(bar))
        .style(style::scrollbar)
        .height(Length::Fill)
        .into()
}

pub fn column_pane<'a>(
    active: bool,
    portion: u16,
    body: Element<'a, Message>,
) -> Element<'a, Message> {
    container(body)
        .width(Length::FillPortion(portion))
        .height(Length::Fill)
        .style(style::pane(active))
        .into()
}

pub fn icon_button<'a>(glyph: Icon, message: Option<Message>) -> Element<'a, Message> {
    button(icon(glyph, 16.0, style::TEXT))
        .width(TOOL)
        .height(TOOL)
        .padding(6)
        .style(style::icon)
        .on_press_maybe(message)
        .into()
}

pub fn label_button<'a>(
    glyph: Icon,
    label: &'a str,
    message: Option<Message>,
) -> Element<'a, Message> {
    button(
        row![icon(glyph, 14.0, style::TEXT), text(label).size(TEXT)]
            .spacing(8)
            .height(Length::Fill)
            .align_y(Alignment::Center),
    )
    .height(TOOL)
    .padding([0, 12])
    .style(style::ghost)
    .on_press_maybe(message)
    .into()
}

/// `hub / Settings` style trail. `None` marks the current crumb.
pub fn simple_crumbs<'a>(items: Vec<(String, Option<Message>)>) -> Element<'a, Message> {
    let last = items.len().saturating_sub(1);
    let mut path = row![].spacing(6).align_y(Alignment::Center);
    for (index, (label, message)) in items.into_iter().enumerate() {
        if index > 0 {
            path = path.push(text("/").size(14).color(style::FAINT));
        }
        let here = index == last;
        let label = text(label).size(14).wrapping(text::Wrapping::None);
        let label = if here { label.font(style::BOLD) } else { label };
        path = path.push(
            button(label)
                .padding([4, 6])
                .style(style::link(here))
                .on_press_maybe(message),
        );
    }
    path.into()
}

pub fn menu_item<'a>(
    glyph: Icon,
    label: &'a str,
    hint: &'a str,
    message: Option<Message>,
) -> Element<'a, Message> {
    button(
        row![
            icon(glyph, 14.0, style::MUTED),
            text(label).size(TEXT),
            Space::new().width(Length::Fill),
            text(hint).size(11).color(style::FAINT),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([6, 10])
    .width(Length::Fill)
    .style(style::link(false))
    .on_press_maybe(message)
    .into()
}
