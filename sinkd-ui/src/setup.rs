//! First-run: hub or client, a folder, then the 6-digit pair code.

use iced::widget::{button, column, container, row, text, text_input};
use iced::{Alignment, Element, Length};

use crate::{style, App, Message};

pub fn page(app: &App) -> Element<'_, Message> {
    let mut col = column![
        text("Set up sinkd").size(22).font(style::BOLD),
        text("This machine can hold the files, or it can follow another machine.")
            .size(14)
            .color(style::MUTED),
    ]
    .spacing(16)
    .max_width(520);

    if app.setup_hub.is_none() {
        col = col.push(
            row![
                button(text("This machine is the hub").size(14))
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
            .unwrap_or("");
        col = col.push(
            column![
                text("Folder to keep in step").size(12).color(style::MUTED),
                row![
                    text(if folder.is_empty() {
                        "None chosen"
                    } else {
                        folder
                    })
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
                        text("Hub address").size(12).color(style::MUTED),
                        text_input("192.168.1.20", &app.draft.server)
                            .on_input(Message::Server)
                            .padding([8, 10])
                            .size(14)
                            .style(style::input),
                    ]
                    .spacing(6),
                )
                .push(
                    column![
                        text("6-digit code from the hub")
                            .size(12)
                            .color(style::MUTED),
                        text_input("123456", &app.code)
                            .on_input(Message::Code)
                            .on_submit(Message::SetupFinish)
                            .padding([8, 10])
                            .size(14)
                            .style(style::input),
                        text_input("Username", &app.pair_user)
                            .on_input(Message::PairUser)
                            .padding([8, 10])
                            .size(14)
                            .style(style::input),
                        text_input("Password", &app.pair_password)
                            .on_input(Message::PairPassword)
                            .padding([8, 10])
                            .size(14)
                            .style(style::input),
                        text_input("Hub fingerprint", &app.pair_fingerprint)
                            .on_input(Message::PairFingerprint)
                            .padding([8, 10])
                            .size(14)
                            .style(style::input),
                    ]
                    .spacing(6),
                );
        } else if !app.hub_code.is_empty() {
            col = col.push(
                column![
                    text("Code for the other machine")
                        .size(12)
                        .color(style::MUTED),
                    text(&app.hub_code).size(28).font(style::BOLD),
                    text("On the other machine, choose Connect to a hub and type this code.")
                        .size(13)
                        .color(style::MUTED),
                ]
                .spacing(6),
            );
        }
        let ready = !app.busy
            && !folder.is_empty()
            && app.pair_password.trim().len() >= 8
            && (app.setup_hub == Some(true) || client_ready(app));
        col = col.push(
            button(text(if app.busy { "Working..." } else { "Continue" }).size(14))
                .padding([10, 18])
                .style(style::primary)
                .on_press_maybe(ready.then_some(Message::SetupFinish)),
        );
        if app.setup_hub == Some(true) && !app.hub_code.is_empty() {
            col = col.push(
                button(text("Open files").size(14))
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
    !app.draft.server.trim().is_empty()
        && app.code.trim().len() >= 6
        && app.pair_password.trim().len() >= 8
}
