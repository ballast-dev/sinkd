//! Three-column hub browser. Every pane uses the same row, header, and scrollbar.

use iced::alignment::Horizontal;
use iced::widget::{button, column, container, mouse_area, row, rule, text, tooltip, Space};
use iced::{Alignment, Element, Length, Point};

use crate::icon::{brand, icon, Icon};
use crate::listing::{
    base_name, collapse_trail, crumbs, parent, size_text, stamp, CrumbTrail, HubAnchor, HubEntry,
    SortKey,
};
use crate::pane::{self, RowSpec};
use crate::preview;
use crate::{dot, style, App, BrowseLevel, BrowseSource, Message, Page};

const PARENT: u16 = 1;
const CURRENT: u16 = 3;
const RIGHT: u16 = 2;

pub fn page(app: &App) -> Element<'_, Message> {
    let body = if let Some(error) = &app.list_error {
        if app.hub.is_empty() {
            let note = if app.source == BrowseSource::Client {
                error.as_str()
            } else {
                "Can't reach the hub"
            };
            pane::note_action(note, "Retry", Message::Refresh)
        } else {
            let _ = error;
            columns(app)
        }
    } else if app.loading && app.hub.is_empty() {
        pane::note("Loading...")
    } else if app.hub.is_empty() {
        let note = if app.source == BrowseSource::Client {
            "No folders yet"
        } else {
            "No anchors on the hub yet"
        };
        pane::note_action(note, "Open settings", Message::Show(Page::Settings))
    } else {
        columns(app)
    };
    let mut layers = vec![column![toolbar(app), body].height(Length::Fill).into()];
    if app.crumb_menu.is_some() || app.menu.is_some() {
        layers.push(overlay(app));
    }
    if app.confirm.is_some() {
        layers.push(confirm_card(app));
    }
    iced::widget::Stack::with_children(layers).into()
}

fn columns(app: &App) -> Element<'_, Message> {
    row![
        pane::column_pane(false, PARENT, parent_pane(app)),
        rule::vertical(1).style(style::divider),
        pane::column_pane(true, CURRENT, current_pane(app)),
        rule::vertical(1).style(style::divider),
        pane::column_pane(false, RIGHT, right_pane(app)),
    ]
    .height(Length::Fill)
    .into()
}

fn parent_pane(app: &App) -> Element<'_, Message> {
    let root = app.source.label();
    let title = if app.level == BrowseLevel::Hub || app.dir.is_empty() {
        root.to_string()
    } else {
        parent(&app.dir)
            .map(base_name)
            .filter(|name| !name.is_empty())
            .unwrap_or(root)
            .to_string()
    };
    let up = up_from_parent(app);
    let body = if app.level == BrowseLevel::Hub || app.selected.is_none() {
        pane::note("")
    } else if app.dir.is_empty() {
        let mut rows = column![].spacing(0);
        let current = app.selected.as_deref();
        for anchor in &app.hub {
            let press = if current == Some(anchor.key.as_str()) {
                Message::Hub
            } else {
                Message::ParentClick(anchor.key.clone())
            };
            rows = rows.push(anchor_row(
                app,
                anchor,
                current == Some(anchor.key.as_str()),
                false,
                style::PANE,
                press.clone(),
                press,
                None,
            ));
        }
        pane::listing(pane::id_parent(), rows, |view| {
            Message::PaneScroll(true, view.absolute_offset().y, view.bounds().height)
        })
    } else {
        let parent_dir = parent(&app.dir).unwrap_or("");
        let ready = app.parent_for.as_deref() == Some(parent_dir);
        match app.parent_entries.as_deref().filter(|_| ready) {
            None => pane::note("Loading..."),
            Some([]) => pane::note("Empty folder"),
            Some(entries) => {
                let here = base_name(&app.dir);
                let mut rows = column![].spacing(0);
                for entry in entries {
                    let press = if entry.name == here {
                        Message::Up
                    } else {
                        Message::ParentClick(entry.name.clone())
                    };
                    rows = rows.push(entry_row(
                        app,
                        entry,
                        entry.name == here,
                        false,
                        style::PANE,
                        press.clone(),
                        press,
                        None,
                    ));
                }
                pane::listing(pane::id_parent(), rows, |view| {
                    Message::PaneScroll(true, view.absolute_offset().y, view.bounds().height)
                })
            }
        }
    };
    let pane = column![
        pane::header(text(title).size(12).color(style::MUTED), Space::new()),
        body
    ]
    .height(Length::Fill);
    match up {
        Some(message) => mouse_area(pane).on_press(message).into(),
        None => pane.into(),
    }
}

