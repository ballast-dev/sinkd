//! The settings page: everything in `client.toml`, plus pairing and the daemon switch.

use iced::alignment::{Horizontal, Vertical};
use iced::widget::{
    button, column, container, row, stack, text, text_input, toggler, tooltip, Space,
};
use iced::{Alignment, Element, Length, Padding};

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
        .push(conflicts())
        .push(advanced(app));

    crate::pane::scroll(container(col).padding([16, 12]).center_x(Length::Fill))
}

fn stop_card(app: &App) -> Element<'_, Message> {
    let Some(stopped) = &app.stop_ask else {
        return Space::new().into();
    };
    let mut names = column![].spacing(2);
    for path in stopped.iter().take(4) {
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
        "Hub",
        "Hostname, IPv4, or IPv6 address of the computer that holds the files.",
        field(
            "Address",
            input("192.168.1.20", &app.draft.server, Message::Server),
        ),
    )
}

fn advanced(app: &App) -> Element<'_, Message> {
    section(
        "Advanced",
        "Leave a port empty to use the default.",
        row![
            field(
                "Sync port",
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
        "This computer",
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
        app.pair_link.trim().starts_with("sinkd://") || app.code.trim().starts_with("sinkd://");
    let ready = !app.busy
        && app.pair_password.trim().len() >= 8
        && (link || (!app.draft.server.trim().is_empty() && !app.code.trim().is_empty()));
    section(
        "Pairing",
        "Paste a sinkd:// link from the hub, or type the pair code. A pair code uses the hub address above.",
        column![
            pair_target(app, Message::Pair),
            pair_account(app, Message::Pair),
            button(text("Pair").size(14))
                .padding([8, 18])
                .style(style::primary)
                .on_press_maybe(ready.then_some(Message::Pair)),
        ]
        .spacing(10),
    )
}

pub fn pair_target(app: &App, submit: Message) -> Element<'_, Message> {
    row![
        field(
            "Pair code",
            input("123456", &app.code, Message::Code).on_submit(submit.clone())
        )
        .width(Length::FillPortion(1)),
        text("OR")
            .size(12)
            .color(style::MUTED)
            .width(Length::Shrink),
        field(
            "Server link",
            input("sinkd://...", &app.pair_link, Message::PairLink).on_submit(submit),
        )
        .width(Length::FillPortion(2)),
    ]
    .spacing(10)
    .align_y(Alignment::End)
    .into()
}

pub fn pair_account(app: &App, submit: Message) -> Element<'_, Message> {
    row![
        field(
            "Username",
            input("Username", &app.pair_user, Message::PairUser)
        )
        .width(Length::FillPortion(1)),
        field("Password", secret_field(app, submit)).width(Length::FillPortion(1)),
    ]
    .spacing(12)
    .into()
}

pub fn secret_field(app: &App, submit: Message) -> Element<'_, Message> {
    let shown = app.pair_show;
    let field = text_input("Password", &app.pair_password)
        .on_input(Message::PairPassword)
        .on_submit(submit)
        .secure(!shown)
        .padding(Padding {
            top: 8.0,
            right: 36.0,
            bottom: 8.0,
            left: 10.0,
        })
        .size(14)
        .style(style::input)
        .width(Length::Fill);
    let label = if shown {
        "Hide password"
    } else {
        "Show password"
    };
    let reveal = tip(
        button(icon(
            if shown { Icon::EyeOff } else { Icon::Eye },
            16.0,
            style::MUTED,
        ))
        .padding(6)
        .style(style::icon)
        .on_press(Message::TogglePassword),
        label,
        tooltip::Position::Top,
    );
    stack![
        field,
        container(reveal)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Right)
            .align_y(Vertical::Center)
            .padding([0, 4]),
    ]
    .into()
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
        "An anchor is a folder that sinkd keeps the same on your computers. Stop syncing leaves the files on this computer. Ignore takes comma-separated patterns; start one with ! to keep it.",
        list,
    )
}

fn conflicts() -> Element<'static, Message> {
    section(
        "Saved conflicts",
        "When the same file changed on two devices, the older copy is kept here.",
        button(text("Open ~/sinkd/_conflicts_").size(14))
            .padding([8, 14])
            .style(style::ghost)
            .on_press(Message::OpenConflicts),
    )
}

pub fn save_bar(app: &App) -> Element<'_, Message> {
    let mut draft = app.draft.clone();
    let pending = app.new_anchor.trim();
    if !pending.is_empty() && !draft.anchors.iter().any(|anchor| anchor.path == pending) {
        draft.anchors.push(crate::config::AnchorDraft {
            path: pending.to_string(),
            ignore: String::new(),
        });
    }
    let lines = crate::config::changes(&app.saved, &draft);
    let hint = if app.syncing {
        "A copy is in progress. Saving will ask before restarting."
    } else if app.running {
        "Save restarts sync so the changes apply"
    } else {
        "Sync is stopped. Save writes the changes and leaves it stopped."
    };
    let label = if app.running {
        "Save and restart"
    } else {
        "Save"
    };
    let can_save = !app.busy && app.blocked.is_none();
    let mut list = column![text(hint).size(12).color(style::MUTED)].spacing(2);
    for line in lines.into_iter().take(4) {
        list = list.push(text(line).size(13));
    }
    container(
        row![
            dot(style::WARNING),
            column![text("Unsaved changes").size(14).font(style::BOLD), list].spacing(2),
            Space::new().width(Length::Fill),
            button(text("Discard").size(14))
                .padding([7, 16])
                .style(style::ghost)
                .on_press(Message::Revert),
            tip(
                button(text(label).size(14))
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
