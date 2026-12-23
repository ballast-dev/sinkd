//! The settings page: everything in `client.toml`, plus pairing and the daemon switch.

use iced::widget::{
    button, column, container, row, rule, text, text_input, toggler, tooltip, Space,
};
use iced::{Alignment, Element, Length};

use crate::browser;
use crate::browser::tip;
use crate::icon::{icon, Icon};
use crate::{dot, style, App, Message};

pub fn page(app: &App) -> Element<'_, Message> {
    let header = browser::settings_bar();
    let body = settings_body(app);
    if app.stop_ask.is_some() {
        return iced::widget::Stack::with_children(vec![
            column![header, body].into(),
            stop_card(app),
        ])
        .into();
    }
    column![header, body].into()
}

fn settings_body(app: &App) -> Element<'_, Message> {
    let mut col = column![].spacing(16).max_width(760);
    if let Some(error) = &app.blocked {
        col = col.push(
            container(
                column![
                    text("Your config file did not parse, so saving is off until it is fixed.")
                        .size(14)
                        .font(style::BOLD),
                    text(error).size(13).color(style::MUTED),
                ]
                .spacing(4),
            )
            .padding([10, 14])
            .width(Length::Fill)
            .style(style::banner(style::DANGER)),
        );
    }
    col = col
        .push(connection(app))
        .push(daemon(app))
        .push(keyboard(app))
        .push(pairing(app))
        .push(anchors(app))
        .push(shares(app));

    let body = crate::pane::scroll(container(col).padding([16, 12]).center_x(Length::Fill));
    let mut page = column![body];
    if app.draft != app.saved
        || !app.new_anchor.trim().is_empty()
        || !app.new_share.trim().is_empty()
    {
        page = page
            .push(rule::horizontal(1).style(style::divider))
            .push(save_bar(app));
    }
    page.into()
}

fn stop_card(app: &App) -> Element<'_, Message> {
    let Some(stopped) = &app.stop_ask else {
        return Space::new().into();
    };
    let mut names = column![].spacing(2);
    for (path, _) in stopped.iter().take(4) {
        names = names.push(text(path).size(13).color(style::MUTED));
    }
    if stopped.len() > 4 {
        names = names.push(
            text(format!("and {} more", stopped.len() - 4))
                .size(12)
                .color(style::FAINT),
        );
    }
    let card = container(
        column![
            text("Stop syncing these folders?").size(15).font(style::BOLD),
            text("Files on this machine stay. The hub copy can stay, or be deleted if no other device is still syncing it.")
                .size(13)
                .color(style::MUTED),
            names,
            row![
                button(text("Cancel").size(13))
                    .padding([6, 14])
                    .style(style::ghost)
                    .on_press(Message::CancelStop),
                button(text("Keep the hub copy").size(13))
                    .padding([6, 14])
                    .style(style::ghost)
                    .on_press(Message::KeepHubCopy),
                button(text("Delete the hub copy").size(13))
                    .padding([6, 14])
                    .style(style::ghost)
                    .on_press(Message::DeleteHubCopy),
            ]
            .spacing(8),
        ]
        .spacing(12),
    )
    .padding(16)
    .width(420)
    .style(style::tip);
    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(iced::alignment::Horizontal::Center)
        .align_y(iced::alignment::Vertical::Center)
        .into()
}

fn connection(app: &App) -> Element<'_, Message> {
    section(
        "Connection",
        "Hostname, IPv4, or IPv6 address. Leave a port empty to use the default.",
        row![
            field(
                "Server",
                input("192.168.1.20", &app.draft.server, Message::Server)
            )
            .width(Length::FillPortion(2)),
            field(
                "Zenoh port",
                input("7447", &app.draft.zenoh_port, Message::Zenoh)
            )
            .width(Length::FillPortion(1)),
            field(
                "Pair port",
                input("7449", &app.draft.pair_port, Message::PairPort)
            )
            .width(Length::FillPortion(1)),
        ]
        .spacing(12),
    )
}