/// One step toward `hub`: the parent folder, or the hub itself at an anchor root.
fn up_from_parent(app: &App) -> Option<Message> {
    match app.level {
        BrowseLevel::Hub => None,
        BrowseLevel::Anchor if app.dir.is_empty() => Some(Message::Hub),
        BrowseLevel::Anchor => Some(Message::Up),
    }
}

fn current_pane(app: &App) -> Element<'_, Message> {
    if app.level == BrowseLevel::Hub {
        return hub_list(app);
    }
    if app.selected.is_none() {
        return column![
            sort_header(app),
            pane::note_action("Pick a folder", "Show folders", Message::Hub),
        ]
        .into();
    }
    if app.head.is_none() && app.loading {
        return column![sort_header(app), pane::note("Loading...")].into();
    }
    if app.entries.is_empty() {
        return column![sort_header(app), pane::note("Empty folder")].into();
    }
    let mut rows = column![].spacing(0);
    for entry in &app.entries {
        let open = if entry.dir {
            Message::Enter(entry.name.clone())
        } else {
            Message::Open(entry.name.clone())
        };
        rows = rows.push(entry_row(
            app,
            entry,
            app.row.as_deref() == Some(entry.name.as_str()),
            true,
            style::BG,
            Message::Select(entry.name.clone()),
            open,
            Some(Message::ContextMenu(entry.name.clone())),
        ));
    }
    column![
        sort_header(app),
        pane::listing(pane::id_middle(), rows, |view| {
            Message::PaneScroll(false, view.absolute_offset().y, view.bounds().height)
        }),
    ]
    .height(Length::Fill)
    .into()
}

fn hub_list(app: &App) -> Element<'_, Message> {
    let mut rows = column![].spacing(0);
    for anchor in &app.hub {
        let selected = app.row.as_deref() == Some(anchor.key.as_str());
        let open = Message::Pick(anchor.key.clone(), anchor.path.clone());
        rows = rows.push(anchor_row(
            app,
            anchor,
            selected,
            true,
            style::BG,
            Message::Select(anchor.key.clone()),
            open,
            Some(Message::ContextMenu(anchor.key.clone())),
        ));
    }
    column![
        pane::header(text("Name").size(12).font(style::BOLD), Space::new()),
        pane::listing(pane::id_middle(), rows, |view| {
            Message::PaneScroll(false, view.absolute_offset().y, view.bounds().height)
        }),
    ]
    .height(Length::Fill)
    .into()
}

#[allow(clippy::too_many_arguments)]
fn entry_row(
    app: &App,
    entry: &HubEntry,
    selected: bool,
    show_meta: bool,
    tone: iced::Color,
    on_press: Message,
    on_open: Message,
    on_menu: Option<Message>,
) -> Element<'static, Message> {
    pane::file_row(RowSpec {
        name: entry.name.clone(),
        dir: entry.dir,
        share: false,
        size: show_meta.then(|| {
            if entry.dir {
                "-".into()
            } else {
                size_text(entry.size)
            }
        }),
        modified: show_meta.then(|| stamp(entry.mtime)),
        selected,
        marked: show_meta && app.marked_entry(&entry.name),
        tone,
        on_press,
        on_open,
        on_menu,
    })
}

