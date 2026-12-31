//! First-run: hub or client, a folder, then pairing.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Element, Length};

use crate::settings::{pair_account, pair_target};
use crate::{style, App, Message};

pub fn page(app: &App) -> Element<'_, Message> {
    let mut col = column![
        text("Set up sinkd").size(22).font(style::BOLD),
        text("This computer can hold the files, or it can follow another computer.")
            .size(14)
            .color(style::MUTED),
    ]
    .spacing(16)
    .max_width(720);

    if app.setup_hub.is_none() {
        col = col.push(
            row![
                button(text("This computer is the hub").size(14))
                    .padding([10, 16])
                    .style(style::primary)
                    .on_press(Message::SetupRole(true)),
                button(text("Connect to a hub").size(14))
                    .padding([10, 16])
                    .style(style::ghost)
                    .on_press(Message::SetupRole(false)),
            ]
            .spacing(10),
        );
    } else {
        let folder = app
            .draft
            .anchors
            .first()
            .map(|anchor| anchor.path.as_str())
            .unwrap_or("~/sinkd");
        col = col.push(
            button(text("Back").size(13))
                .padding([6, 12])
                .style(style::ghost)
                .on_press(Message::SetupBack),
        );
        col = col.push(
            column![
                text("Anchor").size(12).color(style::MUTED),
                text("An anchor is a folder that sinkd keeps the same on your computers.")
                    .size(13)
                    .color(style::MUTED),
                row![
                    text(
                        sinkd_core::expand(if folder.is_empty() { "~/sinkd" } else { folder })
                            .to_string_lossy()
                            .into_owned(),
                    )
                    .size(14),
                    button(text("Choose").size(14))
                        .padding([8, 14])
                        .style(style::ghost)
                        .on_press(Message::SetupFolder),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            ]
            .spacing(6),
        );
        if app.setup_hub == Some(false) {
            col = col
                .push(
                    column![
                        text("Pair with the hub").size(12).color(style::MUTED),
                        text("Paste a sinkd:// link, or type the pair code if the hub is on this computer.")
                            .size(12)
                            .color(style::MUTED),
                        pair_target(app, Message::SetupFinish),
                    ]
                    .spacing(6),
                )
                .push(pair_account(app, Message::SetupFinish));
        } else if !app.hub_code.is_empty() {
            col = col.push(
                column![
                    text("Code for the other computer")
                        .size(12)
                        .color(style::MUTED),
                    text(&app.hub_code).size(28).font(style::BOLD),
                    text("On the other computer, choose Connect to a hub and type this code.")
                        .size(13)
                        .color(style::MUTED),
                    text("Then open the hub page and create the administrator account. The first person to open that page can do it.")
                        .size(13)
                        .color(style::MUTED),
                    button(text("Set up the administrator account").size(14))
                        .padding([8, 14])
                        .style(style::primary)
                        .on_press(Message::OpenHub),
                ]
                .spacing(6),
            );
        } else {
            col = col
                .push(
                    text("Pick a name other than the administrator name you will use on the hub page.")
                        .size(12)
                        .color(style::MUTED),
                )
                .push(pair_account(app, Message::SetupFinish));
        }
        let ready = !app.busy
            && app.pair_password.trim().len() >= 8
            && (app.setup_hub == Some(true) || client_ready(app));
        if app.hub_code.is_empty() {
            col = col.push(
                button(text(if app.busy { "Working..." } else { "Continue" }).size(14))
                    .padding([10, 18])
                    .style(style::primary)
                    .on_press_maybe(ready.then_some(Message::SetupFinish)),
            );
        } else {
            col = col.push(
                button(text("Open anchors").size(14))
                    .padding([8, 14])
                    .style(style::ghost)
                    .on_press(Message::Show(crate::Page::Browse)),
            );
        }
    }

    container(col)
        .padding(28)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .into()
}

fn client_ready(app: &App) -> bool {
    let link =
        app.pair_link.trim().starts_with("sinkd://") || app.code.trim().starts_with("sinkd://");
    app.pair_password.trim().len() >= 8 && (link || !app.code.trim().is_empty())
}