fn daemon(app: &App) -> Element<'_, Message> {
    let (tone, status) = if app.busy {
        (style::WARNING, "Working...")
    } else if app.running {
        (style::SUCCESS, "sinkd is running in the background")
    } else {
        (style::FAINT, "sinkd is not running")
    };
    let detail = app.manager.detail();
    section(
        "Sync client",
        &detail,
        row![
            dot(tone),
            text(status).size(14),
            Space::new().width(Length::Fill),
            toggler(app.running).on_toggle_maybe((!app.busy).then_some(Message::Toggle)),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
}

fn keyboard(app: &App) -> Element<'_, Message> {
    section(
        "Keyboard",
        "Optional vim-style navigation: h and l move between columns, Enter opens the file, j and k move, gg and G jump, Space marks. Esc clears marks.",
        row![
            text(if app.vim {
                "Vim navigation on"
            } else {
                "Vim navigation off"
            })
            .size(14),
            Space::new().width(Length::Fill),
            toggler(app.vim).on_toggle(Message::Vim),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
}

fn pairing(app: &App) -> Element<'_, Message> {
    let link =
        app.code.trim().starts_with("sinkd://") || app.draft.server.trim().starts_with("sinkd://");
    let ready =
        !app.busy && (link || (!app.draft.server.trim().is_empty() && !app.code.trim().is_empty()));
    section(
        "Pairing",
        "Paste a sinkd:// link from the hub, or type the code. Uses the server and pair port above.",
        row![
            input("Code from the hub", &app.code, Message::Code).on_submit(Message::Pair),
            button(text("Pair").size(14))
                .padding([8, 18])
                .style(style::primary)
                .on_press_maybe(ready.then_some(Message::Pair)),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
}

fn anchors(app: &App) -> Element<'_, Message> {
    let mut list = column![].spacing(8);
    if app.draft.anchors.is_empty() {
        list = list.push(text("No folders yet.").size(13).color(style::FAINT));
    } else {
        list = list.push(
            row![
                Space::new().width(16),
                text("Path")
                    .size(12)
                    .color(style::MUTED)
                    .width(Length::FillPortion(3)),
                text("Ignore")
                    .size(12)
                    .color(style::MUTED)
                    .width(Length::FillPortion(2)),
                Space::new().width(72),
            ]
            .spacing(10),
        );
    }
    for (index, anchor) in app.draft.anchors.iter().enumerate() {
        list = list.push(
            row![
                icon(Icon::Folder, 16.0, style::FOLDER),
                input("~/Documents", &anchor.path, move |value| {
                    Message::AnchorPath(index, value)
                })
                .width(Length::FillPortion(3)),
                input("ignore, !keep/", &anchor.ignore, move |value| {
                    Message::AnchorIgnore(index, value)
                })
                .width(Length::FillPortion(2)),
                tip(
                    button(icon(Icon::FolderOpen, 16.0, style::MUTED))
                        .padding(7)
                        .style(style::icon)
                        .on_press(Message::OpenAnchor(index)),
                    "Open in file manager",
                    tooltip::Position::Top,
                ),
                remove(Message::RemoveAnchor(index)),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }
    list = list.push(adder(
        "Add a folder, e.g. ~/Documents",
        &app.new_anchor,
        Message::NewAnchor,
        Message::AddAnchor,
        Message::PickAnchor,
    ));
    section(
        "Anchors",
        "Folders on this machine that sinkd syncs to the hub. Stop syncing leaves the files on this machine. Ignore takes comma-separated patterns; start one with ! to keep it.",
        list,
    )
}

fn shares(app: &App) -> Element<'_, Message> {
    let mut list = column![].spacing(8);
    if app.draft.shares.is_empty() {
        list = list.push(text("No shares yet.").size(13).color(style::FAINT));
    }
    for (index, share) in app.draft.shares.iter().enumerate() {
        list = list.push(
            row![
                icon(Icon::Share, 16.0, style::ACCENT),
                input("~/Shared", share, move |value| Message::Share(index, value)),
                remove(Message::RemoveShare(index)),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }
    list = list.push(adder(
        "Add a shared folder",
        &app.new_share,
        Message::NewShare,
        Message::AddShare,
        Message::PickShare,
    ));
    section(
        "Shares",
        "Shared folders that sinkd syncs alongside your anchors. Stop syncing leaves the files on this machine.",
        list,
    )
}

fn save_bar(app: &App) -> Element<'_, Message> {
    let hint = if app.running {
        "Saving restarts sinkd so the changes apply"
    } else {
        "Changes apply the next time sinkd starts"
    };
    let can_save = !app.busy && app.blocked.is_none();
    container(
        row![
            dot(style::WARNING),
            text("Unsaved changes").size(14).font(style::BOLD),
            text(hint).size(12).color(style::MUTED),
            Space::new().width(Length::Fill),
            button(text("Revert").size(14))
                .padding([7, 16])
                .style(style::ghost)
                .on_press(Message::Revert),
            tip(
                button(text("Save").size(14))
                    .padding([7, 20])
                    .style(style::primary)
                    .on_press_maybe(can_save.then_some(Message::Save)),
                "Ctrl+S",
                tooltip::Position::Top,
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding([10, 24])
    .width(Length::Fill)
    .style(style::bar)
    .into()
}

fn section<'a>(
    title: &'a str,
    help: &str,
    body: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    container(
        column![
            column![
                text(title).size(16).font(style::BOLD),
                text(help.to_string()).size(13).color(style::MUTED),
            ]
            .spacing(4),
            body.into(),
        ]
        .spacing(14),
    )
    .padding(18)
    .width(Length::Fill)
    .style(style::card)
    .into()
}

fn field<'a>(
    label: &'a str,
    input: impl Into<Element<'a, Message>>,
) -> iced::widget::Column<'a, Message> {
    column![text(label).size(12).color(style::MUTED), input.into()].spacing(6)
}

fn input<'a>(
    placeholder: &str,
    value: &str,
    on_input: impl Fn(String) -> Message + 'a,
) -> text_input::TextInput<'a, Message> {
    text_input(placeholder, value)
        .on_input(on_input)
        .padding([8, 10])
        .size(14)
        .style(style::input)
}

fn remove<'a>(message: Message) -> Element<'a, Message> {
    tip(
        button(icon(Icon::Trash, 16.0, style::DANGER))
            .padding(7)
            .style(style::danger_icon)
            .on_press(message),
        "Stop syncing",
        tooltip::Position::Top,
    )
}

fn adder<'a>(
    placeholder: &str,
    value: &str,
    on_input: impl Fn(String) -> Message + 'a,
    add: Message,
    pick: Message,
) -> Element<'a, Message> {
    row![
        icon(Icon::Plus, 16.0, style::FAINT),
        input(placeholder, value, on_input).on_submit(add),
        button(
            row![icon(Icon::Plus, 14.0, style::TEXT), text("Add").size(13)]
                .spacing(6)
                .align_y(Alignment::Center),
        )
        .padding([7, 12])
        .style(style::ghost)
        .on_press(pick),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}