#[allow(clippy::too_many_arguments)]
fn anchor_row(
    app: &App,
    anchor: &HubAnchor,
    selected: bool,
    show_meta: bool,
    tone: iced::Color,
    on_press: Message,
    on_open: Message,
    on_menu: Option<Message>,
) -> Element<'static, Message> {
    pane::file_row(RowSpec {
        name: base_name(&anchor.path).to_string(),
        dir: true,
        share: anchor.share,
        size: show_meta.then(String::new),
        modified: show_meta.then(|| {
            if app.source == BrowseSource::Client {
                if std::path::Path::new(&anchor.path).is_dir() {
                    String::new()
                } else {
                    "missing".into()
                }
            } else {
                format!("head {}", anchor.head)
            }
        }),
        selected,
        marked: app.marked_hub_anchor(&anchor.key),
        tone,
        on_press,
        on_open,
        on_menu,
    })
}

fn sort_header(app: &App) -> Element<'_, Message> {
    pane::header(
        sort_head(app, "Name", SortKey::Name, Length::Fill, Horizontal::Left),
        row![
            sort_head(
                app,
                "Size",
                SortKey::Size,
                Length::Fixed(pane::SIZE_WIDTH),
                Horizontal::Right
            ),
            sort_head(
                app,
                "Modified",
                SortKey::Modified,
                Length::Fixed(pane::MODIFIED_WIDTH),
                Horizontal::Left
            ),
        ]
        .spacing(0),
    )
}

fn sort_head<'a>(
    app: &App,
    label: &'a str,
    key: SortKey,
    width: Length,
    align: Horizontal,
) -> Element<'a, Message> {
    let active = app.sort.0 == key;
    let mut content = row![text(label).size(12).font(style::BOLD)]
        .spacing(4)
        .align_y(Alignment::Center);
    if active {
        let arrow = if app.sort.1 {
            Icon::ChevronUp
        } else {
            Icon::ChevronDown
        };
        content = content.push(icon(arrow, 12.0, style::TEXT));
    }
    container(
        button(content)
            .padding([2, 4])
            .style(style::link(active))
            .on_press(Message::Sort(key)),
    )
    .width(width)
    .align_x(align)
    .into()
}

fn right_pane(app: &App) -> Element<'_, Message> {
    if app.level == BrowseLevel::Hub {
        return hub_preview(app);
    }
    let entry = app
        .row
        .as_ref()
        .and_then(|name| app.entries.iter().find(|entry| &entry.name == name));
    let Some(entry) = entry else {
        return column![
            pane::header(
                text("Preview").size(pane::TEXT).color(style::MUTED),
                Space::new()
            ),
            pane::note("Unable to show preview"),
        ]
        .into();
    };
    let meta = if entry.dir {
        String::new()
    } else {
        format!("{}   {}", size_text(entry.size), stamp(entry.mtime))
    };
    let expand = if entry.dir {
        Message::Enter(entry.name.clone())
    } else {
        Message::Show(Page::Preview)
    };
    let mut actions = row![].spacing(4).align_y(Alignment::Center);
    if app.source == BrowseSource::Hub && app.local(Some(&entry.name)).is_none() {
        actions = actions.push(tip(
            pane::icon_button(Icon::Download, Some(Message::Download)),
            "Download (Ctrl+D)",
            tooltip::Position::Bottom,
        ));
    }
    actions = actions.push(tip(
        pane::icon_button(Icon::FolderOpen, Some(expand)),
        if entry.dir {
            "Open this folder"
        } else {
            "Fill the window"
        },
        tooltip::Position::Bottom,
    ));
    let title = row![
        text(&entry.name)
            .size(pane::TEXT)
            .font(style::BOLD)
            .wrapping(text::Wrapping::None),
        text(meta).size(12).color(style::MUTED),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let body = if entry.dir {
        peek_list(app, app.peek_for.as_deref() == Some(entry.name.as_str()))
    } else {
        preview::pane_view(&app.shown)
    };
    column![pane::header(title, actions), body]
        .height(Length::Fill)
        .into()
}

fn hub_preview(app: &App) -> Element<'_, Message> {
    let Some(key) = app.row.as_deref() else {
        return column![
            pane::header(
                text("Preview").size(pane::TEXT).color(style::MUTED),
                Space::new()
            ),
            pane::note("Unable to show preview"),
        ]
        .into();
    };
    let title = app
        .hub
        .iter()
        .find(|anchor| anchor.key == key)
        .map(|anchor| base_name(&anchor.path).to_string())
        .unwrap_or_else(|| key.to_string());
    let ready = app.peek_for.as_deref() == Some(key);
    column![
        pane::header(text(title).size(pane::TEXT).font(style::BOLD), Space::new()),
        peek_list(app, ready),
    ]
    .height(Length::Fill)
    .into()
}

fn peek_list(app: &App, ready: bool) -> Element<'_, Message> {
    let entries = app.peek.as_deref().filter(|_| ready);
    match entries {
        None => pane::note("Loading..."),
        Some([]) => pane::note("Empty folder"),
        Some(entries) => {
            let mut rows = column![].spacing(0);
            for entry in entries {
                let open = Message::PeekOpen(entry.name.clone());
                rows = rows.push(pane::file_row(RowSpec {
                    name: entry.name.clone(),
                    dir: entry.dir,
                    share: false,
                    size: None,
                    modified: None,
                    selected: false,
                    marked: false,
                    tone: style::PANE,
                    on_press: open.clone(),
                    on_open: open,
                    on_menu: None,
                }));
            }
            pane::scroll(rows)
        }
    }
}

fn source_toggle(app: &App) -> Element<'_, Message> {
    let side = |label: &'static str, source: BrowseSource| {
        let on = app.source == source;
        let mut label = text(label).size(12);
        if on {
            label = label.font(style::BOLD);
        }
        button(label)
            .padding([4, 8])
            .style(style::segment(on))
            .on_press(Message::Source(source))
    };
    container(
        row![
            side("hub", BrowseSource::Hub),
            text("|").size(12).color(style::FAINT),
            side("client", BrowseSource::Client),
        ]
        .spacing(2)
        .align_y(Alignment::Center),
    )
    .padding(2)
    .style(style::segment_bar)
    .into()
}

fn toolbar(app: &App) -> Element<'_, Message> {
    let brand = brand(18.0);
    let up = tip(
        pane::icon_button(
            Icon::Up,
            match app.level {
                BrowseLevel::Hub => None,
                BrowseLevel::Anchor if app.dir.is_empty() => Some(Message::Hub),
                BrowseLevel::Anchor => Some(Message::Up),
            },
        ),
        "Up one folder (Backspace)",
        tooltip::Position::Bottom,
    );
    let mut right = row![].spacing(6).align_y(Alignment::Center);
    if app.loading {
        right = right.push(text("Loading...").size(12).color(style::MUTED));
    }
    right = right.push(tip(
        pane::icon_button(Icon::Refresh, (!app.loading).then_some(Message::Refresh)),
        "Refresh (F5)",
        tooltip::Position::Bottom,
    ));
    if app.level == BrowseLevel::Anchor {
        if app.source == BrowseSource::Hub
            && app
                .row
                .as_ref()
                .is_some_and(|name| app.local(Some(name)).is_none())
        {
            right = right.push(tip(
                pane::label_button(Icon::Download, "Download", Some(Message::Download)),
                "Save a copy from the hub (Ctrl+D)",
                tooltip::Position::Bottom,
            ));
        }
        right = right.push(tip(
            pane::label_button(Icon::FolderOpen, "Open", Some(Message::OpenHere)),
            "Open the local copy",
            tooltip::Position::Bottom,
        ));
    }
    right = right.push(tip(
        pane::label_button(
            Icon::Trash,
            "Delete",
            app.can_delete().then_some(Message::AskDelete),
        ),
        "Move to the trash",
        tooltip::Position::Bottom,
    ));
    right = right.push(container(rule::vertical(1).style(style::divider)).height(pane::TOOL));
    let on_settings = app.page == Page::Settings;
    right = right.push(tip(
        button(icon(
            Icon::Settings,
            16.0,
            if on_settings {
                style::ACCENT
            } else {
                style::TEXT
            },
        ))
        .width(pane::TOOL)
        .height(pane::TOOL)
        .padding(6)
        .style(style::icon)
        .on_press(Message::Show(if on_settings {
            Page::Browse
        } else {
            Page::Settings
        })),
        "Settings (Ctrl+,)",
        tooltip::Position::Bottom,
    ));
    container(
        row![
            brand,
            up,
            source_toggle(app),
            container(breadcrumb_row(app))
                .width(Length::Fill)
                .clip(true),
            right
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .height(46)
    .padding([8, 12])
    .width(Length::Fill)
    .into()
}

pub fn settings_bar() -> Element<'static, Message> {
    container(
        row![
            brand(18.0),
            pane::simple_crumbs(vec![
                ("browse".into(), Some(Message::Show(Page::Browse))),
                ("Settings".into(), None),
            ]),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .height(46)
    .padding([8, 12])
    .width(Length::Fill)
    .into()
}

fn breadcrumb_row(app: &App) -> Element<'_, Message> {
    let mut trail = Vec::new();
    if app.level == BrowseLevel::Anchor && !app.selected_path.is_empty() {
        trail.push((base_name(&app.selected_path).to_string(), String::new()));
        trail.extend(crumbs("", &app.dir).into_iter().skip(1));
    }
    let collapsed = collapse_trail(trail);
    let mut path = row![].spacing(6).align_y(Alignment::Center);
    let mut index = 0usize;
    match collapsed {
        CrumbTrail::Full(items) => {
            let last = items.len().saturating_sub(1);
            for (i, (label, dir)) in items.into_iter().enumerate() {
                path = append_crumb(path, label, dir, i == last, index);
                index += 1;
            }
        }
        CrumbTrail::Collapsed {
            head,
            hidden: _,
            tail,
        } => {
            let last = head.len() + tail.len();
            for (label, dir) in head {
                path = append_crumb(path, label, dir, false, index);
                index += 1;
            }
            path = path.push(text("/").size(14).color(style::FAINT));
            path = path.push(
                button(text("...").size(14))
                    .padding([4, 6])
                    .style(style::link(false))
                    .on_press(Message::ToggleCrumbMenu),
            );
            for (label, dir) in tail {
                path = append_crumb(path, label, dir, index + 1 == last, index + 1);
                index += 1;
            }
        }
    }
    path.into()
}

fn append_crumb(
    path: row::Row<'_, Message>,
    label: String,
    dir: String,
    here: bool,
    index: usize,
) -> row::Row<'_, Message> {
    let path = path.push(text("/").size(14).color(style::FAINT));
    let label_ui = text(label).size(14).wrapping(text::Wrapping::None);
    let label_ui = if here {
        label_ui.font(style::BOLD)
    } else {
        label_ui
    };
    let msg = if index == 0 {
        Message::Jump(String::new())
    } else {
        Message::Jump(dir)
    };
    path.push(
        button(label_ui)
            .padding([4, 6])
            .style(style::link(here))
            .on_press_maybe((!here).then_some(msg)),
    )
}

fn overlay(app: &App) -> Element<'_, Message> {
    let card = if let Some(menu) = &app.menu {
        context_card(app, &menu.name, menu.at)
    } else {
        crumb_card(app)
    };
    mouse_area(card)
        .on_press(Message::CloseMenu)
        .on_right_press(Message::CloseMenu)
        .into()
}

fn crumb_card(app: &App) -> Element<'_, Message> {
    let Some(hidden) = &app.crumb_menu else {
        return Space::new().into();
    };
    let mut col = column![].spacing(2).padding(4);
    for (label, dir) in hidden {
        col = col.push(
            button(text(label.clone()).size(pane::TEXT))
                .padding([6, 10])
                .width(Length::Fill)
                .style(style::link(false))
                .on_press(Message::Jump(dir.clone())),
        );
    }
    positioned(Point::new(52.0, 46.0), 220.0, col.into())
}

fn context_card<'a>(app: &'a App, name: &str, at: Point) -> Element<'a, Message> {
    let local = app.local(Some(name)).is_some();
    let open = if app
        .entries
        .iter()
        .find(|entry| entry.name == name)
        .is_some_and(|entry| entry.dir)
    {
        Some(Message::Enter(name.to_string()))
    } else if app.level == BrowseLevel::Hub {
        app.hub
            .iter()
            .find(|anchor| anchor.key == name)
            .map(|anchor| Message::Pick(anchor.key.clone(), anchor.path.clone()))
    } else {
        Some(Message::Open(name.to_string()))
    };
    let mut col = column![].spacing(2).padding(4);
    col = col.push(pane::menu_item(Icon::FolderOpen, "Open", "Enter", open));
    col = col.push(pane::menu_item(
        Icon::Download,
        "Download",
        "Ctrl+D",
        (app.source == BrowseSource::Hub && !local)
            .then(|| Message::DownloadNamed(name.to_string())),
    ));
    col = col.push(pane::menu_item(
        Icon::Copy,
        "Copy path",
        "",
        Some(Message::CopyPath(name.to_string())),
    ));
    col = col.push(pane::menu_item(
        Icon::Refresh,
        "Refresh",
        "F5",
        Some(Message::Refresh),
    ));
    col = col.push(rule::horizontal(1).style(style::divider));
    col = col.push(pane::menu_item(
        Icon::Trash,
        "Delete",
        "Del",
        app.can_delete_row(name)
            .then(|| Message::AskDeleteRow(name.to_string())),
    ));
    let at = clamp_menu(at, app.window);
    positioned(at, 220.0, col.into())
}

fn positioned<'a>(at: Point, width: f32, card: Element<'a, Message>) -> Element<'a, Message> {
    column![
        Space::new().height(Length::Fixed(at.y)),
        row![
            Space::new().width(Length::Fixed(at.x)),
            container(card).width(width).style(style::tip),
        ]
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn clamp_menu(at: Point, window: iced::Size) -> Point {
    let width = 220.0;
    let height = 196.0;
    Point::new(
        at.x.min((window.width - width - 8.0).max(8.0)).max(8.0),
        at.y.min((window.height - height - 8.0).max(8.0)).max(8.0),
    )
}

fn confirm_card(app: &App) -> Element<'_, Message> {
    let Some(victims) = &app.confirm else {
        return Space::new().into();
    };
    let count = victims.len();
    let title = if count == 1 {
        format!("Move {} to the trash?", victims[0].name)
    } else {
        format!("Move {count} items to the trash?")
    };
    let mut names = column![].spacing(2);
    for victim in victims.iter().take(4) {
        names = names.push(text(&victim.name).size(13).color(style::MUTED));
    }
    if count > 4 {
        names = names.push(
            text(format!("and {} more", count - 4))
                .size(12)
                .color(style::FAINT),
        );
    }
    let card = mouse_area(
        container(
            column![
                text(title).size(15).font(style::BOLD),
                names,
                row![
                    button(text("Cancel").size(13))
                        .padding([6, 14])
                        .style(style::ghost)
                        .on_press(Message::CancelDelete),
                    button(text("Trash").size(13))
                        .padding([6, 14])
                        .style(style::primary)
                        .on_press(Message::DoTrash),
                ]
                .spacing(8),
            ]
            .spacing(12),
        )
        .padding(16)
        .width(340)
        .style(style::tip),
    )
    .on_press(Message::AskDelete);
    mouse_area(
        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(iced::alignment::Vertical::Center),
    )
    .on_press(Message::CancelDelete)
    .into()
}

pub fn daemon_control(app: &App) -> Element<'_, Message> {
    let (tone, label, action) = if app.busy {
        (style::WARNING, "Working...", "")
    } else if app.running {
        (style::SUCCESS, "Running", "Stop")
    } else {
        (style::FAINT, "Stopped", "Start")
    };
    button(
        row![
            dot(tone),
            text(label).size(12),
            text(app.manager.tag()).size(11).color(style::MUTED),
            Space::new().width(8),
            text(action).size(12).color(style::MUTED),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([2, 10])
    .height(22)
    .style(style::pill(tone))
    .on_press_maybe((!app.busy).then_some(Message::Toggle(!app.running)))
    .into()
}

pub fn tip<'a>(
    content: impl Into<Element<'a, Message>>,
    label: &'a str,
    position: tooltip::Position,
) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(label).size(12))
            .padding([4, 8])
            .style(style::tip),
        position,
    )
    .gap(4)
    .into()
}
